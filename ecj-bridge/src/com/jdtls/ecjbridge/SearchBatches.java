package com.jdtls.ecjbridge;

import java.util.ArrayDeque;
import java.util.Iterator;
import java.util.List;
import java.util.Map;
import java.util.NoSuchElementException;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.Future;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import java.util.function.Supplier;

/**
 * Runs the independent batches of a library search a few at a time and hands
 * their results over in order. A search of the JDK for a common type resolves
 * thousands of its sources, a few hundred per compiler: one batch after the
 * other on one thread, that is most of a minute.
 */
final class SearchBatches {
    /** {@code JDTLS_BRIDGE_SEARCH_THREADS}: batches resolved at once (1: one after the other, on the caller's thread). */
    private static final int THREADS = threads();
    /** What a resolved batch may keep alive until its matches are reported: several hundred DOMs and a compiler. */
    private static final long BATCH_BYTES = 384L << 20;

    private static final ThreadPoolExecutor POOL = new ThreadPoolExecutor(THREADS, THREADS, 30, TimeUnit.SECONDS,
            new LinkedBlockingQueue<>(), runnable -> {
                Thread thread = new Thread(runnable, "ecj-search");
                thread.setDaemon(true);
                return thread;
            });

    static {
        POOL.allowCoreThreadTimeOut(true);
    }

    private SearchBatches() {}

    private static int threads() {
        String configured = System.getenv("JDTLS_BRIDGE_SEARCH_THREADS");
        if (configured != null) {
            try {
                return Math.max(1, Integer.parseInt(configured.trim()));
            } catch (NumberFormatException e) {
                // the default
            }
        }
        // The compiler's own threads (JIT, GC) run next to these while a search
        // warms up: more than a few batches at once slow each other down on a
        // machine whose cores share their power budget.
        return Math.max(1, Math.min(4, Runtime.getRuntime().availableProcessors() / 8));
    }

    /** How many batches may be resolved or waiting at once in the memory that is free now. */
    private static int window() {
        Runtime runtime = Runtime.getRuntime();
        long available = runtime.maxMemory() - (runtime.totalMemory() - runtime.freeMemory());
        return (int) Math.max(1, Math.min(THREADS, available / BATCH_BYTES));
    }

    /**
     * The results of {@code batches}, in their order. With one batch, or no room
     * for more than one at a time, each is computed when it is asked for, on the
     * caller's thread; otherwise up to a window of them is computed ahead on other
     * threads, with the caller's request options. A batch that fails there fails
     * when its result is asked for.
     */
    static <T> Iterable<T> inOrder(List<Supplier<T>> batches) {
        return inOrder(batches, POOL, batches.size() < 2 ? 1 : window());
    }

    /** Threads for tasks that decompile one class each: they hold little memory, so only the processors limit them. */
    private static final int SMALL_THREADS = Math.max(THREADS, Math.min(4, Runtime.getRuntime().availableProcessors() - 1));

    private static final ThreadPoolExecutor SMALL_POOL = new ThreadPoolExecutor(SMALL_THREADS, SMALL_THREADS, 30,
            TimeUnit.SECONDS, new LinkedBlockingQueue<>(), runnable -> {
                Thread thread = new Thread(runnable, "ecj-decompile");
                thread.setDaemon(true);
                return thread;
            });

    static {
        SMALL_POOL.allowCoreThreadTimeOut(true);
    }

    /** {@link #inOrder} for tasks of one class each. */
    static <T> Iterable<T> smallInOrder(List<Supplier<T>> tasks) {
        return inOrder(tasks, SMALL_POOL, tasks.size() < 2 || SMALL_THREADS < 2 ? 1 : SMALL_THREADS * 4);
    }

    private static <T> Iterable<T> inOrder(List<Supplier<T>> batches, ThreadPoolExecutor pool, int window) {
        if (window < 2) {
            return () -> new Iterator<>() {
                private int next;

                @Override
                public boolean hasNext() {
                    return next < batches.size();
                }

                @Override
                public T next() {
                    if (!hasNext()) throw new NoSuchElementException();
                    return batches.get(next++).get();
                }
            };
        }
        Map<String, String> requestOptions = BridgeOptions.current();
        return () -> new Iterator<>() {
            private final ArrayDeque<Future<T>> ahead = new ArrayDeque<>();
            private int submitted;
            private int taken;

            private void fill() {
                while (submitted < batches.size() && ahead.size() < window) {
                    Supplier<T> batch = batches.get(submitted++);
                    ahead.add(pool.submit(() -> {
                        Map<String, String> previous = BridgeOptions.current();
                        BridgeOptions.setCurrent(requestOptions);
                        long started = System.nanoTime();
                        try {
                            return batch.get();
                        } finally {
                            if (PerfTrace.ENABLED && pool == POOL) {
                                PerfTrace.line("  search batch took=" + (System.nanoTime() - started) / 1000);
                            }
                            BridgeOptions.setCurrent(previous);
                        }
                    }));
                }
            }

            @Override
            public boolean hasNext() {
                return taken < batches.size();
            }

            @Override
            public T next() {
                if (!hasNext()) throw new NoSuchElementException();
                fill();
                Future<T> head = ahead.remove();
                taken++;
                try {
                    T result = head.get();
                    fill();
                    return result;
                } catch (ExecutionException e) {
                    cancel();
                    if (e.getCause() instanceof RuntimeException failure) throw failure;
                    if (e.getCause() instanceof Error failure) throw failure;
                    throw new IllegalStateException(e.getCause());
                } catch (InterruptedException e) {
                    cancel();
                    Thread.currentThread().interrupt();
                    throw new IllegalStateException(e);
                }
            }

            private void cancel() {
                for (Future<T> pending : ahead) pending.cancel(true);
                ahead.clear();
                submitted = batches.size();
                taken = batches.size();
            }
        };
    }
}
