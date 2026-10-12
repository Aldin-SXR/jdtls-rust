package com.jdtls.ecjbridge;

import java.util.AbstractMap;
import java.util.Collection;
import java.util.Collections;
import java.util.HashMap;
import java.util.HashSet;
import java.util.IdentityHashMap;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicLong;
import java.util.function.BiConsumer;
import java.util.function.Supplier;

/**
 * The sources of a request (uri → text): immutable, and the same instance for
 * every request of a connection while the sources are unchanged.
 *
 * <p>Requests used to carry every source text, so each one arrived as a fresh
 * map of fresh strings: caches had to hash and compare all of them to find out
 * that nothing had changed. A source set keeps its identity and its texts
 * across requests (see {@link SourceStore}), caches its hash, knows how it
 * differs from the revisions it was derived from ({@link #difference}), and
 * carries facts computed from it:
 * <ul>
 * <li>{@link #uriFact}: of its uris, shared by the revisions with the same uris;
 * <li>{@link #shape}: of where its types are, shared by the revisions that declare
 * the same packages and top-level types in the same files.
 * </ul>
 */
final class SourceSet extends AbstractMap<String, String> {
    private static final AtomicLong REVISIONS = new AtomicLong();

    /**
     * Where the types of a source set are: revisions whose files have the same uris,
     * packages and top-level type names share one shape. A type name then leads to
     * the same file in all of them, so the name indexes built for one revision serve
     * the others, and what a compiler resolved under one revision can be kept for
     * another after checking the files it read (see {@link ResolvedUnits}).
     *
     * <p>Compiler DOMs reached through a shape are shared by its revisions: they
     * are only used while holding the shape's monitor (JDT binds lazily).
     */
    static final class Shape {
        private final ConcurrentHashMap<Object, Object> facts = new ConcurrentHashMap<>();

        @SuppressWarnings("unchecked")
        <T> T fact(Object key, Supplier<T> compute) {
            Object value = facts.get(key);
            if (value == null) {
                Object computed = compute.get();
                if (computed == null) return null;
                value = facts.putIfAbsent(key, computed);
                if (value == null) value = computed;
            }
            return (T) value;
        }

        /** The value last {@linkplain #put stored} under {@code key}, or null. */
        @SuppressWarnings("unchecked")
        <T> T get(Object key) {
            return (T) facts.get(key);
        }

        void put(Object key, Object value) {
            facts.put(key, value);
        }
    }

    /**
     * How a revision was derived, without its texts or facts: kept for a bounded
     * number of generations so that two revisions can be compared long after the
     * revisions between them were dropped.
     */
    private static final class Lineage {
        static final int MAX_DEPTH = 256;
        final Lineage parent;
        /** Uris whose text differs from the parent's (the uris themselves are the same). */
        final Set<String> changed;
        final int depth;

        Lineage(Lineage parent, Set<String> changed) {
            boolean linked = parent != null && parent.depth < MAX_DEPTH;
            this.parent = linked ? parent : null;
            this.changed = changed;
            this.depth = linked ? parent.depth + 1 : 0;
        }
    }

    private final Map<String, String> map;
    /** Process-wide identity of this revision. */
    final long revision = REVISIONS.incrementAndGet();
    private final int hash;
    private final long characters;
    private final Lineage lineage;
    private final Shape shape;
    private final ConcurrentHashMap<Object, Object> uriFacts;

    private SourceSet(Map<String, String> map, int hash, long characters, Lineage lineage, Shape shape,
            ConcurrentHashMap<Object, Object> uriFacts) {
        this.map = Collections.unmodifiableMap(map);
        this.hash = hash;
        this.characters = characters;
        this.lineage = lineage;
        this.shape = shape;
        this.uriFacts = uriFacts;
    }

    /** {@code files} as a source set (itself when it already is one). */
    static SourceSet of(Map<String, String> files) {
        if (files instanceof SourceSet set) return set;
        Map<String, String> copy = new HashMap<>(files == null ? Map.of() : files);
        int hash = 0;
        long characters = 0;
        for (Map.Entry<String, String> entry : copy.entrySet()) {
            hash += entryHash(entry.getKey(), entry.getValue());
            if (entry.getValue() != null) characters += entry.getValue().length();
        }
        return new SourceSet(copy, hash, characters, new Lineage(null, Set.of()), new Shape(), new ConcurrentHashMap<>());
    }

    /** This set with the texts of {@code set} replaced or added and the uris of {@code removed} dropped. */
    SourceSet derive(Map<String, String> set, Collection<String> removed) {
        Map<String, String> copy = new HashMap<>(map);
        int hash = this.hash;
        long characters = this.characters;
        Set<String> changed = new HashSet<>();
        boolean sameUris = true;
        boolean sameShape = true;
        for (Map.Entry<String, String> entry : set.entrySet()) {
            String uri = entry.getKey();
            String text = entry.getValue();
            boolean had = copy.containsKey(uri);
            String previous = copy.put(uri, text);
            if (had) {
                if (java.util.Objects.equals(previous, text)) {
                    // Keep the instance other revisions share.
                    copy.put(uri, previous);
                    continue;
                }
                hash -= entryHash(uri, previous);
                if (previous != null) characters -= previous.length();
                sameShape = sameShape && sameDeclarations(uri, previous, text);
            } else {
                sameUris = false;
            }
            hash += entryHash(uri, text);
            if (text != null) characters += text.length();
            changed.add(uri);
        }
        for (String uri : removed) {
            if (!copy.containsKey(uri)) continue;
            String previous = copy.remove(uri);
            hash -= entryHash(uri, previous);
            if (previous != null) characters -= previous.length();
            changed.add(uri);
            sameUris = false;
        }
        if (changed.isEmpty()) return this;
        if (!sameUris) {
            return new SourceSet(copy, hash, characters, new Lineage(null, Set.of()), new Shape(), new ConcurrentHashMap<>());
        }
        return new SourceSet(copy, hash, characters, new Lineage(lineage, Collections.unmodifiableSet(changed)),
                sameShape ? shape : new Shape(), uriFacts);
    }

    /** Whether both texts of {@code uri} declare the same package and top-level types. */
    private static boolean sameDeclarations(String uri, String before, String after) {
        if (before == null || after == null || !uri.endsWith(".java")) return false;
        return InMemorySourceClasspath.packageOf(before).equals(InMemorySourceClasspath.packageOf(after))
                && InMemorySourceClasspath.topLevelTypes(before).equals(InMemorySourceClasspath.topLevelTypes(after))
                && SourceIndexNameEnvironment.packageOf(before).equals(SourceIndexNameEnvironment.packageOf(after))
                && SourceIndexNameEnvironment.topTypes(before).equals(SourceIndexNameEnvironment.topTypes(after));
    }

    private static int entryHash(String uri, String text) {
        return uri.hashCode() ^ (text == null ? 0 : text.hashCode());
    }

    /** Total length of the texts. */
    long characters() {
        return characters;
    }

    /** Where the types of this revision are (see {@link Shape}). */
    Shape shape() {
        return shape;
    }

    /**
     * The uris whose text may differ between this revision and {@code other} (a
     * superset), when both descend from one revision through revisions with the same
     * uris; null when that is not known (callers then treat every file as changed).
     */
    Set<String> difference(SourceSet other) {
        if (other == this) return Set.of();
        if (other == null || other.uriFacts != uriFacts) return null;
        // Nearly always one is an edit or a few after the other: the edits between them.
        Set<String> between = new HashSet<>();
        for (Lineage node = lineage; node != null; node = node.parent) {
            if (node == other.lineage) return between;
            between.addAll(node.changed);
        }
        between.clear();
        for (Lineage node = other.lineage; node != null; node = node.parent) {
            if (node == lineage) return between;
            between.addAll(node.changed);
        }
        Map<Lineage, Set<String>> mine = new IdentityHashMap<>();
        Set<String> accumulated = new HashSet<>();
        for (Lineage node = lineage; node != null; node = node.parent) {
            mine.put(node, new HashSet<>(accumulated));
            accumulated.addAll(node.changed);
        }
        Set<String> theirs = new HashSet<>();
        for (Lineage node = other.lineage; node != null; node = node.parent) {
            Set<String> sinceCommon = mine.get(node);
            if (sinceCommon != null) {
                theirs.addAll(sinceCommon);
                return theirs;
            }
            theirs.addAll(node.changed);
        }
        return null;
    }

    /**
     * A fact that depends only on the uris of this set, shared with the other
     * revisions of the same uris.
     */
    @SuppressWarnings("unchecked")
    <T> T uriFact(Object key, Supplier<T> compute) {
        Object value = uriFacts.get(key);
        if (value == null) {
            Object computed = compute.get();
            if (computed == null) return null;
            value = uriFacts.putIfAbsent(key, computed);
            if (value == null) value = computed;
        }
        return (T) value;
    }

    @Override
    public String get(Object key) {
        return map.get(key);
    }

    @Override
    public boolean containsKey(Object key) {
        return map.containsKey(key);
    }

    @Override
    public int size() {
        return map.size();
    }

    @Override
    public boolean isEmpty() {
        return map.isEmpty();
    }

    @Override
    public Set<String> keySet() {
        return map.keySet();
    }

    @Override
    public Collection<String> values() {
        return map.values();
    }

    @Override
    public Set<Map.Entry<String, String>> entrySet() {
        return map.entrySet();
    }

    @Override
    public void forEach(BiConsumer<? super String, ? super String> action) {
        map.forEach(action);
    }

    @Override
    public int hashCode() {
        return hash;
    }

    @Override
    public boolean equals(Object other) {
        if (other == this) return true;
        if (other instanceof SourceSet set && (set.hash != hash || set.map.size() != map.size())) return false;
        return map.equals(other instanceof SourceSet set ? set.map : other);
    }
}
