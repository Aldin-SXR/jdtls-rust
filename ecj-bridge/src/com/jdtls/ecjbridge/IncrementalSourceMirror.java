package com.jdtls.ecjbridge;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Collection;
import java.util.Comparator;
import java.util.HashMap;
import java.util.Iterator;
import java.util.List;
import java.util.Map;
import java.util.stream.Stream;

/**
 * On-disk copy of in-memory sources for ASTParser's file-based batch API.
 *
 * A request used to write every source into a fresh temporary directory and
 * delete the directory afterwards, which made each parse pay for the whole
 * project's file churn even when one buffer had changed. A mirror is reused
 * between requests and a file is only rewritten when its text differs, so the
 * cost follows the edit, not the project size. A mirror is exclusive to one
 * request at a time; concurrent requests (other projects) take other mirrors.
 */
final class IncrementalSourceMirror implements AutoCloseable {
    private static final int MAX_IDLE = 4;
    private static final List<IncrementalSourceMirror> IDLE = new ArrayList<>();

    private static final class Slot {
        final int number;
        String relativePath;
        String content;

        Slot(int number) {
            this.number = number;
        }
    }

    private final Path root;
    private final Map<String, Slot> slots = new HashMap<>();
    private int nextSlot;
    private boolean released;

    private IncrementalSourceMirror() throws IOException {
        root = Files.createTempDirectory("jdtls-mirror");
    }

    /** Take the idle mirror that already holds most of {@code keys}, or a new one. */
    static IncrementalSourceMirror acquire(Collection<String> keys) throws IOException {
        IncrementalSourceMirror best = null;
        synchronized (IDLE) {
            int bestOverlap = -1;
            for (IncrementalSourceMirror candidate : IDLE) {
                int overlap = 0;
                for (String key : keys) {
                    if (candidate.slots.containsKey(key)) overlap++;
                }
                if (overlap > bestOverlap) {
                    best = candidate;
                    bestOverlap = overlap;
                }
            }
            if (best != null) IDLE.remove(best);
        }
        if (best == null) best = new IncrementalSourceMirror();
        best.released = false;
        return best;
    }

    /** The mirror's stable number for {@code key}; part of its relative path. */
    int slot(String key) {
        return slots.computeIfAbsent(key, k -> new Slot(nextSlot++)).number;
    }

    /**
     * Make {@code relativePath} under the mirror hold {@code content} and
     * return its absolute path. Unchanged files are not touched.
     */
    Path write(String key, String relativePath, String content) throws IOException {
        Slot slot = slots.computeIfAbsent(key, k -> new Slot(nextSlot++));
        Path path = root.resolve(relativePath);
        if (relativePath.equals(slot.relativePath) && content.equals(slot.content)) {
            return path;
        }
        if (slot.relativePath != null && !relativePath.equals(slot.relativePath)) {
            Files.deleteIfExists(root.resolve(slot.relativePath));
        }
        // A failed write leaves the file in an unknown state: forget its text.
        slot.content = null;
        slot.relativePath = relativePath;
        Files.createDirectories(path.getParent());
        Files.writeString(path, content, StandardCharsets.UTF_8);
        slot.content = content;
        return path;
    }

    /** Drop files of keys the current request no longer has. */
    void retain(Collection<String> keys) {
        java.util.Set<String> wanted = keys instanceof java.util.Set<String> set ? set : new java.util.HashSet<>(keys);
        Iterator<Map.Entry<String, Slot>> it = slots.entrySet().iterator();
        while (it.hasNext()) {
            Map.Entry<String, Slot> entry = it.next();
            if (wanted.contains(entry.getKey())) continue;
            it.remove();
            if (entry.getValue().relativePath != null) {
                try {
                    Files.deleteIfExists(root.resolve(entry.getValue().relativePath));
                } catch (IOException ignored) {
                    // a stale file is harmless: nothing is handed to the parser for it
                }
            }
        }
    }

    /** Return the mirror for reuse; excess or unusable mirrors are deleted. */
    @Override
    public void close() {
        if (released) return;
        released = true;
        synchronized (IDLE) {
            if (IDLE.size() < MAX_IDLE) {
                IDLE.add(this);
                return;
            }
        }
        delete();
    }

    private void delete() {
        try (Stream<Path> walk = Files.walk(root)) {
            walk.sorted(Comparator.reverseOrder()).forEach(p -> {
                try {
                    Files.deleteIfExists(p);
                } catch (IOException ignored) {
                    // best effort
                }
            });
        } catch (IOException ignored) {
            // best effort
        }
    }

    static {
        Runtime.getRuntime().addShutdownHook(new Thread(() -> {
            synchronized (IDLE) {
                for (IncrementalSourceMirror mirror : IDLE) mirror.delete();
                IDLE.clear();
            }
        }, "jdtls-mirror-cleanup"));
    }
}
