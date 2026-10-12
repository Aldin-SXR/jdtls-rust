package com.jdtls.ecjbridge;

import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.attribute.BasicFileAttributes;
import java.nio.file.attribute.FileTime;
import java.util.Collections;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.function.Supplier;

/** Bounded reuse of native compiler facts, never of language-server results. */
final class CompilerSnapshotCache<T> {
    private static final int MAX_ENTRIES = 4;
    private static final long MAX_SOURCE_CHARACTERS = 4 * 1024 * 1024;

    record FileStamp(long size, FileTime modified, Object identity) {}
    record Key(Map<String, String> sources, List<String> classpath,
            Map<String, String> options, Map<Path, FileStamp> dependencies,
            List<String> bindingKeys, Map<String, String> attachments) {}

    static final class Entry<T> {
        final Key key;
        final long characters;
        /** The states of the classpath entries alone (the key's also cover attachments). */
        private final Map<Path, FileStamp> libraries;
        T value;

        Entry(Key key, long characters, Map<Path, FileStamp> libraries) {
            this.key = key;
            this.characters = characters;
            this.libraries = libraries;
        }

        // Callers synchronize on the entry's lock for the whole use of a compiler
        // snapshot: JDT lazily resolves bindings even during read operations.
        T get(Supplier<T> parse) {
            if (value == null) value = parse.get();
            return value;
        }

        /**
         * The monitor guarding the snapshot's compiler DOMs. Snapshots of a source
         * set's revisions may share the DOMs of unchanged files (see
         * {@link SourceSet.Shape}), so they share the shape's monitor.
         */
        Object lock() {
            return key.sources() instanceof SourceSet set ? set.shape() : this;
        }

        /**
         * What the resolution of a source unit depends on besides the sources: the
         * classpath, the compiler options and the states of the libraries. Entries of
         * different caches and revisions with the same environment resolve a unit
         * identically (see {@link ResolvedUnits}).
         */
        Object environment() {
            return new Key(Map.of(), key.classpath(), key.options(), libraries, List.of(), Map.of());
        }
    }

    private final Map<Key, Entry<T>> entries = new LinkedHashMap<>(8, 0.75f, true);
    private long retainedCharacters;

    Entry<T> entry(Map<String, String> sources, List<String> classpath,
            Map<String, String> options, List<String> bindingKeys) {
        return entry(sources, classpath, options, bindingKeys, Map.of());
    }

    Entry<T> entry(Map<String, String> sources, List<String> classpath,
            Map<String, String> options, List<String> bindingKeys, Map<String, String> attachments) {
        long characters = sources instanceof SourceSet set ? set.characters()
                : sources.values().stream().filter(java.util.Objects::nonNull).mapToLong(String::length).sum();
        if (characters > MAX_SOURCE_CHARACTERS) return null;
        Map<Path, FileStamp> dependencies = new HashMap<>();
        Map<Path, FileStamp> libraries;
        try {
            for (String library : classpath) {
                Path path = Path.of(library).toAbsolutePath().normalize();
                stamp(dependencies, path);
                if (RuntimeImage.isImage(library)) {
                    stamp(dependencies, path.getParent().resolve("modules"));
                }
            }
            if (!"true".equals(options.get("jdtls.bridge.explicitRuntime"))) {
                stamp(dependencies, Path.of(System.getProperty("java.home"), "lib", "modules"));
            }
            libraries = Map.copyOf(dependencies);
            for (String attachment : attachments.values()) {
                stamp(dependencies, Path.of(attachment).toAbsolutePath().normalize());
            }
        } catch (IOException | RuntimeException e) {
            // An unreadable or concurrently changing dependency is not a
            // trustworthy snapshot. Resolve it using the ordinary fresh path.
            return null;
        }
        // A source set is immutable and keeps its hash; other maps are copied.
        Key key = new Key(sources instanceof SourceSet ? sources : Collections.unmodifiableMap(new HashMap<>(sources)),
                List.copyOf(classpath), Map.copyOf(options), Map.copyOf(dependencies), List.copyOf(bindingKeys), Map.copyOf(attachments));
        synchronized (entries) {
            Entry<T> entry = entries.get(key);
            if (entry != null) return entry;
            // Retain one revision for a source set, rather than several old
            // ASTs while the user types. Other projects remain independent.
            var iterator = entries.values().iterator();
            while (iterator.hasNext()) {
                Entry<T> previous = iterator.next();
                if (previous.key.classpath().equals(key.classpath())
                        && sameFiles(previous.key.sources(), key.sources())) {
                    retainedCharacters -= previous.characters;
                    iterator.remove();
                }
            }
            entry = new Entry<>(key, characters, libraries);
            entries.put(key, entry);
            retainedCharacters += characters;
            while (entries.size() > MAX_ENTRIES || retainedCharacters > MAX_SOURCE_CHARACTERS) {
                var oldest = entries.values().iterator();
                retainedCharacters -= oldest.next().characters;
                oldest.remove();
            }
            return entry;
        }
    }

    /** Whether two source sets hold the same files: revisions of one shape do without comparing. */
    private static boolean sameFiles(Map<String, String> first, Map<String, String> second) {
        if (first instanceof SourceSet one && second instanceof SourceSet other && one.shape() == other.shape()) {
            return true;
        }
        return first.keySet().equals(second.keySet());
    }

    /**
     * The {@linkplain Entry#environment environment} of a classpath and option map
     * without a cache entry; null when a library cannot be read reliably.
     */
    static Object environment(List<String> classpath, Map<String, String> options) {
        Map<Path, FileStamp> libraries = new HashMap<>();
        try {
            for (String library : classpath) {
                Path path = Path.of(library).toAbsolutePath().normalize();
                stamp(libraries, path);
                if (RuntimeImage.isImage(library)) {
                    stamp(libraries, path.getParent().resolve("modules"));
                }
            }
            if (!"true".equals(options.get("jdtls.bridge.explicitRuntime"))) {
                stamp(libraries, Path.of(System.getProperty("java.home"), "lib", "modules"));
            }
        } catch (IOException | RuntimeException e) {
            return null;
        }
        return new Key(Map.of(), List.copyOf(classpath), Map.copyOf(options), Map.copyOf(libraries), List.of(), Map.of());
    }

    private static void stamp(Map<Path, FileStamp> stamps, Path path) throws IOException {
        if (!Files.exists(path)) {
            stamps.put(path, new FileStamp(-1, FileTime.fromMillis(0), null));
            return;
        }
        BasicFileAttributes attributes = Files.readAttributes(path, BasicFileAttributes.class);
        stamps.put(path, new FileStamp(attributes.size(), attributes.lastModifiedTime(), attributes.fileKey()));
        if (attributes.isDirectory()) {
            // A class can be replaced inside an existing package directory
            // without touching its parents. Root mtime alone is insufficient.
            try (var children = Files.walk(path, java.nio.file.FileVisitOption.FOLLOW_LINKS)) {
                for (Path child : children.filter(Files::isRegularFile).toList()) {
                    String name = child.getFileName().toString();
                    if (name.endsWith(".class") || name.endsWith(".jar") || name.endsWith(".zip") || name.endsWith(".java")) {
                        BasicFileAttributes childAttributes = Files.readAttributes(child, BasicFileAttributes.class);
                        stamps.put(child, new FileStamp(childAttributes.size(),
                                childAttributes.lastModifiedTime(), childAttributes.fileKey()));
                    }
                }
            }
        }
    }
}
