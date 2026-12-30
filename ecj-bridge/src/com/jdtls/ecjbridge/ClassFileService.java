package com.jdtls.ecjbridge;

import java.io.File;
import java.io.IOException;
import java.io.InputStream;
import java.net.URI;
import java.nio.file.FileSystem;
import java.nio.file.FileSystems;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;
import java.util.jar.Manifest;
import java.util.logging.Logger;
import java.util.stream.Stream;
import java.util.zip.ZipEntry;
import java.util.zip.ZipFile;

import org.eclipse.jdt.core.util.IClassFileReader;
import org.eclipse.jdt.core.util.ISourceAttribute;
import org.eclipse.jdt.internal.compiler.classfmt.ClassFileReader;
import org.eclipse.jdt.internal.compiler.env.IBinaryNestedType;
import org.jetbrains.java.decompiler.main.decompiler.BaseDecompiler;
import org.jetbrains.java.decompiler.main.extern.IFernflowerLogger;
import org.jetbrains.java.decompiler.main.extern.IFernflowerPreferences;
import org.jetbrains.java.decompiler.main.extern.IResultSaver;

/**
 * Class files of libraries and of the JDK (jrt filesystem of the running
 * JVM): locating the binary for a type, its {@code SourceFile} attribute,
 * attached source and the decompiled fallback.  Mirrors jdt.ls
 * {@code SourceContentProvider} (attached source) followed by
 * {@code FernFlowerDecompiler}; all data only, the {@code jdt://} URI is
 * built by the Rust server.
 */
final class ClassFileService {

    private static final Logger LOG = Logger.getLogger(ClassFileService.class.getName());

    /** jdt.ls {@code FernFlowerDecompiler.DECOMPILER_HEADER}. */
    static final String DECOMPILER_HEADER = "// Source code is decompiled from a .class file using FernFlower decompiler (from Intellij IDEA).\n";

    /** Identifies one class file. */
    public static class ClassFileDesc {
        /** Absolute jar/directory path, or the running JDK's {@code lib/jrt-fs.jar} for jrt classes. */
        public String root;
        /** Module name for jrt classes, else null. */
        public String module;
        /** Dotted package name ("" for the default package). */
        public String packageName;
        /** e.g. {@code Map$Entry.class}. */
        public String classFileName;
        /** {@code SourceFile} attribute (output only). */
        public String sourceFileName;

        String binaryPath() {
            String pkg = packageName == null || packageName.isEmpty() ? "" : packageName.replace('.', '/') + "/";
            return pkg + classFileName;
        }

        String key() {
            return root + "|" + module + "|" + binaryPath();
        }

        boolean isJrt() {
            return module != null && !module.isEmpty();
        }
    }

    private ClassFileService() {}

    // ── JDK ───────────────────────────────────────────────────────────────

    private static volatile FileSystem jrt;

    static FileSystem jrt() {
        if (jrt == null) {
            synchronized (ClassFileService.class) {
                if (jrt == null) {
                    try {
                        jrt = FileSystems.getFileSystem(URI.create("jrt:/"));
                    } catch (Exception e) {
                        LOG.warning("No jrt filesystem: " + e);
                    }
                }
            }
        }
        return jrt;
    }

    static String jrtRoot() {
        return Path.of(System.getProperty("java.home"), "lib", "jrt-fs.jar").toString();
    }

    private static final Map<String, List<String>> PACKAGE_MODULES = new ConcurrentHashMap<>();

    private static List<String> modulesOf(String packageName) {
        return PACKAGE_MODULES.computeIfAbsent(packageName, pkg -> {
            FileSystem fs = jrt();
            if (fs == null) {
                return List.of();
            }
            Path dir = fs.getPath("/packages", pkg);
            if (!Files.isDirectory(dir)) {
                return List.of();
            }
            List<String> out = new ArrayList<>();
            try (Stream<Path> s = Files.list(dir)) {
                s.forEach(p -> out.add(p.getFileName().toString()));
            } catch (IOException e) {
                // ignore
            }
            Collections.sort(out);
            return out;
        });
    }

    // ── Jars ──────────────────────────────────────────────────────────────

    private static final Map<String, Set<String>> JAR_ENTRIES = new ConcurrentHashMap<>();

    static Set<String> jarEntries(String jar) {
        File f = new File(jar);
        String key = jar + "@" + f.lastModified();
        return JAR_ENTRIES.computeIfAbsent(key, k -> {
            Set<String> out = new LinkedHashSet<>();
            try (ZipFile z = new ZipFile(f)) {
                z.stream().forEach(e -> out.add(e.getName()));
            } catch (IOException e) {
                // not a jar
            }
            return out;
        });
    }

    static boolean isArchive(String path) {
        String p = path.toLowerCase();
        return p.endsWith(".jar") || p.endsWith(".zip") || (new File(path).isFile());
    }

    // ── Locating ──────────────────────────────────────────────────────────

    /**
     * Locate the class file of the binary type {@code binaryName}
     * ({@code java.util.Map$Entry}) on {@code classpath}, then in the JDK.
     */
    static ClassFileDesc locate(List<String> classpath, String binaryName) {
        if (binaryName == null || binaryName.isEmpty()) {
            return null;
        }
        String internal = binaryName.replace('.', '/');
        int slash = internal.lastIndexOf('/');
        String pkg = slash < 0 ? "" : internal.substring(0, slash).replace('/', '.');
        String file = (slash < 0 ? internal : internal.substring(slash + 1)) + ".class";
        String entry = internal + ".class";
        if (classpath != null) {
            for (String cp : classpath) {
                if (RuntimeImage.isImage(cp)) {
                    try {
                        FileSystem fs = RuntimeImage.open(cp);
                        try (Stream<Path> modules = Files.list(fs.getPath("/modules"))) {
                            for (Path module : modules.toList()) {
                                if (Files.isRegularFile(module.resolve(entry))) {
                                    return desc(cp, module.getFileName().toString(), pkg, file);
                                }
                            }
                        }
                    } catch (IOException e) { /* inaccessible image */ }
                    continue;
                }
                File f = new File(cp);
                boolean found = f.isDirectory() ? new File(f, entry).isFile() : f.isFile() && jarEntries(cp).contains(entry);
                if (found) {
                    return desc(cp, null, pkg, file);
                }
            }
        }
        if (!BridgeOptions.includeRunningVM()) return null;
        for (String module : modulesOf(pkg)) {
            FileSystem fs = jrt();
            if (fs != null && Files.isRegularFile(fs.getPath("/modules", module, entry))) {
                return desc(jrtRoot(), module, pkg, file);
            }
        }
        return null;
    }

    /**
     * {@code ClassFileUtil.getURI}-style lookup: package and simple name
     * match case-insensitively ({@code SearchPattern.R_EXACT_MATCH}).
     */
    static ClassFileDesc locateIgnoreCase(List<String> classpath, String fqn) {
        ClassFileDesc exact = locate(classpath, fqn);
        if (exact != null) {
            return exact;
        }
        String wanted = fqn.replace('.', '/').toLowerCase() + ".class";
        if (classpath != null) {
            for (String cp : classpath) {
                File f = new File(cp);
                if (f.isFile()) {
                    for (String e : jarEntries(cp)) {
                        if (e.toLowerCase().equals(wanted)) {
                            return locate(List.of(cp), e.substring(0, e.length() - 6));
                        }
                    }
                }
            }
        }
        int dot = fqn.lastIndexOf('.');
        String pkg = dot < 0 ? "" : fqn.substring(0, dot);
        if (!BridgeOptions.includeRunningVM()) {
            if (classpath != null) for (String cp : classpath) {
                if (!RuntimeImage.isImage(cp)) continue;
                TypeIndex.BinaryRoot root = TypeIndex.jrt(cp, true);
                for (String name : root.binaryNames) {
                    if ((name + ".class").equalsIgnoreCase(wanted)) return locate(List.of(cp), name.replace('/', '.'));
                }
            }
            return null;
        }
        FileSystem fs = jrt();
        if (fs != null) {
            try (Stream<Path> s = Files.list(fs.getPath("/packages"))) {
                for (Path p : (Iterable<Path>) s::iterator) {
                    String name = p.getFileName().toString();
                    if (name.equalsIgnoreCase(pkg)) {
                        for (String module : modulesOf(name)) {
                            Path dir = fs.getPath("/modules", module, name.replace('.', '/'));
                            try (Stream<Path> files = Files.list(dir)) {
                                for (Path cf : (Iterable<Path>) files::iterator) {
                                    String fn = cf.getFileName().toString();
                                    if (fn.equalsIgnoreCase(fqn.substring(dot + 1) + ".class")) {
                                        return desc(jrtRoot(), module, name, fn);
                                    }
                                }
                            }
                        }
                    }
                }
            } catch (IOException e) {
                // ignore
            }
        }
        return null;
    }

    private static ClassFileDesc desc(String root, String module, String pkg, String file) {
        ClassFileDesc d = new ClassFileDesc();
        d.root = root;
        d.module = module;
        d.packageName = pkg;
        d.classFileName = file;
        d.sourceFileName = sourceFileName(bytes(d));
        return d;
    }

    /** Fill {@code sourceFileName} for a descriptor coming from Rust. */
    static ClassFileDesc complete(ClassFileDesc d) {
        if (d != null && d.sourceFileName == null) {
            d.sourceFileName = sourceFileName(bytes(d));
        }
        return d;
    }

    // ── Bytes ─────────────────────────────────────────────────────────────

    /** Opaque class-file metadata, including bytecode line-number tables. */
    static Map<String, Object> bytecodeFacts(ClassFileDesc desc) {
        Map<String, Object> facts = bytecodeFacts(bytes(desc));
        if (!facts.isEmpty() && !desc.classFileName.endsWith("$.class")) {
            Map<String, Object> related = bytecodeFacts(bytes(desc, desc.binaryPath().replaceAll("\\.class$", "\\$.class")));
            if (!related.isEmpty()) facts.put("companionClass", related);
        }
        return facts;
    }

    private static Map<String, Object> bytecodeFacts(byte[] bytes) {
        if (bytes == null) return Map.of();
        IClassFileReader reader = org.eclipse.jdt.core.ToolFactory.createDefaultClassFileReader(
                new java.io.ByteArrayInputStream(bytes), IClassFileReader.ALL);
        if (reader == null) return Map.of();
        Map<String, Object> facts = new LinkedHashMap<>();
        facts.put("className", new String(reader.getClassName()));
        ISourceAttribute source = reader.getSourceFileAttribute();
        if (source != null) facts.put("sourceFile", new String(source.getSourceFileName()));
        List<Map<String, Object>> methods = new ArrayList<>();
        for (org.eclipse.jdt.core.util.IMethodInfo method : reader.getMethodInfos()) {
            Map<String, Object> info = new LinkedHashMap<>();
            info.put("name", new String(method.getName()));
            info.put("descriptor", new String(method.getDescriptor()));
            var code = method.getCodeAttribute();
            var lines = code == null ? null : code.getLineNumberAttribute();
            info.put("lineNumbers", lines == null ? new int[0][] : lines.getLineNumberTable());
            methods.add(info);
        }
        facts.put("methods", methods);
        List<String> annotations = new ArrayList<>();
        for (var attribute : reader.getAttributes()) {
            org.eclipse.jdt.core.util.IAnnotation[] values = null;
            if (attribute instanceof org.eclipse.jdt.core.util.IRuntimeVisibleAnnotationsAttribute visible) values = visible.getAnnotations();
            if (attribute instanceof org.eclipse.jdt.core.util.IRuntimeInvisibleAnnotationsAttribute invisible) values = invisible.getAnnotations();
            if (values != null) for (var annotation : values) annotations.add(new String(annotation.getTypeName()));
        }
        facts.put("annotations", annotations);
        return facts;
    }

    static byte[] bytes(ClassFileDesc d) {
        return bytes(d, d.binaryPath());
    }

    static byte[] bytes(ClassFileDesc d, String entry) {
        try {
            if (d.isJrt()) {
                FileSystem fs = RuntimeImage.open(d.root);
                Path p = fs == null ? null : fs.getPath("/modules", d.module, entry);
                return p != null && Files.isRegularFile(p) ? Files.readAllBytes(p) : null;
            }
            File f = new File(d.root);
            if (f.isDirectory()) {
                File cf = new File(f, entry);
                return cf.isFile() ? Files.readAllBytes(cf.toPath()) : null;
            }
            if (!f.isFile()) {
                return null;
            }
            try (ZipFile z = new ZipFile(f)) {
                ZipEntry e = z.getEntry(entry);
                if (e == null) {
                    return null;
                }
                try (InputStream in = z.getInputStream(e)) {
                    return in.readAllBytes();
                }
            }
        } catch (IOException e) {
            return null;
        }
    }

    /** jdt.ls {@code SourceFileAttributeReader.getSourceFileName}. */
    static String sourceFileName(byte[] bytes) {
        if (bytes == null || bytes.length == 0) {
            return null;
        }
        try {
            IClassFileReader reader = new org.eclipse.jdt.internal.core.util.ClassFileReader(bytes, IClassFileReader.CLASSFILE_ATTRIBUTES);
            if (reader == null) {
                return null;
            }
            ISourceAttribute attr = reader.getSourceFileAttribute();
            if (attr == null || attr.getSourceFileName() == null || attr.getSourceFileName().length == 0) {
                return null;
            }
            return new String(attr.getSourceFileName());
        } catch (Exception e) {
            return null;
        }
    }

    /** BinaryType.sourceFileName's fallback used to group PossibleMatches. */
    static String searchSourceFileName(ClassFileDesc desc) {
        String source = sourceFileName(bytes(desc));
        if (source != null) return source.substring(source.lastIndexOf('/') + 1);
        byte[] bytes = bytes(desc);
        if (bytes == null) return null;
        try {
            ClassFileReader reader = new ClassFileReader(bytes, null);
            String name = desc.classFileName.substring(0, desc.classFileName.length() - 6);
            if (reader.isMember()) {
                String outer = topLevelBinaryName(desc);
                return outer.substring(outer.lastIndexOf('.') + 1) + ".java";
            }
            if (reader.isLocal() || reader.isAnonymous()) {
                int separator = name.indexOf('$');
                return (separator < 0 ? name : name.substring(0, separator)) + ".java";
            }
            int separator = name.lastIndexOf('$');
            return (separator < 0 ? name : org.eclipse.jdt.internal.core.util.Util.localTypeName(
                    name, separator, name.length())) + ".java";
        } catch (Exception failure) {
            return null;
        }
    }

    /** Binary name of the top-level type of a class file ({@code Map$Entry.class} → {@code java.util.Map}). */
    static String topLevelBinaryName(ClassFileDesc d) {
        String simple = d.classFileName.substring(0, d.classFileName.length() - ".class".length());
        byte[] b = bytes(d);
        String top = simple;
        try {
            if (b != null) {
                ClassFileReader r = new ClassFileReader(b, null);
                char[] enclosing = r.getEnclosingTypeName();
                String current = new String(r.getName());
                while (enclosing != null) {
                    current = new String(enclosing);
                    ClassFileDesc outer = new ClassFileDesc();
                    outer.root = d.root;
                    outer.module = d.module;
                    outer.packageName = d.packageName;
                    outer.classFileName = current.substring(current.lastIndexOf('/') + 1) + ".class";
                    byte[] ob = bytes(outer);
                    if (ob == null) {
                        break;
                    }
                    enclosing = new ClassFileReader(ob, null).getEnclosingTypeName();
                }
                top = current.substring(current.lastIndexOf('/') + 1);
            }
        } catch (Exception e) {
            // keep simple name
        }
        return d.packageName == null || d.packageName.isEmpty() ? top : d.packageName + "." + top;
    }

    // ── Contents ──────────────────────────────────────────────────────────

    /** Content shown for a class file: attached source, else decompiled, else "". */
    static String contents(ClassFileDesc d, Map<String, String> attachments) {
        if (d == null || bytes(d) == null) {
            return "";
        }
        String src = attachedSource(d, attachments);
        if (src != null) {
            return src;
        }
        String dec = decompile(d);
        return dec == null ? "" : dec;
    }

    /**
     * Whether {@link #attachedSource} would find the source, without reading it: a
     * search of a library asks this of every class that may match, several times.
     */
    static boolean hasAttachedSource(ClassFileDesc d, Map<String, String> attachments) {
        String[] location = sourceLocation(d, attachments);
        if (location == null) return false;
        String archive = location[0];
        String entry = location[1];
        if (SOURCE_CACHE.containsKey(archive + "!" + entry)) return true;
        File f = new File(archive);
        if (f.isDirectory()) return new File(f, entry).isFile();
        if (!f.isFile()) return false;
        try {
            SourceArchive open = sourceArchive(f);
            return open.zip.getEntry(entry) != null || open.tails().contains(location[2]);
        } catch (IOException | IllegalStateException e) {
            return false;
        }
    }

    private static final Map<String, String> SOURCE_CACHE = Collections.synchronizedMap(new LinkedHashMap<>(64, 0.75f, true) {
        @Override
        protected boolean removeEldestEntry(Map.Entry<String, String> eldest) {
            return size() > DECOMPILER_CACHE_SIZE;
        }
    });

    /**
     * Where the source of the class file is attached: the archive (or folder), the
     * entry in it, and the entry's path below a source root nested in the archive.
     * Null without an attachment.
     */
    private static String[] sourceLocation(ClassFileDesc d, Map<String, String> attachments) {
        String archive;
        String prefix = "";
        if (d.isJrt()) {
            archive = attachments == null ? null : attachments.get(d.root);
            if (archive == null) {
                Path srcZip = Path.of(d.root).getParent().resolve("src.zip");
                if (!Files.isRegularFile(srcZip)) return null;
                archive = srcZip.toString();
            }
            prefix = d.module + "/";
        } else {
            archive = attachments == null ? null : attachments.get(d.root);
            if (archive == null) {
                return null;
            }
        }
        String top = topLevelBinaryName(d);
        String srcName = d.sourceFileName != null ? d.sourceFileName : sourceFileName(bytes(d));
        if (srcName == null) {
            srcName = top.substring(top.lastIndexOf('.') + 1) + ".java";
        }
        String pkgPath = d.packageName == null || d.packageName.isEmpty() ? "" : d.packageName.replace('.', '/') + "/";
        return new String[] { archive, prefix + pkgPath + srcName, "/" + pkgPath + srcName };
    }

    /** Source of the class file from its source attachment (jdt.ls {@code SourceContentProvider}). */
    static String attachedSource(ClassFileDesc d, Map<String, String> attachments) {
        String[] location = sourceLocation(d, attachments);
        if (location == null) return null;
        String key = location[0] + "!" + location[1];
        String cached = SOURCE_CACHE.get(key);
        if (cached != null) {
            return cached;
        }
        String result = readSourceEntry(location[0], location[1], location[2]);
        if (result != null) {
            SOURCE_CACHE.put(key, result);
        }
        return result;
    }

    private static String readSourceEntry(String archive, String entry, String suffix) {
        File f = new File(archive);
        try {
            if (f.isDirectory()) {
                File s = new File(f, entry);
                return s.isFile() ? Files.readString(s.toPath()) : null;
            }
            if (!f.isFile()) {
                return null;
            }
            ZipFile z = sourceArchive(f).zip;
            ZipEntry e = z.getEntry(entry);
            if (e == null) {
                // Source roots nested inside the archive (SourceMapper root detection).
                e = z.stream().filter(x -> ("/" + x.getName()).endsWith(suffix)).findFirst().orElse(null);
            }
            if (e == null) {
                return null;
            }
            try (InputStream in = z.getInputStream(e)) {
                return new String(in.readAllBytes(), java.nio.charset.StandardCharsets.UTF_8);
            }
        } catch (IOException | IllegalStateException e) {
            return null;
        }
    }

    private static final class SourceArchive {
        final ZipFile zip;
        final long size;
        final long modified;
        private volatile Set<String> tails;

        SourceArchive(ZipFile zip, long size, long modified) {
            this.zip = zip;
            this.size = size;
            this.modified = modified;
        }

        /**
         * Every entry's path below each of its folders, with a leading slash: an entry
         * whose path ends with {@code /pkg/Name.java} is the source of that class
         * below a source root nested in the archive.
         */
        Set<String> tails() {
            Set<String> known = tails;
            if (known == null) {
                Set<String> all = new java.util.HashSet<>();
                zip.stream().forEach(entry -> {
                    String name = "/" + entry.getName();
                    for (int slash = 0; slash >= 0; slash = name.indexOf('/', slash + 1)) {
                        all.add(name.substring(slash));
                    }
                });
                tails = known = all;
            }
            return known;
        }
    }

    private static final Map<String, SourceArchive> SOURCE_ARCHIVES = new java.util.concurrent.ConcurrentHashMap<>();

    /**
     * The source archive {@code file}, kept open: opening one reads its whole
     * directory (20,000 entries for a JDK's {@code src.zip}), and a search of the
     * library asks for the sources of thousands of classes. An archive replaced on
     * disk is opened again; the one it replaces, and those dropped here, are closed
     * when nothing reads them any more (by {@code ZipFile}'s cleaner).
     */
    private static SourceArchive sourceArchive(File file) throws IOException {
        String path = file.getPath();
        long size = file.length();
        long modified = file.lastModified();
        SourceArchive open = SOURCE_ARCHIVES.get(path);
        if (open == null || open.size != size || open.modified != modified) {
            if (SOURCE_ARCHIVES.size() >= 16) SOURCE_ARCHIVES.clear();
            open = new SourceArchive(new ZipFile(file), size, modified);
            SOURCE_ARCHIVES.put(path, open);
        }
        return open;
    }

    private static final int DECOMPILER_CACHE_SIZE = Integer.getInteger("jdt.ls.decompiler.cacheSize", 100);

    private static final Map<String, Decompiled> DECOMPILED = Collections.synchronizedMap(new LinkedHashMap<>(64, 0.75f, true) {
        @Override
        protected boolean removeEldestEntry(Map.Entry<String, Decompiled> eldest) {
            return size() > 100;
        }
    });

    /**
     * jdt.ls {@code FernFlowerDecompiler}: decompile the top-level class of
     * {@code d} together with its (recursively) declared member types.
     */
    static final class Decompiled {
        final String content;
        final int[] rawLineMappings;
        Decompiled(String content, int[] rawLineMappings) { this.content = content; this.rawLineMappings = rawLineMappings; }
    }

    static String decompile(ClassFileDesc d) {
        Decompiled result = decompileResult(d);
        return result == null ? null : DECOMPILER_HEADER + result.content;
    }

    /** Raw decompiler text and line pairs; provider policy is implemented in Rust. */
    static Decompiled decompileResult(ClassFileDesc d) {
        return decompileResult(d, false);
    }

    static Decompiled decompileResult(ClassFileDesc d, boolean dumpOriginalLines) {

        String top = topLevelBinaryName(d);
        ClassFileDesc topDesc = new ClassFileDesc();
        topDesc.root = d.root;
        topDesc.module = d.module;
        topDesc.packageName = d.packageName;
        topDesc.classFileName = top.substring(top.lastIndexOf('.') + 1) + ".class";
        String key = topDesc.key() + "|dumpOriginalLines=" + dumpOriginalLines;
        Decompiled cached = DECOMPILED.get(key);
        if (cached != null) {
            return cached;
        }
        Map<String, byte[]> bytecode = new LinkedHashMap<>();
        List<File> files = new ArrayList<>();
        collectMembers(topDesc, bytecode, files, new LinkedHashSet<>());
        if (files.isEmpty()) {
            return null;
        }
        Map<String, Object> options = new HashMap<>();
        options.put(IFernflowerPreferences.HIDE_DEFAULT_CONSTRUCTOR, "0");
        options.put(IFernflowerPreferences.IGNORE_INVALID_BYTECODE, "1");
        options.put(IFernflowerPreferences.REMOVE_SYNTHETIC, "1");
        options.put(IFernflowerPreferences.REMOVE_BRIDGE, "1");
        options.put(IFernflowerPreferences.DECOMPILE_GENERIC_SIGNATURES, "1");
        options.put(IFernflowerPreferences.DECOMPILE_INNER, "1");
        options.put(IFernflowerPreferences.DECOMPILE_ENUM, "1");
        options.put(IFernflowerPreferences.LOG_LEVEL, IFernflowerLogger.Severity.ERROR.name());
        options.put(IFernflowerPreferences.ASCII_STRING_CHARACTERS, "0");
        options.put(IFernflowerPreferences.BYTECODE_SOURCE_MAPPING, "1");
        if (dumpOriginalLines) {
            options.put(IFernflowerPreferences.DUMP_ORIGINAL_LINES, "1");
        }
        final String[] content = new String[1];
        final int[][] rawLineMappings = new int[1][];
        IResultSaver saver = new IResultSaver() {
            @Override public void saveFolder(String path) {}
            @Override public void copyFile(String source, String path, String entryName) {}
            @Override public void saveClassFile(String path, String qualifiedName, String entryName, String c, int[] mapping) {
                content[0] = c;
                rawLineMappings[0] = mapping;
            }
            @Override public void createArchive(String path, String archiveName, Manifest manifest) {}
            @Override public void saveDirEntry(String path, String archiveName, String entryName) {}
            @Override public void copyEntry(String source, String path, String archiveName, String entry) {}
            @Override public void saveClassEntry(String path, String archiveName, String qualifiedName, String entryName, String c) {}
            @Override public void closeArchive(String path, String archiveName) {}
        };
        try {
            BaseDecompiler fernflower = new BaseDecompiler((externalPath, internalPath) -> {
                byte[] b = bytecode.get(externalPath);
                if (b == null) {
                    throw new IOException("Class file not found: " + externalPath);
                }
                return b;
            }, saver, options, new IFernflowerLogger() {
                @Override public void writeMessage(String message, Severity severity) {}
                @Override public void writeMessage(String message, Severity severity, Throwable t) {}
            });
            for (File f : files) {
                fernflower.addSource(f);
            }
            fernflower.decompileContext();
        } catch (Throwable t) {
            LOG.warning("FernFlower failed for " + key + ": " + t);
            return null;
        }
        if (content[0] == null) {
            return null;
        }
        Decompiled result = new Decompiled(content[0], rawLineMappings[0]);
        DECOMPILED.put(key, result);
        return result;
    }

    private static void collectMembers(ClassFileDesc d, Map<String, byte[]> bytecode, List<File> files, Set<String> seen) {
        if (!seen.add(d.classFileName)) {
            return;
        }
        byte[] b = bytes(d);
        if (b == null) {
            return;
        }
        File f = new File(d.classFileName).getAbsoluteFile();
        files.add(f);
        bytecode.put(f.getPath(), b);
        try {
            ClassFileReader r = new ClassFileReader(b, null);
            IBinaryNestedType[] members = r.getMemberTypes();
            if (members == null) {
                return;
            }
            for (IBinaryNestedType m : members) {
                String name = new String(m.getName());
                ClassFileDesc md = new ClassFileDesc();
                md.root = d.root;
                md.module = d.module;
                md.packageName = d.packageName;
                md.classFileName = name.substring(name.lastIndexOf('/') + 1) + ".class";
                collectMembers(md, bytecode, files, seen);
            }
        } catch (Exception e) {
            // ignore malformed
        }
    }

    /** Unit name used when parsing the class file's contents ("/java/util/Map.java"). */
    static String unitName(ClassFileDesc d) {
        if (d.sourceFileName != null) {
            String pkg = d.packageName == null || d.packageName.isEmpty() ? "" : d.packageName.replace('.', '/') + "/";
            return "/" + pkg + d.sourceFileName;
        }
        String top = topLevelBinaryName(d);
        return "/" + top.replace('.', '/') + ".java";
    }
}
