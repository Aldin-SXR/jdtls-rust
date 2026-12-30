package org.eclipse.jdt.core.dom;

import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.util.List;
import java.util.Map;
import java.util.LinkedHashSet;
import java.util.function.Supplier;

import org.eclipse.core.runtime.IProgressMonitor;
import org.eclipse.core.runtime.SubMonitor;
import org.eclipse.jdt.internal.compiler.batch.FileSystem;
import org.eclipse.jdt.internal.compiler.env.ICompilationUnit;
import org.eclipse.jdt.internal.compiler.env.NameEnvironmentAnswer;
import org.eclipse.jdt.internal.compiler.lookup.ModuleBinding;
import org.eclipse.jdt.core.compiler.CharOperation;
import org.eclipse.jdt.internal.compiler.impl.CompilerOptions;
import org.eclipse.jdt.internal.core.CancelableProblemFactory;

import com.jdtls.ecjbridge.InMemoryCompilationUnit;
import com.jdtls.ecjbridge.SearchRuntimeClasspath;

/**
 * The JDT file-source resolver, with each source attachment assigned to the
 * module of its binary class. ASTParser's standalone file API otherwise puts
 * every unit in the unnamed module, unlike Java-model class-file resolution.
 * All parsing, binding recovery and DOM conversion remain JDT's own code.
 */
public final class ModuleSourceResolver extends CompilationUnitResolver {
    private final Map<String, String> modules;
    private static final Method RESOLVE_FILES;

    /** Search candidates remain visible to the compiler across parsing batches. */
    private static final class SearchEnvironment extends NameEnvironmentWithProgress {
        private final Map<String, Map<String, Supplier<ICompilationUnit>>> sources;
        private final Map<String, java.util.Set<String>> packages = new java.util.LinkedHashMap<>();
        private final Map<String, java.util.Set<String>> directPackages = new java.util.LinkedHashMap<>();
        private final java.util.Set<String> observableModules = new java.util.HashSet<>();

        SearchEnvironment(FileSystem.Classpath[] classpath, IProgressMonitor monitor,
                Map<String, Map<String, Supplier<ICompilationUnit>>> sources) {
            super(classpath, null, monitor);
            this.sources = sources;
            for (var entry : sources.entrySet()) {
                String module = entry.getKey();
                if (module.isEmpty() || super.getModule(module.toCharArray()) != null) observableModules.add(module);
                var all = new java.util.HashSet<String>();
                var direct = new java.util.HashSet<String>();
                for (String type : entry.getValue().keySet()) {
                    int separator = type.lastIndexOf('.');
                    String pkg = separator < 0 ? "" : type.substring(0, separator);
                    direct.add(pkg);
                    while (true) {
                        all.add(pkg);
                        separator = pkg.lastIndexOf('.');
                        if (separator < 0) break;
                        pkg = pkg.substring(0, separator);
                    }
                }
                packages.put(module, all);
                directPackages.put(module, direct);
            }
        }

        private boolean serves(String module, char[] requested) {
            if (!observableModules.contains(module)) return false;
            if (requested == null || requested == ModuleBinding.ANY) return true;
            if (requested == ModuleBinding.ANY_NAMED) return !module.isEmpty();
            if (requested == ModuleBinding.UNNAMED) return module.isEmpty();
            return module.equals(new String(requested));
        }

        @Override public NameEnvironmentAnswer findType(char[] name, char[][] pkg, boolean secondary, char[] module) {
            if (monitor != null && monitor.isCanceled()) throw new org.eclipse.core.runtime.OperationCanceledException();
            NameEnvironmentAnswer binary = super.findType(name, pkg, secondary, module);
            if (binary != null) return binary;
            String qualified = new String(CharOperation.concatWith(pkg, name, '.'));
            for (var entry : sources.entrySet()) {
                if (!serves(entry.getKey(), module)) continue;
                Supplier<ICompilationUnit> source = entry.getValue().get(qualified);
                if (source != null) {
                    ICompilationUnit unit = source.get();
                    if (unit != null) return new NameEnvironmentAnswer(unit, null, unit.getModuleName());
                }
            }
            return null;
        }

        @Override public NameEnvironmentAnswer findType(char[][] name, char[] module) {
            return findType(name[name.length - 1], java.util.Arrays.copyOf(name, name.length - 1), true, module);
        }

        @Override public char[][] getModulesDeclaringPackage(char[][] pkg, char[] module) {
            LinkedHashSet<String> found = new LinkedHashSet<>();
            char[][] binary = super.getModulesDeclaringPackage(pkg, module);
            if (binary != null) for (char[] name : binary) found.add(new String(name));
            String qualified = new String(CharOperation.concatWith(pkg, '.'));
            for (var entry : packages.entrySet()) {
                if (serves(entry.getKey(), module) && entry.getValue().contains(qualified)) {
                    found.add(entry.getKey());
                }
            }
            return found.isEmpty() ? null : found.stream().map(name -> name.isEmpty()
                    ? ModuleBinding.UNNAMED : name.toCharArray()).toArray(char[][]::new);
        }

        @Override public boolean hasCompilationUnit(char[][] pkg, char[] module, boolean checkCUs) {
            String qualified = new String(CharOperation.concatWith(pkg, '.'));
            for (var entry : directPackages.entrySet()) {
                if (serves(entry.getKey(), module) && entry.getValue().contains(qualified)) return true;
            }
            return super.hasCompilationUnit(pkg, module, checkCUs);
        }
    }

    static {
        try {
            RESOLVE_FILES = CompilationUnitResolver.class.getDeclaredMethod("resolve",
                    String[].class, String[].class, String[].class, FileASTRequestor.class,
                    int.class, Map.class, int.class);
            RESOLVE_FILES.setAccessible(true);
        } catch (ReflectiveOperationException failure) {
            throw new ExceptionInInitializerError(failure);
        }
    }

    private ModuleSourceResolver(NameEnvironmentWithProgress environment, CompilerOptions options,
            CancelableProblemFactory problems, IProgressMonitor monitor, Map<String, String> modules) {
        super(environment, getHandlingPolicy(), options, getRequestor(), problems, monitor, false);
        this.modules = modules;
    }

    @Override
    public synchronized void accept(ICompilationUnit unit,
            org.eclipse.jdt.internal.compiler.env.AccessRestriction restriction) {
        // MatchLocator loads dependency declarations with a diet parse. They
        // remain in the lookup environment, rather than becoming requested
        // DOM units whose scopes the standalone resolver later cleans up.
        var result = new org.eclipse.jdt.internal.compiler.CompilationResult(
                unit, 1, 1, options.maxProblemsPerUnit);
        try {
            var declaration = parser.dietParse(unit, result);
            lookupEnvironment.buildTypeBindings(declaration, restriction);
            lookupEnvironment.completeTypeBindings(declaration, true);
        } catch (org.eclipse.jdt.internal.compiler.problem.AbortCompilationUnit failure) {
            if (result.compilationUnit != unit) throw failure;
        }
    }

    @Override
    protected void beginToCompile(ICompilationUnit[] units, String[] bindingKeys) {
        for (int i = 0; i < units.length; i++) {
            ICompilationUnit unit = units[i];
            String filename = new String(unit.getFileName());
            String module = modules.get(filename);
            if (module != null) {
                units[i] = InMemoryCompilationUnit.withFileName(filename,
                        new String(unit.getContents()), filename).withModule(module);
            }
        }
        super.beginToCompile(units, bindingKeys);
    }

    public static void resolveFiles(String[] paths, String[] encodings, String[] keys,
            FileASTRequestor requestor, int astLevel, Map<String, String> options,
            List<FileSystem.Classpath> classpath, int flags, IProgressMonitor monitor,
            Map<String, String> modules, Map<String, Map<String, Supplier<ICompilationUnit>>> sources) {
        SubMonitor progress = SubMonitor.convert(monitor, (paths.length + keys.length) * 2);
        // JavaSearchNameEnvironment: the API of an older release only with --release.
        String release = CompilerOptions.ENABLED.equals(options.get(CompilerOptions.OPTION_Release))
                ? options.get(CompilerOptions.OPTION_Compliance) : null;
        classpath = classpath.stream().map(entry -> entry.getPath().endsWith("jrt-fs.jar")
                ? (FileSystem.Classpath) new SearchRuntimeClasspath(entry, release) : entry).toList();
        NameEnvironmentWithProgress environment = new SearchEnvironment(
                classpath.toArray(new FileSystem.Classpath[0]), progress, sources);
        CancelableProblemFactory problems = new CancelableProblemFactory(progress);
        CompilerOptions compilerOptions = getCompilerOptions(options, (flags & PARTIAL) != 0);
        compilerOptions.ignoreMethodBodies = (flags & IGNORE_METHOD_BODIES) != 0;
        ModuleSourceResolver resolver = new ModuleSourceResolver(
                environment, compilerOptions, problems, progress, modules);
        try {
            RESOLVE_FILES.invoke(resolver, paths, encodings, keys, requestor, astLevel, options, flags);
        } catch (InvocationTargetException failure) {
            Throwable cause = failure.getCause();
            if (cause instanceof RuntimeException runtime) throw runtime;
            if (cause instanceof Error error) throw error;
            throw new IllegalStateException("cannot resolve source attachments", cause);
        } catch (ReflectiveOperationException failure) {
            throw new IllegalStateException("cannot invoke JDT's file-source resolver", failure);
        } finally {
            environment.setMonitor(null);
            problems.monitor = null;
        }
    }
}
