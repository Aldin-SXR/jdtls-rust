package com.jdtls.ecjbridge;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

import org.eclipse.jdt.core.compiler.CharOperation;
import org.eclipse.jdt.internal.compiler.classfmt.ClassFileReader;
import org.eclipse.jdt.internal.compiler.classfmt.ClassFormatException;
import org.eclipse.jdt.internal.compiler.env.IModule;
import org.eclipse.jdt.internal.compiler.env.IModuleAwareNameEnvironment;
import org.eclipse.jdt.internal.compiler.env.NameEnvironmentAnswer;
import org.eclipse.jdt.internal.compiler.lookup.ModuleBinding;

/**
 * The name environment for sources that declare a Java module
 * ({@code module-info.java}).
 *
 * <p>With a module-aware environment ECJ resolves every name through the module
 * graph, like the batch compiler's {@code FileSystem}: the system modules come
 * from the runtime image (each with its {@code module-info.class}), the source
 * module from the in-memory sources, and the class path is the unnamed
 * module. A lookup names the module it is made from: a named lookup sees only
 * that module's own content (ECJ reaches the other modules through the
 * {@code requires} of the module declaration), the unnamed lookup sees the
 * class path and sources outside any module, and the "any" lookup sees all.
 */
final class ModularNameEnvironment extends InMemoryNameEnvironment implements IModuleAwareNameEnvironment {

    private static final Pattern MODULE_DECLARATION = Pattern.compile("(?:^|[\\s)])(?:open\\s+)?module\\s+([\\w.]+)\\s*\\{");
    private static final String MODULE_INFO = "module-info.java";

    private enum Mode { ANY, UNNAMED, NAMED }

    /** Directory of a {@code module-info.java} (with the trailing slash) → module name. */
    private final Map<String, String> moduleDirs = new LinkedHashMap<>();
    /** Packages (slash separated) declared by the sources → modules ("" for none) that declare them. */
    private final Map<String, Set<String>> sourcePackageModules = new HashMap<>();
    private final List<JrtClasspathEntry> runtimeImages = new ArrayList<>();
    private final Map<String, IModule> systemModules = new ConcurrentHashMap<>();

    static boolean isModuleInfo(String uri) {
        return uri.endsWith("/" + MODULE_INFO);
    }

    static boolean hasModuleInfo(Map<String, String> sourceFiles) {
        for (String uri : sourceFiles.keySet()) {
            if (uri.endsWith("/" + MODULE_INFO)) return true;
        }
        return false;
    }

    ModularNameEnvironment(Map<String, String> sourceFiles, List<String> classpath) {
        super(sourceFiles, classpath);
        for (Map.Entry<String, String> e : sourceFiles.entrySet()) {
            String uri = e.getKey();
            if (!uri.endsWith("/" + MODULE_INFO)) continue;
            Matcher m = MODULE_DECLARATION.matcher(stripComments(e.getValue()));
            if (m.find()) {
                moduleDirs.put(uri.substring(0, uri.length() - MODULE_INFO.length()), m.group(1));
            }
        }
        for (Map.Entry<String, String> e : sourceFiles.entrySet()) {
            if (!e.getKey().endsWith(".java") || e.getKey().endsWith("/" + MODULE_INFO)) continue;
            String pkg = InMemorySourceClasspath.packageOf(e.getValue()).replace('.', '/');
            String module = moduleOf(e.getKey());
            sourcePackageModules.computeIfAbsent(pkg, k -> new HashSet<>()).add(module == null ? "" : module);
        }
        for (ClasspathEntry entry : classpathEntries) {
            if (entry instanceof JrtClasspathEntry j) runtimeImages.add(j);
        }
    }

    private static String stripComments(String source) {
        return source.replaceAll("(?s)/\\*.*?\\*/", " ").replaceAll("(?m)//.*$", "");
    }

    /** The source module a unit belongs to: the module whose directory is the nearest ancestor, else null. */
    String moduleOf(String uri) {
        String best = null;
        int bestLength = -1;
        for (Map.Entry<String, String> e : moduleDirs.entrySet()) {
            if (uri.startsWith(e.getKey()) && e.getKey().length() > bestLength) {
                best = e.getValue();
                bestLength = e.getKey().length();
            }
        }
        return best;
    }

    private boolean isSourceModule(String name) {
        return moduleDirs.containsValue(name);
    }

    private JrtClasspathEntry systemModule(String name) {
        for (JrtClasspathEntry j : runtimeImages) {
            if (j.hasModule(name)) return j;
        }
        return null;
    }

    private static Mode mode(char[] moduleName) {
        // ECJ's empty-array lookup sentinels are distinguished by identity.
        // Comparing their contents conflates unnamed and named-only lookups.
        if (moduleName == null || moduleName == ModuleBinding.ANY
                || moduleName == ModuleBinding.ANY_NAMED) {
            return Mode.ANY;
        }
        if (moduleName == ModuleBinding.UNNAMED || moduleName.length == 0
                || CharOperation.equals(moduleName, ModuleBinding.ALL_UNNAMED)) {
            return Mode.UNNAMED;
        }
        return Mode.NAMED;
    }

    private static boolean namedOnly(char[] moduleName) {
        return moduleName == ModuleBinding.ANY_NAMED;
    }

    // ── Types ────────────────────────────────────────────────────────────────

    @Override
    public NameEnvironmentAnswer findType(char[][] compoundTypeName) {
        return findType(compoundTypeName, ModuleBinding.ANY);
    }

    @Override
    public NameEnvironmentAnswer findType(char[] typeName, char[][] packageName) {
        return findType(typeName, packageName, ModuleBinding.ANY);
    }

    @Override
    public NameEnvironmentAnswer findType(char[][] compoundTypeName, char[] moduleName) {
        return find(toBinaryName(compoundTypeName), moduleName);
    }

    @Override
    public NameEnvironmentAnswer findType(char[] typeName, char[][] packageName, char[] moduleName) {
        String pkg = packageName == null || packageName.length == 0 ? "" : toBinaryName(packageName) + "/";
        return find(pkg + new String(typeName), moduleName);
    }

    private NameEnvironmentAnswer find(String binaryName, char[] moduleName) {
        Mode mode = mode(moduleName);
        String named = mode == Mode.NAMED ? new String(moduleName) : null;
        int slash = binaryName.lastIndexOf('/');
        String pkg = slash < 0 ? "" : binaryName.substring(0, slash);

        // 1. Classes compiled earlier in this request: they live in the module of their package.
        byte[] bytecode = compiledClasses.get(binaryName);
        if (bytecode != null && sourceVisible(pkg, mode, named, namedOnly(moduleName))) {
            try {
                String module = firstModule(pkg);
                return new NameEnvironmentAnswer(new ClassFileReader(bytecode, binaryName.toCharArray()), null,
                        module == null ? null : module.toCharArray());
            } catch (ClassFormatException e) {
                // fall through to the sources
            }
        }

        // 2. Sources.
        String suffix = binaryName + ".java";
        for (Map.Entry<String, String> e : sourceFiles.entrySet()) {
            String uri = e.getKey();
            if (!uri.replace('\\', '/').endsWith("/" + suffix) && !uri.replace('\\', '/').equals(suffix)) continue;
            String module = moduleOf(uri);
            if (!moduleMatches(module, mode, named, namedOnly(moduleName))) continue;
            InMemoryCompilationUnit unit = new InMemoryCompilationUnit(uri, e.getValue(), expectedPackage(uri)).withModule(module);
            return new NameEnvironmentAnswer(unit, null, module == null ? null : module.toCharArray());
        }

        // 3. System modules.
        if (mode == Mode.NAMED) {
            JrtClasspathEntry image = systemModule(named);
            return image == null ? null : image.findClassInModule(named, binaryName);
        }
        if (mode == Mode.ANY) {
            for (JrtClasspathEntry image : runtimeImages) {
                for (String module : image.moduleNames()) {
                    NameEnvironmentAnswer answer = image.findClassInModule(module, binaryName);
                    if (answer != null) return answer;
                }
            }
        }

        // 4. The class path is the unnamed module.
        if (mode != Mode.NAMED && !namedOnly(moduleName)) {
            for (ClasspathEntry entry : classpathEntries) {
                if (entry instanceof JrtClasspathEntry) continue;
                NameEnvironmentAnswer answer = entry.findClass(binaryName);
                if (answer != null) return answer;
            }
        }
        return null;
    }

    private boolean moduleMatches(String module, Mode mode, String named, boolean namedOnly) {
        return switch (mode) {
            case ANY -> !namedOnly || module != null;
            case UNNAMED -> module == null;
            case NAMED -> named.equals(module);
        };
    }

    private boolean sourceVisible(String pkg, Mode mode, String named, boolean namedOnly) {
        Set<String> modules = sourcePackageModules.get(pkg);
        if (modules == null) return mode == Mode.ANY;
        for (String module : modules) {
            if (moduleMatches(module.isEmpty() ? null : module, mode, named, namedOnly)) return true;
        }
        return false;
    }

    private String firstModule(String pkg) {
        Set<String> modules = sourcePackageModules.get(pkg);
        if (modules == null) return null;
        for (String module : modules) {
            if (!module.isEmpty()) return module;
        }
        return null;
    }

    // ── Packages ─────────────────────────────────────────────────────────────

    @Override
    public char[][] getModulesDeclaringPackage(char[][] packageName, char[] moduleName) {
        String pkg = toBinaryName(packageName);
        Mode mode = mode(moduleName);
        boolean namedOnly = namedOnly(moduleName);
        List<char[]> result = new ArrayList<>();
        if (mode == Mode.NAMED) {
            String named = new String(moduleName);
            if (isSourceModule(named) && sourcePackageExists(pkg, named)) result.add(moduleName);
            JrtClasspathEntry image = systemModule(named);
            if (image != null && image.moduleHasPackage(named, pkg)) result.add(moduleName);
        } else {
            if (mode == Mode.ANY) {
                for (JrtClasspathEntry image : runtimeImages) {
                    for (String module : image.moduleNames()) {
                        if (image.moduleHasPackage(module, pkg)) result.add(module.toCharArray());
                    }
                }
                for (String module : moduleDirs.values()) {
                    if (sourcePackageExists(pkg, module) && !contains(result, module)) result.add(module.toCharArray());
                }
            }
            if (!namedOnly) {
                boolean unnamed = sourcePackageExists(pkg, "");
                for (ClasspathEntry entry : classpathEntries) {
                    if (!(entry instanceof JrtClasspathEntry) && entry.isPackage(pkg)) unnamed = true;
                }
                if (unnamed) result.add(ModuleBinding.UNNAMED);
            }
        }
        return result.isEmpty() ? null : result.toArray(new char[0][]);
    }

    private static boolean contains(List<char[]> modules, String name) {
        for (char[] m : modules) {
            if (name.equals(new String(m))) return true;
        }
        return false;
    }

    /** Whether the sources of {@code module} ("" for no module) declare the package or one below it. */
    private boolean sourcePackageExists(String pkg, String module) {
        String prefix = pkg + "/";
        for (Map.Entry<String, Set<String>> e : sourcePackageModules.entrySet()) {
            if ((e.getKey().equals(pkg) || e.getKey().startsWith(prefix)) && e.getValue().contains(module)) return true;
        }
        return false;
    }

    @Override
    public boolean hasCompilationUnit(char[][] qualifiedPackageName, char[] moduleName, boolean checkCUs) {
        String pkg = toBinaryName(qualifiedPackageName);
        Set<String> modules = sourcePackageModules.get(pkg);
        Mode mode = mode(moduleName);
        String named = mode == Mode.NAMED ? new String(moduleName) : null;
        if (modules != null) {
            for (String module : modules) {
                if (moduleMatches(module.isEmpty() ? null : module, mode, named, namedOnly(moduleName))) return true;
            }
        }
        // ECJ also asks about binary compilation units when deciding
        // whether a package incarnation is visible in the module graph.
        for (JrtClasspathEntry image : runtimeImages) {
            if (mode == Mode.NAMED) {
                if (image.moduleHasCompilationUnit(named, pkg)) return true;
            } else if (mode == Mode.ANY) {
                for (String module : image.moduleNames()) {
                    if (image.moduleHasCompilationUnit(module, pkg)) return true;
                }
            }
        }
        if (mode != Mode.NAMED && !namedOnly(moduleName)) {
            for (ClasspathEntry entry : classpathEntries) {
                if (!(entry instanceof JrtClasspathEntry) && entry.hasCompilationUnit(pkg)) return true;
            }
        }
        return false;
    }

    @Override
    public char[][] listPackages(char[] moduleName) {
        if (mode(moduleName) != Mode.NAMED) return CharOperation.NO_CHAR_CHAR;
        String named = new String(moduleName);
        List<char[]> result = new ArrayList<>();
        if (isSourceModule(named)) {
            for (Map.Entry<String, Set<String>> e : sourcePackageModules.entrySet()) {
                if (e.getValue().contains(named) && !e.getKey().isEmpty()) result.add(e.getKey().replace('/', '.').toCharArray());
            }
        }
        JrtClasspathEntry image = systemModule(named);
        if (image != null) {
            for (String pkg : image.packagesOf(named)) result.add(pkg.replace('/', '.').toCharArray());
        }
        return result.toArray(new char[0][]);
    }

    // ── Modules ──────────────────────────────────────────────────────────────

    @Override
    public IModule getModule(char[] moduleName) {
        if (moduleName == null) return null;
        String name = new String(moduleName);
        IModule cached = systemModules.get(name);
        if (cached != null) return cached;
        JrtClasspathEntry image = systemModule(name);
        if (image == null) return null;
        IModule module = image.readModule(name);
        if (module != null) systemModules.put(name, module);
        return module;
    }

    /** A unit of a source module (see {@link InMemoryCompilationUnit#withModule}) is on the module path. */
    @Override
    public boolean isOnModulePath(org.eclipse.jdt.internal.compiler.env.ICompilationUnit unit) {
        return unit.getModuleName() != null;
    }

    @Override
    public char[][] getAllAutomaticModules() {
        return CharOperation.NO_CHAR_CHAR;
    }
}
