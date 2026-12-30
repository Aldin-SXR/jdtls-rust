package com.jdtls.ecjbridge;

import org.eclipse.jdt.internal.compiler.env.*;
import org.eclipse.jdt.internal.compiler.classfmt.ClassFileReader;
import org.eclipse.jdt.internal.compiler.classfmt.ClassFormatException;

import java.io.*;
import java.net.URI;
import java.net.URISyntaxException;
import java.nio.file.*;
import java.util.*;
import java.util.concurrent.ConcurrentHashMap;
import java.util.jar.JarEntry;
import java.util.jar.JarFile;
import java.util.logging.Logger;

/**
 * INameEnvironment implementation that:
 * 1. Serves source units from an in-memory map of URI → source code.
 * 2. Serves compiled class files from previously compiled units (also in memory).
 * 3. Falls back to JDK boot classpath and user-supplied JARs for library classes.
 *
 * No files on disk are required for source resolution.
 */
public class InMemoryNameEnvironment implements INameEnvironment {

    private static final Logger LOG = Logger.getLogger(InMemoryNameEnvironment.class.getName());

    /**
     * Shared classpath cache: fingerprint → pre-built, immutable list of ClasspathEntry.
     * Entries are never closed — they are reused across all requests with the same classpath.
     * Keyed by the sorted, joined classpath string so order differences don't create duplicates.
     */
    private static final ConcurrentHashMap<String, List<ClasspathEntry>> CLASSPATH_CACHE =
        new ConcurrentHashMap<>();

    /** URI string → Java source code for all open files */
    final Map<String, String> sourceFiles;
    private final Set<String> sourcePackages;
    private Map<String, String> expectedPackages;

    /** Expected package per source URI (see {@link InMemoryCompilationUnit}). */
    public void setExpectedPackages(Map<String, String> expectedPackages) {
        this.expectedPackages = expectedPackages;
    }

    /** Package fragment of each source unit below a known source folder. */
    private final Map<String, String> fragmentPackages;

    /** The package a source unit defines: the requested one, else its package fragment. */
    public String expectedPackage(String uri) {
        String expected = expectedPackages == null ? null : expectedPackages.get(uri);
        return expected != null ? expected : fragmentPackages.get(uri);
    }

    /** Binary class name (e.g. "com/example/Foo") → bytecode, built as we compile */
    final Map<String, byte[]> compiledClasses = new ConcurrentHashMap<>();

    /** Receives the module of every classpath type that is looked up (see {@link #recordModules}). */
    private Set<String> moduleSink;

    /** Record the modules of the classpath types the compiler asks for. */
    public void recordModules(Set<String> sink) {
        this.moduleSink = sink;
    }

    /** Classpath entries sourced from the shared cache — never closed by this instance. */
    final List<ClasspathEntry> classpathEntries;

    public InMemoryNameEnvironment(Map<String, String> sourceFiles, List<String> classpath) {
        this.sourceFiles = sourceFiles;
        this.classpathEntries = cachedClasspath(classpath);
        Layout layout = Layout.of(sourceFiles);
        this.fragmentPackages = layout.fragmentPackages;
        this.sourcePackages = layout.sourcePackages;
        this.sourceLookups = sourceFiles instanceof SourceSet set
                ? set.uriFact(SOURCE_LOOKUPS, SourceLookups::new) : new SourceLookups();
    }

    /**
     * The package structure of a source set: a fact of its {@linkplain SourceSet.Shape
     * shape}, shared by the revisions that keep every file's package.
     */
    private static final class Layout {
        private static final Object KEY = new Object();
        final Map<String, String> fragmentPackages;
        final Set<String> sourcePackages = new HashSet<>();

        static Layout of(Map<String, String> sourceFiles) {
            return sourceFiles instanceof SourceSet set ? set.shape().fact(KEY, () -> new Layout(set))
                    : new Layout(sourceFiles);
        }

        private Layout(Map<String, String> sourceFiles) {
            this.fragmentPackages = SourceLayout.fragmentPackages(sourceFiles);
            for (String fragment : fragmentPackages.values()) {
                String pkg = fragment.replace('.', '/');
                while (!pkg.isEmpty()) {
                    sourcePackages.add(pkg);
                    int slash = pkg.lastIndexOf('/');
                    pkg = slash < 0 ? "" : pkg.substring(0, slash);
                }
            }
            // ECJ asks whether a prefix is a package before resolving its source
            // type. Include units not compiled yet, regardless of compilation order.
            for (String source : sourceFiles.values()) {
                String pkg = InMemorySourceClasspath.packageOf(source).replace('.', '/');
                while (!pkg.isEmpty()) {
                    sourcePackages.add(pkg);
                    int slash = pkg.lastIndexOf('/');
                    pkg = slash < 0 ? "" : pkg.substring(0, slash);
                }
            }
        }
    }

    /** The top-level types declared in a file with another name: a fact of the set's shape. */
    private static final class SecondaryTypes {
        private static final Object KEY = new Object();
        final Map<String, String> uriOf = new HashMap<>();

        static SecondaryTypes of(Map<String, String> sourceFiles) {
            return sourceFiles instanceof SourceSet set ? set.shape().fact(KEY, () -> new SecondaryTypes(set))
                    : new SecondaryTypes(sourceFiles);
        }

        private SecondaryTypes(Map<String, String> sourceFiles) {
            // In uri order, so that a type declared twice always has the same file.
            for (Map.Entry<String, String> file : new TreeMap<>(sourceFiles).entrySet()) {
                if (!file.getKey().endsWith(".java") || file.getValue() == null) continue;
                String prefix = InMemorySourceClasspath.packageOf(file.getValue()).replace('.', '/');
                for (String type : InMemorySourceClasspath.topLevelTypes(file.getValue())) {
                    if (!file.getKey().endsWith("/" + type + ".java")) {
                        uriOf.putIfAbsent(prefix.isEmpty() ? type : prefix + "/" + type, file.getKey());
                    }
                }
            }
        }
    }

    private static final Object SOURCE_LOOKUPS = new Object();

    /**
     * The source file answering each type name asked so far ("" for none). It depends
     * only on the uris, so the revisions of a source set share it: the compiler asks
     * for the same names (java/lang/Object, …) in every request, and each question
     * used to compare the name with every uri.
     */
    private static final class SourceLookups {
        final ConcurrentHashMap<String, String> uriOfName = new ConcurrentHashMap<>();
    }

    private final SourceLookups sourceLookups;
    private SecondaryTypes secondaryTypes;

    /**
     * Return the cached ClasspathEntry list for the given classpath, building it on first use.
     * Building is expensive (opens JarFiles, enumerates jrt:/ modules) so we do it exactly once
     * per unique classpath regardless of how many concurrent requests share it.
     */
    private static List<ClasspathEntry> cachedClasspath(List<String> classpath) {
        // Normalise order so ["a","b"] and ["b","a"] share the same cache entry.
        // Entries that do not exist yet are skipped when building, so existence is part of the
        // key: a jar or output folder that appears later (a download, a build) gets a fresh list.
        // A library file replaced at the same path (a rebuilt or downloaded jar) is a
        // different library: its size and modification time are part of the key.
        String key = BridgeOptions.includeRunningVM() + "|" + classpath.stream().sorted()
                .map(cp -> {
                    File file = new File(cp);
                    if (!file.exists()) return "?" + cp;
                    return file.isFile() ? cp + "@" + file.length() + ":" + file.lastModified() : cp;
                })
                .collect(java.util.stream.Collectors.joining("|"));
        return CLASSPATH_CACHE.computeIfAbsent(key, k -> buildClasspathEntries(classpath));
    }

    private static List<ClasspathEntry> buildClasspathEntries(List<String> classpath) {
        List<ClasspathEntry> entries = new ArrayList<>();
        for (String cp : classpath) {
            File f = new File(cp);
            if (!f.exists()) {
                LOG.warning("Classpath entry not found: " + cp);
                continue;
            }
            if (RuntimeImage.isImage(cp)) {
                try {
                    entries.add(new JrtClasspathEntry(RuntimeImage.open(cp)));
                } catch (IOException e) {
                    LOG.warning("Cannot open runtime image " + cp + ": " + e.getMessage());
                }
            } else if (cp.endsWith(".jar") || cp.endsWith(".zip")) {
                entries.add(new JarClasspathEntry(f));
            } else if (f.isDirectory()) {
                entries.add(new DirClasspathEntry(f));
            }
        }
        // Boot classpath (JDK)
        String javaHome = System.getProperty("java.home");
        if (BridgeOptions.includeRunningVM() && javaHome != null) {
            File rtJar = new File(javaHome, "lib/rt.jar");
            if (rtJar.exists()) {
                entries.add(new JarClasspathEntry(rtJar));
            } else {
                try {
                    java.nio.file.FileSystem jrtFs =
                        java.nio.file.FileSystems.getFileSystem(java.net.URI.create("jrt:/"));
                    entries.add(new JrtClasspathEntry(jrtFs));
                    LOG.info("Using jrt:/ filesystem for JDK boot classpath");
                } catch (Exception e) {
                    LOG.warning("Cannot open jrt:/ filesystem: " + e.getMessage());
                }
            }
        }
        return Collections.unmodifiableList(entries);
    }

    /** Add compiled bytecode produced by a previous compilation pass. */
    public void addCompiledClass(String binaryName, byte[] bytecode) {
        compiledClasses.put(binaryName, bytecode);
    }

    // ── INameEnvironment ─────────────────────────────────────────────────────

    @Override
    public NameEnvironmentAnswer findType(char[][] compoundTypeName) {
        String binaryName = toBinaryName(compoundTypeName);
        return findByBinaryName(binaryName);
    }

    @Override
    public NameEnvironmentAnswer findType(char[] typeName, char[][] packageName) {
        String binaryName = toBinaryName(packageName) + "/" + new String(typeName);
        return findByBinaryName(binaryName);
    }

    @Override
    public boolean isPackage(char[][] parentPackageName, char[] packageName) {
        String pkg = (parentPackageName != null && parentPackageName.length > 0
                ? toBinaryName(parentPackageName) + "/" : "")
                + new String(packageName);
        if (sourcePackages.contains(pkg)) return true;
        // Check compiled classes
        for (String name : compiledClasses.keySet()) {
            if (name.startsWith(pkg + "/")) return true;
        }
        // Check classpath JARs/directories
        for (ClasspathEntry entry : classpathEntries) {
            if (entry.isPackage(pkg)) return true;
        }
        return false;
    }

    /**
     * Whether {@code packagePath} is a package of a runtime image on this classpath
     * that source code cannot name once the compiler honours modules (compliance 9
     * and later): the image has it, and no module exports it or a package below it
     * to everyone. This environment does not apply modules, so it resolves the
     * types of such a package where a module-aware compiler reports an error.
     */
    boolean concealedRuntimePackage(String packagePath) {
        for (ClasspathEntry entry : classpathEntries) {
            if (entry instanceof JrtClasspathEntry image && image.conceals(packagePath)) return true;
        }
        return false;
    }

    @Override
    public void cleanup() {
        // classpathEntries are owned by the shared cache — do not close them.
        // Only discard the per-request compiled bytecode.
        compiledClasses.clear();
    }

    // ── Resolution logic ─────────────────────────────────────────────────────

    private NameEnvironmentAnswer findByBinaryName(String binaryName) {
        // 1. Previously compiled unit (in-memory bytecode)
        byte[] bytecode = compiledClasses.get(binaryName);
        if (bytecode != null) {
            try {
                ClassFileReader reader = new ClassFileReader(bytecode, binaryName.toCharArray());
                return new NameEnvironmentAnswer(reader, null);
            } catch (ClassFormatException e) {
                LOG.warning("Bad class format for " + binaryName + ": " + e.getMessage());
            }
        }

        // 2. Source file (convert binary name to source URI and look up)
        ICompilationUnit srcUnit = findSourceUnit(binaryName);
        if (srcUnit != null) {
            return new NameEnvironmentAnswer(srcUnit, null);
        }

        // 3. Classpath entries (JDK + user JARs)
        NameEnvironmentAnswer first = null;
        for (ClasspathEntry entry : classpathEntries) {
            NameEnvironmentAnswer answer = entry.findClass(binaryName);
            if (answer == null) continue;
            if (moduleSink == null) return answer;
            if (first == null) first = answer;
            // java.* packages cannot be defined by modules outside the platform.
            String module = binaryName.startsWith("java/") && !(entry instanceof JrtClasspathEntry) ? null : entry.moduleName(binaryName);
            if (module != null) moduleSink.add(module);
        }
        if (first != null) return first;

        // 4. A secondary type, declared in a file with another name. A unit of the
        // same compilation needs no lookup; main sources seen from tests do.
        if (secondaryTypes == null) secondaryTypes = SecondaryTypes.of(sourceFiles);
        String uri = secondaryTypes.uriOf.get(binaryName);
        return uri == null ? null : new NameEnvironmentAnswer(sourceUnit(uri), null);
    }

    private ICompilationUnit findSourceUnit(String binaryName) {
        // Convert "com/example/Foo" → look for any URI ending in "com/example/Foo.java".
        String uri = sourceLookups.uriOfName.get(binaryName);
        if (uri == null) {
            uri = "";
            String suffix = binaryName + ".java";
            for (String candidate : sourceFiles.keySet()) {
                if (candidate.replace('\\', '/').endsWith(suffix)) {
                    uri = candidate;
                    break;
                }
            }
            sourceLookups.uriOfName.put(binaryName, uri);
        }
        return uri.isEmpty() ? null : sourceUnit(uri);
    }

    private ICompilationUnit sourceUnit(String uri) {
        String source = sourceFiles.get(uri);
        return source == null ? null : new InMemoryCompilationUnit(uri, source, expectedPackage(uri));
    }

    // ── Helpers ──────────────────────────────────────────────────────────────

    static String toBinaryName(char[][] compoundName) {
        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < compoundName.length; i++) {
            if (i > 0) sb.append('/');
            sb.append(compoundName[i]);
        }
        return sb.toString();
    }

    // ── Classpath entries ────────────────────────────────────────────────────

    /**
     * Class files of one library, read once. A library entry is immutable (a replaced
     * jar is another entry, see {@link #cachedClasspath}), and every compilation asks
     * for the same core classes; reading and parsing them again for each request was
     * a fixed cost of every operation. Readers are shared between compilations, as
     * JDT shares the binary type info of its Java model; they are softly held.
     */
    static final class ClassReaders {
        private static final Object MISSING = new Object();
        private final ConcurrentHashMap<String, Object> entries = new ConcurrentHashMap<>();

        ClassFileReader get(String binaryName, java.util.function.Function<String, ClassFileReader> read) {
            Object cached = entries.get(binaryName);
            if (cached == MISSING) return null;
            if (cached instanceof java.lang.ref.SoftReference<?> reference
                    && reference.get() instanceof ClassFileReader reader) {
                return reader;
            }
            ClassFileReader reader = read.apply(binaryName);
            entries.put(binaryName, reader == null ? MISSING : new java.lang.ref.SoftReference<>(reader));
            return reader;
        }
    }

    interface ClasspathEntry {
        NameEnvironmentAnswer findClass(String binaryName);
        boolean isPackage(String packagePath);
        default boolean hasCompilationUnit(String packagePath) { return isPackage(packagePath); }
        void close();
        /** The module that defines {@code binaryName}: explicit, automatic or of the runtime image. */
        default String moduleName(String binaryName) { return null; }
    }

    static class JarClasspathEntry implements ClasspathEntry {
        private final File jarFile;
        private JarFile jar;
        /** Cached package existence: packagePath → true/false. Avoids O(n) JAR scans. */
        private final ConcurrentHashMap<String, Boolean> packageCache = new ConcurrentHashMap<>();

        JarClasspathEntry(File f) {
            this.jarFile = f;
            try { this.jar = new JarFile(f); } catch (IOException e) {
                LOG.warning("Cannot open JAR: " + f);
            }
        }

        private final ClassReaders readers = new ClassReaders();

        @Override
        public NameEnvironmentAnswer findClass(String binaryName) {
            if (jar == null) return null;
            ClassFileReader reader = readers.get(binaryName, name -> {
                JarEntry entry = jar.getJarEntry(name + ".class");
                if (entry == null) return null;
                try (InputStream is = jar.getInputStream(entry)) {
                    return new ClassFileReader(is.readAllBytes(), name.toCharArray());
                } catch (IOException | ClassFormatException e) {
                    return null;
                }
            });
            return reader == null ? null : new NameEnvironmentAnswer(reader, null);
        }

        private volatile String module;

        @Override
        public String moduleName(String binaryName) {
            if (module == null) {
                try {
                    module = java.lang.module.ModuleFinder.of(jarFile.toPath()).findAll().stream()
                        .findFirst().map(ref -> ref.descriptor().name()).orElse("");
                } catch (RuntimeException e) {
                    module = "";
                }
            }
            return module.isEmpty() ? null : module;
        }

        @Override
        public boolean isPackage(String packagePath) {
            if (jar == null) return false;
            return packageCache.computeIfAbsent(packagePath, pkg -> {
                String prefix = pkg + "/";
                return jar.stream().anyMatch(e -> {
                    String name = e.getName();
                    return name.startsWith(prefix) && name.endsWith(".class");
                });
            });
        }

        @Override
        public boolean hasCompilationUnit(String packagePath) {
            if (jar == null) return false;
            String prefix = packagePath.isEmpty() ? "" : packagePath + "/";
            return jar.stream().anyMatch(entry -> entry.getName().startsWith(prefix)
                    && entry.getName().endsWith(".class")
                    && entry.getName().indexOf('/', prefix.length()) < 0);
        }

        @Override
        public void close() {
            // Owned by the classpath cache — not closed per-request.
        }
    }

    static class DirClasspathEntry implements ClasspathEntry {
        private final File dir;

        DirClasspathEntry(File dir) { this.dir = dir; }

        @Override
        public NameEnvironmentAnswer findClass(String binaryName) {
            File classFile = new File(dir, binaryName.replace('/', File.separatorChar) + ".class");
            if (!classFile.exists()) return null;
            try {
                byte[] bytes = Files.readAllBytes(classFile.toPath());
                ClassFileReader reader = new ClassFileReader(bytes, binaryName.toCharArray());
                return new NameEnvironmentAnswer(reader, null);
            } catch (IOException | ClassFormatException e) {
                return null;
            }
        }

        @Override
        public boolean isPackage(String packagePath) {
            File pkgDir = new File(dir, packagePath.replace('/', File.separatorChar));
            return pkgDir.isDirectory();
        }

        @Override
        public boolean hasCompilationUnit(String packagePath) {
            File pkgDir = new File(dir, packagePath.replace('/', File.separatorChar));
            String[] classes = pkgDir.list((parent, name) -> name.endsWith(".class"));
            return classes != null && classes.length > 0;
        }

        @Override
        public void close() {}
    }

    /**
     * Classpath entry backed by the Java 9+ jrt:/ virtual filesystem.
     * Searches all modules under /modules/<module>/<binaryName>.class.
     */
    static class JrtClasspathEntry implements ClasspathEntry {
        private final java.nio.file.FileSystem jrtFs;
        private final List<java.nio.file.Path> moduleList;
        private final Map<String, Boolean> packageCache = new ConcurrentHashMap<>();

        JrtClasspathEntry(java.nio.file.FileSystem fs) throws IOException {
            this.jrtFs = fs;
            try (var stream = Files.list(fs.getPath("/modules"))) {
                moduleList = stream.toList();
            }
        }

        private final ClassReaders readers = new ClassReaders();

        @Override
        public NameEnvironmentAnswer findClass(String binaryName) {
            ClassFileReader reader = readers.get(binaryName, name -> {
                String classFile = name + ".class";
                for (java.nio.file.Path module : moduleList) {
                    java.nio.file.Path p = module.resolve(classFile);
                    if (Files.exists(p)) {
                        try {
                            return new ClassFileReader(Files.readAllBytes(p), name.toCharArray());
                        } catch (IOException | ClassFormatException e) {
                            return null;
                        }
                    }
                }
                return null;
            });
            return reader == null ? null : new NameEnvironmentAnswer(reader, null);
        }

        @Override
        public String moduleName(String binaryName) {
            String classFile = binaryName + ".class";
            for (java.nio.file.Path module : moduleList) {
                if (Files.exists(module.resolve(classFile))) return module.getFileName().toString();
            }
            return null;
        }

        @Override
        public boolean isPackage(String packagePath) {
            return packageCache.computeIfAbsent(packagePath, pkg -> {
                for (java.nio.file.Path module : moduleList) {
                    if (Files.isDirectory(module.resolve(pkg))) return true;
                }
                return false;
            });
        }

        /** The packages exported to every module, and their parent packages. */
        private volatile Set<String> open;

        boolean conceals(String packagePath) {
            return !packagePath.isEmpty() && !open().contains(packagePath) && isPackage(packagePath);
        }

        private Set<String> open() {
            Set<String> known = open;
            if (known != null) return known;
            known = new HashSet<>();
            for (java.nio.file.Path module : moduleList) {
                try {
                    byte[] bytes = Files.readAllBytes(module.resolve("module-info.class"));
                    IBinaryModule declaration = new ClassFileReader(bytes, "module-info.class".toCharArray())
                            .getModuleDeclaration();
                    if (declaration == null) continue;
                    for (IModule.IPackageExport export : declaration.exports()) {
                        if (export.isQualified()) continue;
                        String path = new String(export.name()).replace('.', '/');
                        for (int end = path.length(); end > 0; end = path.lastIndexOf('/', end - 1)) {
                            known.add(path.substring(0, end));
                        }
                    }
                } catch (IOException | ClassFormatException | RuntimeException e) {
                    // The module's packages then count as concealed: callers fall back to a batch.
                }
            }
            open = known;
            return known;
        }

        @Override
        public void close() {}

        // ── Module-aware lookups (see ModularNameEnvironment) ──────────────

        boolean hasModule(String module) {
            for (java.nio.file.Path m : moduleList) {
                if (m.getFileName().toString().equals(module)) return true;
            }
            return false;
        }

        List<String> moduleNames() {
            List<String> names = new ArrayList<>();
            for (java.nio.file.Path m : moduleList) names.add(m.getFileName().toString());
            return names;
        }

        NameEnvironmentAnswer findClassInModule(String module, String binaryName) {
            java.nio.file.Path p = jrtFs.getPath("/modules", module, binaryName + ".class");
            if (!Files.exists(p)) return null;
            try {
                ClassFileReader reader = new ClassFileReader(Files.readAllBytes(p), binaryName.toCharArray());
                reader.moduleName = module.toCharArray();
                return new NameEnvironmentAnswer(reader, null, reader.moduleName);
            } catch (IOException | ClassFormatException e) {
                return null;
            }
        }

        boolean moduleHasPackage(String module, String packagePath) {
            return Files.isDirectory(jrtFs.getPath("/modules", module, packagePath));
        }

        boolean moduleHasCompilationUnit(String module, String packagePath) {
            java.nio.file.Path directory = jrtFs.getPath("/modules", module, packagePath);
            if (!Files.isDirectory(directory)) return false;
            try (var files = Files.list(directory)) {
                return files.anyMatch(file -> file.getFileName().toString().endsWith(".class"));
            } catch (IOException e) {
                return false;
            }
        }

        /** The module declaration of a system module (its {@code module-info.class}). */
        org.eclipse.jdt.internal.compiler.env.IModule readModule(String module) {
            java.nio.file.Path p = jrtFs.getPath("/modules", module, "module-info.class");
            if (!Files.exists(p)) return null;
            try {
                return new ClassFileReader(Files.readAllBytes(p), "module-info.class".toCharArray()).getModuleDeclaration();
            } catch (IOException | ClassFormatException e) {
                return null;
            }
        }

        /** Packages of a system module that contain classes. */
        List<String> packagesOf(String module) {
            List<String> result = new ArrayList<>();
            java.nio.file.Path root = jrtFs.getPath("/modules", module);
            try (var walk = Files.walk(root)) {
                walk.filter(Files::isDirectory).forEach(dir -> {
                    try (var children = Files.list(dir)) {
                        if (children.anyMatch(c -> c.getFileName().toString().endsWith(".class"))) {
                            String rel = root.relativize(dir).toString().replace('\\', '/');
                            if (!rel.isEmpty()) result.add(rel);
                        }
                    } catch (IOException e) {
                        // skip unreadable directories
                    }
                });
            } catch (IOException e) {
                // no packages
            }
            return result;
        }
    }
}
