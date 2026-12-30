package com.jdtls.ecjbridge;

import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.jar.JarFile;

import org.eclipse.jdt.internal.compiler.classfmt.ClassFileReader;
import org.eclipse.jdt.internal.compiler.classfmt.ClassFormatException;
import org.eclipse.jdt.internal.compiler.env.AutomaticModuleNaming;
import org.eclipse.jdt.internal.compiler.env.IModule;

/** The modules of the libraries that declare a package or a type (AddModuleRequiresCorrectionProposalCore). */
final class ModuleSearch {
    private ModuleSearch() {
    }

    static List<String> modulesDeclaring(List<String> classpath, String name, boolean isPackage) {
        String path = name.replace('.', '/');
        Set<String> out = new LinkedHashSet<>();
        for (String library : classpath) {
            try {
                if (RuntimeImage.isImage(library)) {
                    try (var modules = Files.list(RuntimeImage.open(library).getPath("/modules"))) {
                        for (Path module : modules.sorted().toList()) {
                            if (isPackage ? hasClasses(module.resolve(path)) : Files.isRegularFile(module.resolve(path + ".class")))
                                out.add(module.getFileName().toString());
                        }
                    }
                } else if (library.endsWith(".jar") && Files.isRegularFile(Path.of(library))) {
                    String module = jarModule(library, path, isPackage);
                    if (module != null) out.add(module);
                }
            } catch (IOException | ClassFormatException unreadable) {
                // An unreadable library declares nothing.
            }
        }
        return new ArrayList<>(out);
    }

    /** The library module that declares a type (OrganizeImportsOperation.findRequiredModules). */
    record TypeModule(String module, String library, boolean system, boolean exported) {
    }

    /** The first library declaring each type, by binary name with dots, visible to the module {@code current}. */
    static Map<String, TypeModule> typeModules(List<String> classpath, List<String> names, String current) {
        Map<String, TypeModule> out = new HashMap<>();
        for (String library : classpath) {
            boolean system = RuntimeImage.isImage(library);
            if (!system && !(library.endsWith(".jar") && Files.isRegularFile(Path.of(library)))) continue;
            try {
                if (system) {
                    try (var modules = Files.list(RuntimeImage.open(library).getPath("/modules"))) {
                        for (Path module : modules.sorted().toList()) {
                            IModule descriptor = null;
                            for (String name : names) {
                                if (out.containsKey(name) || !Files.isRegularFile(module.resolve(name.replace('.', '/') + ".class"))) continue;
                                if (descriptor == null) descriptor = descriptor(Files.readAllBytes(module.resolve("module-info.class")));
                                out.put(name, new TypeModule(module.getFileName().toString(), library, true, exports(descriptor, name, current)));
                            }
                        }
                    }
                } else {
                    try (JarFile jar = new JarFile(library)) {
                        for (String name : names) {
                            if (out.containsKey(name) || jar.getEntry(name.replace('.', '/') + ".class") == null) continue;
                            IModule descriptor = descriptor(jar);
                            if (descriptor != null) {
                                out.put(name, new TypeModule(new String(descriptor.name()), library, false, exports(descriptor, name, current)));
                            } else {
                                char[] automatic = AutomaticModuleNaming.determineAutomaticModuleName(library);
                                if (automatic != null) out.put(name, new TypeModule(new String(automatic), library, false, true));
                            }
                        }
                    }
                }
            } catch (IOException | ClassFormatException unreadable) {
                // An unreadable library declares nothing.
            }
        }
        return out;
    }

    /** {@code roots} and every library module they require transitively. */
    static List<String> readableModules(List<String> classpath, List<String> roots) {
        Map<String, IModule> known = new HashMap<>();
        List<Path> images = new ArrayList<>();
        for (String library : classpath) {
            try {
                if (RuntimeImage.isImage(library)) {
                    images.add(RuntimeImage.open(library).getPath("/modules"));
                } else if (library.endsWith(".jar") && Files.isRegularFile(Path.of(library))) {
                    try (JarFile jar = new JarFile(library)) {
                        IModule descriptor = descriptor(jar);
                        if (descriptor != null) known.putIfAbsent(new String(descriptor.name()), descriptor);
                    }
                }
            } catch (IOException | ClassFormatException unreadable) {
                // An unreadable library declares nothing.
            }
        }
        Set<String> readable = new LinkedHashSet<>();
        ArrayDeque<String> pending = new ArrayDeque<>(roots);
        while (!pending.isEmpty()) {
            String name = pending.remove();
            if (!readable.add(name)) continue;
            IModule module = known.get(name);
            for (Path image : images) {
                if (module != null) break;
                Path file = image.resolve(name).resolve("module-info.class");
                try {
                    if (Files.isRegularFile(file)) module = descriptor(Files.readAllBytes(file));
                } catch (IOException | ClassFormatException unreadable) {
                    // Treated like a module without transitive requirements.
                }
            }
            if (module == null || module.requires() == null) continue;
            for (var required : module.requires()) {
                if (required.isTransitive()) pending.add(new String(required.name()));
            }
        }
        return new ArrayList<>(readable);
    }

    private static boolean exports(IModule module, String type, String current) {
        if (module == null || module.exports() == null) return false;
        String name = type.substring(0, Math.max(0, type.lastIndexOf('.'))).replace('.', '/');
        for (var export : module.exports()) {
            if (!new String(export.name()).replace('.', '/').equals(name)) continue;
            if (!export.isQualified()) return true;
            for (char[] target : export.targets()) {
                if (new String(target).equals(current)) return true;
            }
        }
        return false;
    }

    private static IModule descriptor(byte[] bytes) throws ClassFormatException {
        return new ClassFileReader(bytes, "module-info.class".toCharArray()).getModuleDeclaration();
    }

    private static IModule descriptor(JarFile jar) throws IOException, ClassFormatException {
        var entry = jar.getEntry("module-info.class");
        if (entry == null) return null;
        try (var stream = jar.getInputStream(entry)) {
            return descriptor(stream.readAllBytes());
        }
    }

    private static boolean hasClasses(Path directory) throws IOException {
        if (!Files.isDirectory(directory)) return false;
        try (var entries = Files.list(directory)) {
            return entries.anyMatch(entry -> entry.toString().endsWith(".class"));
        }
    }

    private static String jarModule(String library, String path, boolean isPackage) throws IOException, ClassFormatException {
        try (JarFile jar = new JarFile(library)) {
            boolean found = isPackage
                    ? jar.stream().anyMatch(entry -> entry.getName().endsWith(".class") && entry.getName().lastIndexOf('/') == path.length()
                            && entry.getName().startsWith(path))
                    : jar.getEntry(path + ".class") != null;
            if (!found) return null;
            IModule descriptor = descriptor(jar);
            if (descriptor != null) return new String(descriptor.name());
        }
        char[] automatic = AutomaticModuleNaming.determineAutomaticModuleName(library);
        return automatic == null ? null : new String(automatic);
    }
}
