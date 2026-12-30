package com.jdtls.ecjbridge;

import java.io.File;
import java.util.ArrayList;
import java.util.List;

import org.eclipse.jdt.core.dom.IBinding;
import org.eclipse.jdt.core.dom.IMethodBinding;
import org.eclipse.jdt.core.dom.ITypeBinding;
import org.eclipse.jdt.core.dom.IVariableBinding;
import org.eclipse.jdt.core.util.IClassFileReader;
import org.eclipse.jdt.core.util.IConstantPool;
import org.eclipse.jdt.core.util.IConstantPoolConstant;
import org.eclipse.jdt.core.util.IConstantPoolEntry;

import com.jdtls.ecjbridge.ClassFileService.ClassFileDesc;

/**
 * Library class files that reference a binary element — the binary part of
 * the JDT search index, computed from constant pools on demand.
 */
final class LibraryReferences {

    private LibraryReferences() {}

    static List<ClassFileDesc> candidates(String library, IBinding element, ITypeBinding owner,
            java.util.Set<String> systemModules) {
        return candidates(library, element, owner, systemModules, false);
    }

    static List<ClassFileDesc> candidates(String library, IBinding element, ITypeBinding owner,
            java.util.Set<String> systemModules, boolean declarations) {
        if (RuntimeImage.isImage(library)) {
            return jrtCandidates(library, element, owner, systemModules, declarations);
        }
        List<ClassFileDesc> out = new ArrayList<>();
        File f = new File(library);
        if (!f.isFile()) {
            return out;
        }
        String ownerInternal = owner.getTypeDeclaration().getBinaryName();
        if (ownerInternal == null) {
            return out;
        }
        ownerInternal = ownerInternal.replace('.', '/');
        String member = element instanceof ITypeBinding ? null : element.getName();
        byte[] needle = (member == null ? owner.getTypeDeclaration().getName()
                : element instanceof IMethodBinding m && m.isConstructor()
                ? ownerInternal : member).getBytes(java.nio.charset.StandardCharsets.UTF_8);
        Target target = Target.of(element);
        List<String> entries = new ArrayList<>(ClassFileService.jarEntries(library));
        java.util.Collections.sort(entries);
        for (String entry : entries) {
            if (!entry.endsWith(".class") || entry.endsWith("module-info.class")) {
                continue;
            }
            int slash = entry.lastIndexOf('/');
            ClassFileDesc d = new ClassFileDesc();
            d.root = library;
            d.packageName = slash < 0 ? "" : entry.substring(0, slash).replace('/', '.');
            d.classFileName = entry.substring(slash + 1);
            byte[] bytes = ClassFileService.bytes(d);
            if (bytes == null || !contains(bytes, needle)) {
                continue;
            }
            String self = entry.substring(0, entry.length() - ".class".length());
            if (references(bytes, self, ownerInternal, member, target, declarations)) {
                out.add(d);
            }
        }
        return out;
    }

    /**
     * Whether a class file of the application libraries (archives and class folders)
     * refers to the type with this binary name, or to its {@code member}.
     */
    static boolean anyReferences(List<String> classpath, String type, String member) {
        String owner = type.replace('.', '/');
        byte[] needle = (member == null ? owner : member).getBytes(java.nio.charset.StandardCharsets.UTF_8);
        for (String library : classpath) {
            if (RuntimeImage.isImage(library)) continue;
            File file = new File(library);
            try {
                if (file.isFile()) {
                    try (java.util.zip.ZipFile zip = new java.util.zip.ZipFile(file)) {
                        for (var entries = zip.entries(); entries.hasMoreElements();) {
                            var entry = entries.nextElement();
                            if (!entry.getName().endsWith(".class")) continue;
                            try (java.io.InputStream in = zip.getInputStream(entry)) {
                                if (refersTo(in.readAllBytes(), owner, member, needle)) return true;
                            }
                        }
                    }
                } else if (file.isDirectory()) {
                    List<java.nio.file.Path> classes;
                    try (java.util.stream.Stream<java.nio.file.Path> paths = java.nio.file.Files.walk(file.toPath())) {
                        classes = paths.filter(p -> p.toString().endsWith(".class")).toList();
                    }
                    for (java.nio.file.Path path : classes) {
                        if (refersTo(java.nio.file.Files.readAllBytes(path), owner, member, needle)) return true;
                    }
                }
            } catch (java.io.IOException | java.io.UncheckedIOException unreadable) {
                // An unreadable library refers to nothing.
            }
        }
        return false;
    }

    private static boolean refersTo(byte[] bytes, String owner, String member, byte[] needle) {
        if (!contains(bytes, needle)) return false;
        IClassFileReader reader;
        try {
            reader = new org.eclipse.jdt.internal.core.util.ClassFileReader(bytes, IClassFileReader.CONSTANT_POOL);
        } catch (Exception malformed) {
            return false;
        }
        String self = new String(reader.getClassName());
        if (self.equals(owner) || self.startsWith(owner + "$")) return false;
        IConstantPool pool = reader.getConstantPool();
        for (int i = 1; i < pool.getConstantPoolCount(); i++) {
            int kind = pool.getEntryKind(i);
            if (member == null) {
                if (kind == IConstantPoolConstant.CONSTANT_Class && owner.equals(new String(pool.decodeEntry(i).getClassInfoName()))
                        || kind == IConstantPoolConstant.CONSTANT_Utf8 && new String(pool.decodeEntry(i).getUtf8Value()).contains("L" + owner + ";")) {
                    return true;
                }
            } else if (kind == IConstantPoolConstant.CONSTANT_Fieldref || kind == IConstantPoolConstant.CONSTANT_Methodref
                    || kind == IConstantPoolConstant.CONSTANT_InterfaceMethodref) {
                IConstantPoolEntry entry = pool.decodeEntry(i);
                char[] name = kind == IConstantPoolConstant.CONSTANT_Fieldref ? entry.getFieldName() : entry.getMethodName();
                if (owner.equals(new String(entry.getClassName())) && member.equals(new String(name))) return true;
            }
        }
        return false;
    }

    /** Class files of the JDK (jrt modules in name order) referencing {@code element}. */
    static List<ClassFileDesc> jrtCandidates(String library, IBinding element, ITypeBinding owner,
            java.util.Set<String> systemModules) {
        return jrtCandidates(library, element, owner, systemModules, false);
    }

    static List<ClassFileDesc> jrtCandidates(String library, IBinding element, ITypeBinding owner,
            java.util.Set<String> systemModules, boolean declarations) {
        List<ClassFileDesc> out = new ArrayList<>();
        java.nio.file.FileSystem fs;
        try {
            fs = library == null ? ClassFileService.jrt() : RuntimeImage.open(library);
        } catch (java.io.IOException failure) {
            throw new IllegalStateException("cannot read runtime image", failure);
        }
        String ownerInternal = owner.getTypeDeclaration().getBinaryName();
        if (fs == null || ownerInternal == null) {
            return out;
        }
        ownerInternal = ownerInternal.replace('.', '/');
        String member = element instanceof ITypeBinding ? null : element.getName();
        byte[] needle = (member == null ? owner.getTypeDeclaration().getName()
                : element instanceof IMethodBinding m && m.isConstructor()
                ? ownerInternal : member).getBytes(java.nio.charset.StandardCharsets.UTF_8);
        List<String> modules = new ArrayList<>();
        try (java.util.stream.Stream<java.nio.file.Path> s = java.nio.file.Files.list(fs.getPath("/modules"))) {
            s.forEach(p -> modules.add(p.getFileName().toString()));
        } catch (java.io.IOException e) {
            return out;
        }
        // SearchDocument paths include the slash after the module. For a
        // prefix such as java.xml, '.' in java.xml.crypto sorts before '/'.
        modules.sort(java.util.Comparator.comparing(module -> module + "/"));
        String root = library == null ? ClassFileService.jrtRoot() : library;
        record Entry(String module, java.nio.file.Path base, String name) {}
        List<Entry> all = new ArrayList<>();
        for (String module : modules) {
            if (systemModules != null && !systemModules.contains(module)) continue;
            java.nio.file.Path base = fs.getPath("/modules", module);
            List<String> entries = new ArrayList<>();
            try (java.util.stream.Stream<java.nio.file.Path> s = java.nio.file.Files.walk(base)) {
                s.forEach(p -> {
                    String rel = base.relativize(p).toString();
                    if (rel.endsWith(".class") && !rel.endsWith("module-info.class")) {
                        entries.add(rel);
                    }
                });
            } catch (java.io.IOException e) {
                continue;
            }
            java.util.Collections.sort(entries);
            for (String entry : entries) all.add(new Entry(module, base, entry));
        }
        // Every class file of the image is read and tested, each on its own: in
        // runs of a few hundred on the search's threads, which have nothing else
        // to do until the candidates are known. Their order is kept.
        Target target = Target.of(element);
        String ownerName = ownerInternal;
        List<java.util.function.Supplier<List<ClassFileDesc>>> runs = new ArrayList<>();
        for (int start = 0; start < all.size(); start += SCAN_RUN) {
            List<Entry> run = all.subList(start, Math.min(all.size(), start + SCAN_RUN));
            runs.add(() -> {
                List<ClassFileDesc> found = new ArrayList<>();
                for (Entry entry : run) {
                    byte[] bytes;
                    try {
                        bytes = java.nio.file.Files.readAllBytes(entry.base().resolve(entry.name()));
                    } catch (java.io.IOException e) {
                        continue;
                    }
                    if (!contains(bytes, needle)) {
                        continue;
                    }
                    String self = entry.name().substring(0, entry.name().length() - ".class".length());
                    if (references(bytes, self, ownerName, member, target, declarations)) {
                        int slash = entry.name().lastIndexOf('/');
                        ClassFileDesc d = new ClassFileDesc();
                        d.root = root;
                        d.module = entry.module();
                        d.packageName = slash < 0 ? "" : entry.name().substring(0, slash).replace('/', '.');
                        d.classFileName = entry.name().substring(slash + 1);
                        found.add(d);
                    }
                }
                return found;
            });
        }
        for (List<ClassFileDesc> found : SearchBatches.inOrder(runs)) out.addAll(found);
        return out;
    }

    /** Class files tested per task of a scan of a runtime image. */
    private static final int SCAN_RUN = 512;

    /**
     * What the test of a class file reads of the searched element. Bindings are not
     * read from several threads, so these are taken once, by the thread that owns them.
     */
    private record Target(String typeName, boolean method, boolean constructor, int parameters, boolean variable) {
        static Target of(IBinding element) {
            IMethodBinding method = element instanceof IMethodBinding m ? m : null;
            return new Target(element instanceof ITypeBinding type ? type.getTypeDeclaration().getName() : null,
                    method != null, method != null && method.isConstructor(),
                    method == null ? 0 : method.getParameterTypes().length, element instanceof IVariableBinding);
        }
    }

    private static boolean references(byte[] bytes, String self, String owner, String member, Target element,
            boolean declarations) {
        if (element.typeName() != null) {
            return BinaryIndexFacts.typeReferences(bytes).contains(element.typeName());
        }
        IClassFileReader reader;
        try {
            reader = new org.eclipse.jdt.internal.core.util.ClassFileReader(bytes,
                    IClassFileReader.CONSTANT_POOL | (declarations ? IClassFileReader.METHOD_INFOS : 0));
        } catch (Exception e) {
            return false;
        }
        IConstantPool pool = reader.getConstantPool();
        // ALL_OCCURRENCES queries both METHOD_REF and METHOD_DECL index
        // categories. Declaration candidates also affect the compiler batch
        // even when their declaring type later fails to match the target.
        if (declarations && element.method() && reader.getMethodInfos() != null) {
            for (var declaration : reader.getMethodInfos()) {
                if (element.constructor() != declaration.isConstructor()) continue;
                if (element.constructor() ? !self.equals(owner)
                        : !member.equals(new String(declaration.getName()))) continue;
                if (element.parameters() == org.eclipse.jdt.core.Signature
                        .getParameterCount(declaration.getDescriptor())) return true;
            }
        }
        String descriptor = "L" + owner + ";";
        for (int i = 1; i < pool.getConstantPoolCount(); i++) {
            int kind = pool.getEntryKind(i);
            IConstantPoolEntry e;
            switch (kind) {
                case IConstantPoolConstant.CONSTANT_Class -> {
                    if (member == null && !self.equals(owner) && !self.startsWith(owner + "$")) {
                        e = pool.decodeEntry(i);
                        if (owner.equals(new String(e.getClassInfoName()))) {
                            return true;
                        }
                    }
                }
                case IConstantPoolConstant.CONSTANT_Utf8 -> {
                    if (member == null && !self.equals(owner) && !self.startsWith(owner + "$")) {
                        e = pool.decodeEntry(i);
                        if (new String(e.getUtf8Value()).contains(descriptor)) {
                            return true;
                        }
                    }
                }
                case IConstantPoolConstant.CONSTANT_Fieldref -> {
                    if (element.variable()) {
                        e = pool.decodeEntry(i);
                        // FieldPattern's index key is the selector. Resolving
                        // the attached source later decides the declaring type,
                        // including references which occur only in Javadoc.
                        if (member.equals(new String(e.getFieldName()))) {
                            return true;
                        }
                    }
                }
                case IConstantPoolConstant.CONSTANT_Methodref, IConstantPoolConstant.CONSTANT_InterfaceMethodref -> {
                    if (element.method()) {
                        e = pool.decodeEntry(i);
                        String name = element.constructor() ? "<init>" : member;
                        if ((!element.constructor() || owner.equals(new String(e.getClassName())))
                                && name.equals(new String(e.getMethodName()))
                                && element.parameters() == org.eclipse.jdt.core.Signature
                                        .getParameterCount(e.getMethodDescriptor())) {
                            return true;
                        }
                    }
                }
                default -> {
                }
            }
        }
        return false;
    }

    private static boolean contains(byte[] hay, byte[] needle) {
        outer:
        for (int i = 0; i + needle.length <= hay.length; i++) {
            for (int j = 0; j < needle.length; j++) {
                if (hay[i + j] != needle[j]) {
                    continue outer;
                }
            }
            return true;
        }
        return false;
    }
}
