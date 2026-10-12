package com.jdtls.ecjbridge;

import java.io.IOException;
import java.net.URI;
import java.nio.file.FileSystem;
import java.nio.file.FileSystems;
import java.nio.file.Path;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;

/** JDK image facts for the library selected by the Rust project model. */
final class RuntimeImage {
    private static final Map<Path, FileSystem> IMAGES = new ConcurrentHashMap<>();

    static boolean isImage(String library) {
        return Path.of(library).getFileName().toString().equals("jrt-fs.jar");
    }

    static FileSystem open(String library) throws IOException {
        Path home = Path.of(library).toAbsolutePath().getParent().getParent().toRealPath();
        FileSystem existing = IMAGES.get(home);
        if (existing != null) return existing;
        synchronized (IMAGES) {
            existing = IMAGES.get(home);
            if (existing == null) {
                existing = FileSystems.newFileSystem(URI.create("jrt:/"), Map.of("java.home", home.toString()));
                IMAGES.put(home, existing);
            }
            return existing;
        }
    }

    /** Raw module-info facts; Rust chooses the project's observable modules. */
    static java.util.List<Map<String, Object>> moduleDescriptors(String library) throws IOException, org.eclipse.jdt.internal.compiler.classfmt.ClassFormatException {
        FileSystem image = open(library);
        java.util.List<Map<String, Object>> out = new java.util.ArrayList<>();
        try (var modules = java.nio.file.Files.list(image.getPath("/modules"))) {
            for (Path module : modules.toList()) {
                try (var stream = java.nio.file.Files.newInputStream(module.resolve("module-info.class"))) {
                    byte[] bytes = stream.readAllBytes();
                    var reader = new org.eclipse.jdt.internal.compiler.classfmt.ClassFileReader(bytes, "module-info.class".toCharArray());
                    var binary = reader.getModuleDeclaration();
                    java.util.List<Map<String, Object>> exports = new java.util.ArrayList<>();
                    for (var export : binary.exports()) {
                        exports.add(Map.of("package", new String(export.name()).replace('/', '.'), "targets",
                                export.targets() == null ? java.util.List.of()
                                    : java.util.Arrays.stream(export.targets()).map(String::new).toList()));
                    }
                    out.add(Map.of("name", new String(binary.name()), "exports", exports,
                            "requires", java.util.Arrays.stream(binary.requires()).map(r -> new String(r.name())).toList(),
                            "jdtHash", binary.hashCode()));
                }
            }
        }
        return out;
    }
}
