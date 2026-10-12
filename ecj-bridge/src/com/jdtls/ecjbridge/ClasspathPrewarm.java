package com.jdtls.ecjbridge;

import java.util.List;

/**
 * Lists the types of a classpath the first time a request names it, on a
 * background thread. Code assist searches type names in every library and in
 * the JDK image; listing the image takes longer than a whole completion, and
 * the first completion used to wait for it. A workspace compiles its sources
 * before anything is completed, so the listing is ready by then.
 */
final class ClasspathPrewarm {
    private record Key(List<String> classpath, boolean legacy, boolean runningVm) {}

    private static final boolean DISABLED = System.getenv("JDTLS_BRIDGE_NO_WARMUP") != null
            || Runtime.getRuntime().availableProcessors() < 4;
    private static final java.util.Set<Key> SEEN = java.util.concurrent.ConcurrentHashMap.newKeySet();
    private static volatile Key last;

    private ClasspathPrewarm() {}

    /** The classpath, compliance and options of a workspace request. */
    record Environment(List<String> classpath, String sourceLevel, java.util.Map<String, String> options) {}

    private static final java.util.concurrent.CompletableFuture<Environment> FIRST = new java.util.concurrent.CompletableFuture<>();

    /** The environment of the first request that named a classpath, waiting up to {@code millis} for one; else null. */
    static Environment first(long millis) {
        try {
            return FIRST.get(millis, java.util.concurrent.TimeUnit.MILLISECONDS);
        } catch (InterruptedException | java.util.concurrent.ExecutionException | java.util.concurrent.TimeoutException e) {
            return null;
        }
    }

    /** Called for every request, after its options were made current. */
    static void seen(BridgeProtocol.Request request) {
        if (DISABLED || request.classpath == null || request.files == null || request.id < 0) return;
        if (!FIRST.isDone()) {
            FIRST.complete(new Environment(List.copyOf(request.classpath), request.sourceLevel,
                    request.options == null ? null : java.util.Map.copyOf(request.options)));
        }
        Key key = new Key(request.classpath, BridgeOptions.version(request.sourceLevel).startsWith("1."),
                BridgeOptions.includeRunningVM());
        if (key.equals(last)) return;
        last = key;
        Key kept = new Key(List.copyOf(key.classpath()), key.legacy(), key.runningVm());
        if (!SEEN.add(kept)) return;
        Thread thread = new Thread(() -> {
            try {
                for (String entry : kept.classpath()) {
                    if (RuntimeImage.isImage(entry)) {
                        TypeIndex.jrt(entry, kept.legacy());
                    } else {
                        TypeIndex.root(entry);
                    }
                }
                if (kept.runningVm()) TypeIndex.jrt(kept.legacy());
            } catch (RuntimeException | LinkageError ignored) {
                // best effort: the first search lists what is missing
            }
        }, "ecj-classpath-index");
        thread.setDaemon(true);
        thread.start();
    }
}
