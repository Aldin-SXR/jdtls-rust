package com.jdtls.ecjbridge;

import java.util.LinkedHashMap;
import java.util.Map;
import java.util.function.Function;

/**
 * Bounded memo of a pure function of a source text. Request source sets are
 * re-delivered whole on every call, so per-file scans (package, top-level
 * types) would otherwise be repeated for every unchanged file after each
 * edit. Entries are least-recently-used and bounded by retained characters.
 */
final class ContentMemo<V> {
    private final long maxCharacters;
    private final Map<String, V> entries = new LinkedHashMap<>(256, 0.75f, true);
    private long retained;

    ContentMemo(long maxCharacters) {
        this.maxCharacters = maxCharacters;
    }

    V get(String text, Function<String, V> compute) {
        synchronized (entries) {
            V cached = entries.get(text);
            if (cached != null) return cached;
        }
        V value = compute.apply(text);
        synchronized (entries) {
            if (entries.put(text, value) == null) retained += text.length();
            var oldest = entries.entrySet().iterator();
            while (retained > maxCharacters && oldest.hasNext()) {
                Map.Entry<String, V> entry = oldest.next();
                if (entry.getKey() == text) break;
                retained -= entry.getKey().length();
                oldest.remove();
            }
        }
        return value;
    }
}
