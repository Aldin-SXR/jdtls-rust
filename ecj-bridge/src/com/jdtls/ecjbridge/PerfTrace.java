package com.jdtls.ecjbridge;

import java.io.FileWriter;
import java.io.IOException;
import java.io.Writer;

/**
 * Optional timing trace: {@code JDTLS_PERF_TRACE=<file>} makes the daemon append one
 * line per request (and per {@link #span}) to {@code <file>.bridge}, in microseconds.
 */
final class PerfTrace {
    private static final String PATH = System.getenv("JDTLS_PERF_TRACE");
    static final boolean ENABLED = PATH != null && !PATH.isBlank();
    private static final long START = System.nanoTime();
    private static Writer out;

    private PerfTrace() {}

    static synchronized void line(String text) {
        if (!ENABLED) return;
        try {
            if (out == null) out = new FileWriter(PATH + ".bridge", true);
            out.write(String.format("%10d %s%n", (System.nanoTime() - START) / 1000, text));
            out.flush();
        } catch (IOException ignored) {
            // tracing is best effort
        }
    }

    static void request(BridgeProtocol.Request req, int bytes, long parseNanos, long queueNanos, long runNanos,
            long cpuNanos, long runDelayNanos) {
        String op = req.query != null && req.query.has("op") ? req.query.get("op").getAsString() : "";
        line("request " + req.method + ":" + op + " id=" + req.id + " bytes=" + bytes + " parse=" + parseNanos / 1000
            + " queue=" + queueNanos / 1000 + " run=" + runNanos / 1000 + " cpu=" + cpuNanos / 1000
            + " rq=" + runDelayNanos / 1000 + " done=" + epochMicros());
    }

    /** CPU time of the calling thread: less than a request's run time where the request waited. */
    static long threadCpuNanos() {
        return java.lang.management.ManagementFactory.getThreadMXBean().getCurrentThreadCpuTime();
    }

    /** How long the calling thread has been runnable without a CPU (Linux; 0 elsewhere). */
    static long threadRunDelayNanos() {
        try {
            String stat = java.nio.file.Files.readString(java.nio.file.Path.of("/proc/thread-self/schedstat"));
            return Long.parseLong(stat.trim().split(" ")[1]);
        } catch (IOException | RuntimeException e) {
            return 0;
        }
    }

    /** Microseconds since the Unix epoch, to line events up with the server's trace. */
    static long epochMicros() {
        java.time.Instant now = java.time.Instant.now();
        return now.getEpochSecond() * 1_000_000 + now.getNano() / 1000;
    }

    /** Record how long a named step took since {@code startNanos}. */
    static void span(String name, long startNanos) {
        if (ENABLED) {
            line("  span " + name + " took=" + (System.nanoTime() - startNanos) / 1000 + " thread="
                + Thread.currentThread().threadId());
        }
    }
}
