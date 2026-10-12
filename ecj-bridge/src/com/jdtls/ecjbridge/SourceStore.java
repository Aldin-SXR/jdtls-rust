package com.jdtls.ecjbridge;

import java.io.IOException;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

import com.google.gson.JsonParseException;
import com.google.gson.TypeAdapter;
import com.google.gson.stream.JsonReader;
import com.google.gson.stream.JsonToken;
import com.google.gson.stream.JsonWriter;

/**
 * The source sets of one connection. The client names each set it sends and
 * then refers to it by id, or sends the next set as the files that differ from
 * one this end holds; it also says which sets may be forgotten:
 *
 * <pre>
 * {"$id": 1, "$full": {uri: text, ...}}                       a new set
 * {"$ref": 1}                                                 the same set again
 * {"$id": 2, "$base": 1, "$set": {uri: text}, "$del": [uri]}  a set derived from set 1
 * {... "$drop": [1]}                                           set 1 is no longer referenced
 * {"$reset": true, "$id": 3, "$full": {...}}                  forget every set, then a new one
 * {uri: text, ...}                                            a set sent whole, without an id
 * </pre>
 */
final class SourceStore {
    /** The store of the connection whose requests the current thread reads. */
    static final ThreadLocal<SourceStore> CURRENT = new ThreadLocal<>();

    /** The last classpaths and option maps received, so that equal ones are one instance. */
    private final java.util.ArrayDeque<Object> environments = new java.util.ArrayDeque<>();

    /**
     * {@code value} (a request's classpath or option map), or the equal instance of an
     * earlier request of this connection: the caches keyed by them then compare by
     * identity.
     */
    @SuppressWarnings("unchecked")
    <T> T shared(T value) {
        if (value == null) return null;
        for (Object known : environments) {
            if (known.equals(value) && known.getClass() == value.getClass()) return (T) known;
        }
        environments.addFirst(value);
        if (environments.size() > 16) environments.removeLast();
        return value;
    }

    /** The connection's repeatable requests and the answers made ahead of them (see {@link Ahead}). */
    final Map<String, Ahead.Asked> lastAsked = new java.util.concurrent.ConcurrentHashMap<>();
    final Map<String, Ahead.Answered> answeredAhead = new java.util.concurrent.ConcurrentHashMap<>();

    private final Map<Long, SourceSet> sets = new HashMap<>();
    /** The last set received, to share texts with sets that arrive whole. */
    private SourceSet latest;

    private SourceSet resolve(boolean reset, Long ref, Long id, Long base, Map<String, String> set,
            List<String> removed, Map<String, String> full, List<Long> dropped, Map<String, String> plain) {
        if (reset) sets.clear();
        SourceSet result;
        if (ref != null) {
            result = sets.get(ref);
            if (result == null) throw new JsonParseException("unknown source set " + ref);
        } else if (base != null) {
            SourceSet from = sets.get(base);
            if (from == null) throw new JsonParseException("unknown source set " + base);
            result = from.derive(set == null ? Map.of() : set, removed == null ? List.of() : removed);
        } else {
            result = whole(full != null ? full : plain);
        }
        if (dropped != null) {
            for (Long drop : dropped) sets.remove(drop);
        }
        if (id != null) sets.put(id, result);
        latest = result;
        return result;
    }

    /** A set that arrived whole: the latest set when equal, else a set sharing its unchanged texts. */
    private SourceSet whole(Map<String, String> files) {
        if (latest == null) return SourceSet.of(files);
        if (latest.size() == files.size()) {
            Map<String, String> differing = new HashMap<>();
            boolean sameUris = true;
            for (Map.Entry<String, String> entry : files.entrySet()) {
                if (!latest.containsKey(entry.getKey())) {
                    sameUris = false;
                    break;
                }
                if (!java.util.Objects.equals(latest.get(entry.getKey()), entry.getValue())) {
                    differing.put(entry.getKey(), entry.getValue());
                }
            }
            if (sameUris && differing.size() * 2 <= files.size()) return latest.derive(differing, List.of());
        }
        return SourceSet.of(files);
    }

    /** Reads a request's {@code files} into the connection's source set. */
    static final class Adapter extends TypeAdapter<Map<String, String>> {
        @Override
        public Map<String, String> read(JsonReader in) throws IOException {
            if (in.peek() == JsonToken.NULL) {
                in.nextNull();
                return null;
            }
            Long ref = null, id = null, base = null;
            Map<String, String> set = null, full = null;
            Map<String, String> plain = new HashMap<>();
            List<String> removed = null;
            List<Long> dropped = null;
            boolean encoded = false;
            boolean reset = false;
            in.beginObject();
            while (in.hasNext()) {
                String name = in.nextName();
                switch (name) {
                    case "$reset" -> { reset = in.nextBoolean(); encoded = true; }
                    case "$ref" -> { ref = in.nextLong(); encoded = true; }
                    case "$id" -> { id = in.nextLong(); encoded = true; }
                    case "$base" -> { base = in.nextLong(); encoded = true; }
                    case "$set" -> { set = texts(in); encoded = true; }
                    case "$full" -> { full = texts(in); encoded = true; }
                    case "$del" -> {
                        removed = new ArrayList<>();
                        in.beginArray();
                        while (in.hasNext()) removed.add(in.nextString());
                        in.endArray();
                        encoded = true;
                    }
                    case "$drop" -> {
                        dropped = new ArrayList<>();
                        in.beginArray();
                        while (in.hasNext()) dropped.add(in.nextLong());
                        in.endArray();
                        encoded = true;
                    }
                    default -> plain.put(name, text(in));
                }
            }
            in.endObject();
            SourceStore store = CURRENT.get();
            if (store == null) {
                if (ref != null || base != null) {
                    throw new JsonParseException("source set reference outside a connection");
                }
                return SourceSet.of(full != null ? full : plain);
            }
            if (!encoded) return store.resolve(false, null, null, null, null, null, null, null, plain);
            return store.resolve(reset, ref, id, base, set, removed, full, dropped, plain);
        }

        private static Map<String, String> texts(JsonReader in) throws IOException {
            Map<String, String> texts = new HashMap<>();
            in.beginObject();
            while (in.hasNext()) {
                String uri = in.nextName();
                texts.put(uri, text(in));
            }
            in.endObject();
            return texts;
        }

        private static String text(JsonReader in) throws IOException {
            if (in.peek() == JsonToken.NULL) {
                in.nextNull();
                return null;
            }
            return in.nextString();
        }

        @Override
        public void write(JsonWriter out, Map<String, String> files) throws IOException {
            if (files == null) {
                out.nullValue();
                return;
            }
            out.beginObject();
            for (Map.Entry<String, String> entry : files.entrySet()) {
                out.name(entry.getKey());
                out.value(entry.getValue());
            }
            out.endObject();
        }
    }
}
