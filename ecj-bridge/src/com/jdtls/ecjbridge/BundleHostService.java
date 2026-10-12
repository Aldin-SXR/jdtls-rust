package com.jdtls.ecjbridge;

import java.io.*;
import java.net.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;
import java.util.jar.*;
import com.google.gson.*;

/** Native OSGi runtime and opaque Java extension execution; Rust owns loading policy. */
final class BundleHostService {
    private static final String[] BUNDLES = {
        "org.eclipse.osgi-3.24.200.jar",
        "org.apache.felix.scr-2.2.14.jar",
        "org.eclipse.core.contenttype-3.9.800.jar",
        "org.eclipse.core.jobs-3.15.800.jar",
        "org.eclipse.core.runtime-3.34.200.jar",
        "org.eclipse.equinox.app-1.7.600.jar",
        "org.eclipse.equinox.common-3.20.300.jar",
        "org.eclipse.equinox.preferences-3.12.100.jar",
        "org.eclipse.equinox.registry-3.12.600.jar",
        "org.osgi.service.component-1.5.1.jar",
        "org.osgi.service.event-1.4.1.jar",
        "org.osgi.service.prefs-1.1.2.jar",
        "org.osgi.util.function-1.2.0.jar",
        "org.osgi.util.promise-1.3.0.jar"
    };

    static void run() throws Exception {
        PrintStream wire = System.out;
        // Activators and extension implementations can print; keep protocol output separate.
        System.setOut(System.err);
        Path directory = Files.createTempDirectory("jdtls-bundle-host-");
        ClassLoader previous = Thread.currentThread().getContextClassLoader();
        try {
            Path plugins = Files.createDirectory(directory.resolve("plugins"));
            for (String bundle : BUNDLES) {
                try (InputStream input = BundleHostService.class.getResourceAsStream("/bundle-host/" + bundle)) {
                    if (input == null) throw new IOException("Missing native bundle " + bundle);
                    Files.copy(input, plugins.resolve(bundle));
                }
            }
            Path api = writeApiBundle(directory.resolve("core-api.jar"));
            URL framework = plugins.resolve(BUNDLES[0]).toUri().toURL();
            URL implementation = BundleHostService.class.getProtectionDomain().getCodeSource().getLocation();
            try (URLClassLoader loader = new URLClassLoader(new URL[] {framework, implementation}, ClassLoader.getPlatformClassLoader())) {
                Thread.currentThread().setContextClassLoader(loader);
                Class<?> type = loader.loadClass("com.jdtls.ecjbridge.BundleRealm");
                Object realm = type.getConstructor(String.class, String.class, String.class)
                    .newInstance(plugins.toString(), directory.resolve("storage").toString(), api.toString());
                var requestMethod = type.getMethod("request", String.class, Map.class);
                Gson gson = new GsonBuilder().serializeNulls().create();
                try (BufferedReader input = new BufferedReader(new InputStreamReader(System.in, StandardCharsets.UTF_8))) {
                    for (String line; (line = input.readLine()) != null;) {
                        try {
                            Map<?, ?> request = gson.fromJson(line, Map.class);
                            if ("shutdown".equals(request.get("op"))) break;
                            Object result = requestMethod.invoke(realm, request.get("op"), request);
                            wire.println(gson.toJson(Map.of("result", result == null ? JsonNull.INSTANCE : result)));
                        } catch (Exception exception) {
                            Throwable cause = exception;
                            while (cause.getCause() != null) cause = cause.getCause();
                            wire.println(gson.toJson(Map.of("error", cause.toString())));
                        }
                        wire.flush();
                    }
                } finally {
                    type.getMethod("close").invoke(realm);
                }
            }
        } finally {
            Thread.currentThread().setContextClassLoader(previous);
            try (var paths = Files.walk(directory)) {
                for (Path path : paths.sorted(Comparator.reverseOrder()).toList()) Files.deleteIfExists(path);
            }
        }
    }

    private static Path writeApiBundle(Path path) throws IOException {
        Manifest manifest = new Manifest();
        Attributes attributes = manifest.getMainAttributes();
        attributes.putValue("Manifest-Version", "1.0");
        attributes.putValue("Bundle-ManifestVersion", "2");
        attributes.putValue("Bundle-SymbolicName", "org.eclipse.jdt.ls.core;singleton:=true");
        attributes.putValue("Bundle-Version", "1.58.0");
        attributes.putValue("Bundle-Name", "Rust language server Java extension API");
        attributes.putValue("Require-Bundle", "org.eclipse.core.runtime");
        attributes.putValue("Export-Package", "org.eclipse.jdt.ls.core.internal;version=\"1.58.0\"");
        try (JarOutputStream output = new JarOutputStream(Files.newOutputStream(path), manifest)) {
            String name = "org/eclipse/jdt/ls/core/internal/IDelegateCommandHandler.class";
            output.putNextEntry(new JarEntry(name));
            try (InputStream input = BundleHostService.class.getResourceAsStream("/" + name)) {
                if (input == null) throw new IOException("Missing Java extension API");
                input.transferTo(output);
            }
            output.closeEntry();
            output.putNextEntry(new JarEntry("plugin.xml"));
            output.write(("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"
                + "<plugin><extension-point id=\"delegateCommandHandler\" name=\"Delegate command handler\"/></plugin>")
                .getBytes(StandardCharsets.UTF_8));
            output.closeEntry();
        }
        return path;
    }
}
