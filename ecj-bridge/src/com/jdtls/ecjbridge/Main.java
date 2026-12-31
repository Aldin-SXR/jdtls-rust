package com.jdtls.ecjbridge;

import com.google.gson.Gson;
import com.google.gson.GsonBuilder;

import java.io.*;
import java.util.*;
import java.util.logging.*;

import com.jdtls.ecjbridge.BridgeProtocol.*;

/**
 * Entry point for the ecj-bridge process.
 */
public class Main {

    static final Logger LOG = Logger.getLogger(Main.class.getName());
    private static final Gson GSON = new GsonBuilder().serializeNulls()
            .registerTypeAdapterFactory(new com.google.gson.TypeAdapterFactory() {
                @Override
                @SuppressWarnings("unchecked")
                public <T> com.google.gson.TypeAdapter<T> create(Gson gson, com.google.gson.reflect.TypeToken<T> type) {
                    return type.getRawType() == SemanticAstService.BindingOut.class
                            ? (com.google.gson.TypeAdapter<T>) new SemanticAstService.BindingWriter(gson) : null;
                }
            })
            .create();

    /**
     * Bounded thread pool for CPU-heavy analysis work (compile, complete, navigate, …).
     * Caps concurrent ECJ work at N_CORES regardless of how many clients are connected,
     * preventing GC collapse under burst load (e.g. 40 students all typing at once).
     */
    private static final java.util.concurrent.ExecutorService ANALYSIS_POOL =
        java.util.concurrent.Executors.newFixedThreadPool(
            Runtime.getRuntime().availableProcessors(),
            r -> { Thread t = new Thread(r, "ecj-analysis"); t.setDaemon(true); return t; });

    /**
     * Shared service singletons — all methods are stateless (all per-request state lives
     * in local variables / InMemoryNameEnvironment), so sharing across threads is safe.
     */
    private static final CompilationService COMPILER = new CompilationService();
    private static final FormatterService FORMATTER = new FormatterService();
    private static final RenameBindingService RENAME = new RenameBindingService();
    private static final SignatureHelpService SIGNATURE_HELP = new SignatureHelpService();
    private static final SemanticIndexService SEMANTIC = new SemanticIndexService();

    public static void main(String[] args) throws Exception {
        if (args.length == 1 && "--bundle-host".equals(args[0])) {
            BundleHostService.run();
            return;
        }
        if (args.length == 1 && "--system-properties".equals(args[0])) {
            System.out.println(GSON.toJson(System.getProperties()));
            return;
        }
        LogManager.getLogManager().reset();
        Logger root = Logger.getLogger("");
        root.setLevel(Level.ALL);
        java.util.logging.StreamHandler stderrHandler =
            new java.util.logging.StreamHandler(System.err, new java.util.logging.SimpleFormatter());
        stderrHandler.setLevel(Level.ALL);
        root.addHandler(stderrHandler);

        // JavaLanguageServerPlugin.start: turn off substring code completion
        // (AssistOptions.PROPERTY_SubstringMatch) if it isn't explicitly set.
        if (System.getProperty("jdt.codeCompleteSubstringMatch") == null) {
            System.setProperty("jdt.codeCompleteSubstringMatch", "false");
        }

        // Socket daemon mode: --socket <path>
        if (args.length >= 2 && "--socket".equals(args[0])) {
            // A server is about to connect: load the request paths meanwhile.
            BridgeWarmup.start(Main::warmupDispatch);
            runSocketServer(args[1]);
            return;
        }

        // Legacy stdio mode (backward compat / testing).
        BufferedReader stdin = new BufferedReader(new InputStreamReader(System.in, "UTF-8"));
        PrintWriter stdout = new PrintWriter(new OutputStreamWriter(System.out, "UTF-8"), true);
        LOG.info("ecj-bridge ready (stdio mode)");
        serveConnection(stdin, stdout, COMPILER, FORMATTER);
    }

    /**
     * Bind a Unix domain socket and serve requests from multiple clients,
     * each in its own daemon thread.  Only one JVM process should be running
     * for a given socket path; this method handles the stale-socket case.
     */
    private static void runSocketServer(String socketPathStr) throws Exception {
        java.net.UnixDomainSocketAddress addr =
            java.net.UnixDomainSocketAddress.of(socketPathStr);
        java.nio.file.Path socketPath = java.nio.file.Path.of(socketPathStr);
        java.nio.channels.ServerSocketChannel server;

        // Probe + stale-socket cleanup + bind under an exclusive file lock, so
        // two bridges racing for the same socket can't both end up listening
        // (the loser would delete the winner's socket file and orphan it).
        try (java.nio.channels.FileChannel lockChannel = java.nio.channels.FileChannel.open(
                java.nio.file.Path.of(socketPathStr + ".lock"),
                java.nio.file.StandardOpenOption.CREATE, java.nio.file.StandardOpenOption.WRITE);
             java.nio.channels.FileLock ignoredLock = lockChannel.lock()) {
            // If another live bridge is already listening, exit so the
            // spawning Rust process connects to that one instead.
            try (java.nio.channels.SocketChannel probe = java.nio.channels.SocketChannel.open(addr)) {
                LOG.info("Another ecj-bridge already running at " + socketPathStr + " — exiting.");
                return;
            } catch (IOException ignored) {
                java.nio.file.Files.deleteIfExists(socketPath);
            }
            server = java.nio.channels.ServerSocketChannel.open(java.net.StandardProtocolFamily.UNIX);
            server.bind(addr);
        }

        // Remove the socket file on exit so next launch starts fresh.
        Runtime.getRuntime().addShutdownHook(new Thread(() -> {
            try {
                java.nio.file.Files.deleteIfExists(socketPath);
            } catch (Exception ignored) {}
        }));
        startIdleWatchdog();

        LOG.info("ecj-bridge socket server listening at " + socketPathStr);
        try (server) {
            int clientId = 0;
            while (true) {
                java.nio.channels.SocketChannel channel = server.accept();
                final int id = ++clientId;
                Thread t = new Thread(() -> handleClient(channel, id), "ecj-client-" + id);
                t.setDaemon(true);
                t.start();
            }
        }
    }

    private static final java.util.concurrent.atomic.AtomicInteger ACTIVE_CLIENTS =
        new java.util.concurrent.atomic.AtomicInteger();
    private static final java.util.concurrent.atomic.AtomicLong LAST_ACTIVITY =
        new java.util.concurrent.atomic.AtomicLong(System.currentTimeMillis());

    /**
     * Exit once no client has been connected for `JDTLS_BRIDGE_IDLE_SECS`
     * seconds (default 600; 0 disables), so daemons from old builds or
     * finished sessions don't accumulate.
     */
    private static void startIdleWatchdog() {
        long idleSecs = 600;
        try {
            String env = System.getenv("JDTLS_BRIDGE_IDLE_SECS");
            if (env != null && !env.isBlank()) idleSecs = Long.parseLong(env.trim());
        } catch (NumberFormatException ignored) {}
        if (idleSecs <= 0) return;
        final long idleMillis = idleSecs * 1000;
        Thread t = new Thread(() -> {
            while (true) {
                try {
                    Thread.sleep(Math.min(idleMillis, 30_000));
                } catch (InterruptedException e) {
                    return;
                }
                if (ACTIVE_CLIENTS.get() == 0
                        && System.currentTimeMillis() - LAST_ACTIVITY.get() >= idleMillis) {
                    LOG.info("ecj-bridge idle for " + idleMillis / 1000 + "s with no clients — exiting.");
                    System.exit(0);
                }
            }
        }, "ecj-idle-watchdog");
        t.setDaemon(true);
        t.start();
    }

    /** Run one request on the shared services (used to warm the JVM up). */
    private static Object warmupDispatch(Request request) {
        return dispatch(request, COMPILER, FORMATTER);
    }

    /** Handle one client connection on its own thread. */
    private static void handleClient(java.nio.channels.SocketChannel channel, int id) {
        BridgeWarmup.start(Main::warmupDispatch);
        ACTIVE_CLIENTS.incrementAndGet();
        LAST_ACTIVITY.set(System.currentTimeMillis());
        LOG.info("ecj-bridge client " + id + " connected");
        try (channel) {
            BufferedReader reader = new BufferedReader(new InputStreamReader(
                java.nio.channels.Channels.newInputStream(channel), "UTF-8"));
            // The encoder hands over 8 KB at a time: an answer of 150 MB is otherwise
            // 19,000 writes, each waking the reader for 8 KB.
            PrintWriter writer = new PrintWriter(new OutputStreamWriter(new java.io.BufferedOutputStream(
                java.nio.channels.Channels.newOutputStream(channel), 1 << 17), "UTF-8"), true);
            serveConnection(reader, writer, COMPILER, FORMATTER);
        } catch (Exception e) {
            LOG.log(Level.WARNING, "ecj-bridge client " + id + " error", e);
        }
        LOG.info("ecj-bridge client " + id + " disconnected");
        LAST_ACTIVITY.set(System.currentTimeMillis());
        ACTIVE_CLIENTS.decrementAndGet();
    }

    /**
     * Core request/response loop shared by both stdio and socket modes.
     *
     * Requests of a connection run concurrently and each response is written when
     * it is ready: clients match responses to requests by id. Awaiting every
     * request before reading the next one made a slow request (a cold first
     * compile) hold up all the requests queued behind it.
     */
    private static void serveConnection(BufferedReader in, PrintWriter out,
                                        CompilationService compiler,
                                        FormatterService formatter) {
        new Connection(in, out, compiler, formatter).work(true);
    }

    /** At most N_CORES heavy ECJ operations run at once, however many clients are connected. */
    private static final java.util.concurrent.Semaphore ANALYSIS_PERMITS =
        new java.util.concurrent.Semaphore(Runtime.getRuntime().availableProcessors());

    /**
     * The threads serving one connection. One of them waits for the next request;
     * when it has read and parsed one, another thread takes over the waiting and
     * the first runs the request and writes its response itself. A request is thus
     * handled by the thread its arrival woke up: handing every request to a pool
     * cost a second thread wake-up per request, several times the work of a
     * cheap one. Requests are still read and parsed in order by one thread at a
     * time, which the connection's source sets rely on.
     */
    private static final class Connection {
        private static final int MAX_WORKERS = Math.max(2, Runtime.getRuntime().availableProcessors());
        private final BufferedReader in;
        private final PrintWriter out;
        private final CompilationService compiler;
        private final FormatterService formatter;
        private final SourceStore sources = new SourceStore();
        private final java.util.concurrent.locks.ReentrantLock reading = new java.util.concurrent.locks.ReentrantLock();
        /** Threads serving the connection, and those of them waiting for the next request. */
        private int workers = 1;
        private int waiting;
        private volatile boolean closed;

        Connection(BufferedReader in, PrintWriter out, CompilationService compiler,
                   FormatterService formatter) {
            this.in = in;
            this.out = out;
            this.compiler = compiler;
            this.formatter = formatter;
        }

        /** Serve requests until the connection closes ({@code first}) or this extra thread is idle. */
        void work(boolean first) {
            SourceStore.CURRENT.set(sources);
            try {
                while (!closed) {
                    String line;
                    Request request = null;
                    Exception malformed = null;
                    long parseNanos = 0;
                    long parsedAt = 0;
                    synchronized (this) {
                        waiting++;
                    }
                    try {
                        // An extra thread that never gets to read is not needed any more.
                        if (first) {
                            reading.lock();
                        } else if (!reading.tryLock(30, java.util.concurrent.TimeUnit.SECONDS)) {
                            return;
                        }
                    } catch (InterruptedException e) {
                        return;
                    } finally {
                        synchronized (this) {
                            waiting--;
                        }
                    }
                    try {
                        if (closed) return;
                        do {
                            line = in.readLine();
                        } while (line != null && line.trim().isEmpty());
                        if (line == null) {
                            closed = true;
                            return;
                        }
                        if (PerfTrace.ENABLED) PerfTrace.line("line read=" + PerfTrace.epochMicros());
                        long parseStart = System.nanoTime();
                        try {
                            request = parse(line);
                            if (request != null) {
                                request.classpath = sources.shared(request.classpath);
                                request.options = sources.shared(request.options);
                            }
                        } catch (RuntimeException e) {
                            malformed = e;
                        }
                        parsedAt = System.nanoTime();
                        parseNanos = parsedAt - parseStart;
                    } catch (IOException e) {
                        closed = true;
                        LOG.log(Level.WARNING, "Connection read error", e);
                        return;
                    } finally {
                        if (!SEQUENTIAL) reading.unlock();
                    }
                    try {
                        if (malformed != null || request == null) {
                            respond(out, line, 60, null, malformed != null ? malformed
                                    : new IllegalArgumentException("empty request"));
                            continue;
                        }
                        if (!SEQUENTIAL) ensureReader();
                        run(request, line, parseNanos, parsedAt);
                    } finally {
                        if (SEQUENTIAL) reading.unlock();
                    }
                }
            } finally {
                SourceStore.CURRENT.remove();
                synchronized (this) {
                    workers--;
                }
            }
        }

        /** Start a thread to wait for the next request when none does. */
        private void ensureReader() {
            synchronized (this) {
                if (waiting > 0 || workers >= MAX_WORKERS || closed) return;
                workers++;
            }
            Thread thread = new Thread(() -> work(false), "ecj-analysis");
            thread.setDaemon(true);
            thread.start();
        }

        private void run(Request request, String line, long parseNanos, long parsedAt) {
            long timeout = 60;
            boolean binarySearch = "navData".equals(request.method) && request.includeClassFiles
                    || "semanticSearch".equals(request.method) && request.query != null
                            && request.query.has("op")
                            && ("binaryReferences".equals(request.query.get("op").getAsString())
                                    || "writeLibraryIndex".equals(request.query.get("op").getAsString()));
            if (binarySearch) timeout = 120;
            InFlight flight = new InFlight(out, line, timeout);
            IN_FLIGHT.put(flight, Boolean.TRUE);
            Object response = null;
            Throwable failure = null;
            ANALYSIS_PERMITS.acquireUninterruptibly();
            try {
                long started = System.nanoTime();
                long cpuBefore = PerfTrace.ENABLED ? PerfTrace.threadCpuNanos() : 0;
                long delayBefore = PerfTrace.ENABLED ? PerfTrace.threadRunDelayNanos() : 0;
                response = Ahead.take(sources, request);
                if (response == null) {
                    response = dispatch(request, compiler, formatter);
                    Ahead.asked(sources, request);
                }
                if (PerfTrace.ENABLED) {
                    PerfTrace.request(request, line.length(), parseNanos, started - parsedAt, System.nanoTime() - started,
                        PerfTrace.threadCpuNanos() - cpuBefore, PerfTrace.threadRunDelayNanos() - delayBefore);
                }
            } catch (RuntimeException | Error e) {
                failure = e;
            } finally {
                ANALYSIS_PERMITS.release();
                IN_FLIGHT.remove(flight);
                lastServedNanos = System.nanoTime();
            }
            if (flight.answered.compareAndSet(false, true)) {
                respond(out, line, timeout, response, failure);
            }
        }
    }

    /** A request as a connection reads it; its source set is the one {@link SourceStore#CURRENT} makes of the line. */
    static Request parse(String line) {
        return GSON.fromJson(line, Request.class);
    }

    private static volatile long lastServedNanos = System.nanoTime();

    /** Whether no request has been running for {@code nanos}: work that only saves time later waits for that. */
    static boolean idleFor(long nanos) {
        return IN_FLIGHT.isEmpty() && System.nanoTime() - lastServedNanos >= nanos;
    }

    /** A request being run, for the watchdog that answers the ones running too long. */
    private static final class InFlight {
        final PrintWriter out;
        final String line;
        final long timeoutSeconds;
        final long deadline;
        final java.util.concurrent.atomic.AtomicBoolean answered = new java.util.concurrent.atomic.AtomicBoolean();

        InFlight(PrintWriter out, String line, long timeoutSeconds) {
            this.out = out;
            this.line = line;
            this.timeoutSeconds = timeoutSeconds;
            this.deadline = System.nanoTime() + timeoutSeconds * 1_000_000_000L;
        }
    }

    private static final java.util.concurrent.ConcurrentHashMap<InFlight, Boolean> IN_FLIGHT =
        new java.util.concurrent.ConcurrentHashMap<>();

    static {
        // A request that outlives its timeout is answered with an error; its work goes on.
        Thread watchdog = new Thread(() -> {
            while (true) {
                try {
                    Thread.sleep(1000);
                } catch (InterruptedException e) {
                    return;
                }
                long now = System.nanoTime();
                for (InFlight flight : IN_FLIGHT.keySet()) {
                    if (now - flight.deadline >= 0 && flight.answered.compareAndSet(false, true)) {
                        respond(flight.out, flight.line, flight.timeoutSeconds, null,
                                new java.util.concurrent.TimeoutException());
                    }
                }
            }
        }, "ecj-request-watchdog");
        watchdog.setDaemon(true);
        watchdog.start();
    }

    /**
     * Requests of one connection overlap unless {@code JDTLS_BRIDGE_SEQUENTIAL} is set.
     * Answering them one at a time made a cold request hold up everything queued
     * behind it, including the validation compile whose duration sets the
     * diagnostics debounce.
     */
    private static final boolean SEQUENTIAL = System.getenv("JDTLS_BRIDGE_SEQUENTIAL") != null;

    /** Write the response of one request, or the error that replaces it. */
    /** Matches from which a navigation answer is written in runs (that of a library search has 80,000). */
    private static final int MANY_LOCATIONS = 20_000;
    private static final java.lang.reflect.Type LOCATIONS =
            new com.google.gson.reflect.TypeToken<List<NavigationDataService.RawLocation>>() {}.getType();

    /**
     * The line of a response. The matches of a library search make 100 MB of it:
     * they are written in runs on the search's threads, which have nothing left
     * to do by then, and the rest of the answer is written around them.
     */
    private static String line(Object response) {
        if (!(response instanceof NavigationDataService.NavDataResponse answer) || answer.locations == null
                || answer.locations.size() < MANY_LOCATIONS) {
            return GSON.toJson(response);
        }
        List<NavigationDataService.RawLocation> locations = answer.locations;
        String open = "{\"locations\":[";
        String around;
        try {
            answer.locations = List.of();
            around = GSON.toJson(answer);
        } finally {
            answer.locations = locations;
        }
        if (!around.startsWith(open + "]")) return GSON.toJson(response);
        List<java.util.function.Supplier<String>> runs = new java.util.ArrayList<>();
        for (int start = 0; start < locations.size(); start += 4096) {
            List<NavigationDataService.RawLocation> run = locations.subList(start, Math.min(locations.size(), start + 4096));
            runs.add(() -> {
                String written = GSON.toJson(run, LOCATIONS);
                return written.substring(1, written.length() - 1);
            });
        }
        StringBuilder line = new StringBuilder(locations.size() * 1400).append(open);
        boolean first = true;
        for (String run : SearchBatches.inOrder(runs)) {
            if (!first) line.append(',');
            first = false;
            line.append(run);
        }
        return line.append(around, open.length(), around.length()).toString();
    }

    private static void respond(PrintWriter out, String request, long timeoutSeconds, Object response,
                                Throwable failure) {
        try {
            if (failure == null) {
                if (PerfTrace.ENABLED) {
                    long started = System.nanoTime();
                    String json = line(response);
                    out.println(json);
                    PerfTrace.line("respond id=" + extractId(request) + " bytes=" + json.length()
                        + " write=" + (System.nanoTime() - started) / 1000 + " written=" + PerfTrace.epochMicros());
                    return;
                }
                out.println(line(response));
                return;
            }
            long reqId = extractId(request);
            Throwable cause = failure;
            while ((cause instanceof java.util.concurrent.ExecutionException
                    || cause instanceof java.util.concurrent.CompletionException) && cause.getCause() != null) {
                cause = cause.getCause();
            }
            if (cause instanceof java.util.concurrent.TimeoutException) {
                out.println(GSON.toJson(new ErrorResponse(reqId, "Request timed out after " + timeoutSeconds + "s")));
                LOG.warning("Request timed out: " + request);
                return;
            }
            out.println(GSON.toJson(new ErrorResponse(reqId, cause.getClass().getSimpleName() + ": " + cause.getMessage())));
            LOG.log(Level.SEVERE, "Error processing request: " + request, cause);
        } catch (RuntimeException e) {
            LOG.log(Level.WARNING, "Cannot write response", e);
        }
    }

    private static Object dispatch(Request req,
                                   CompilationService compiler,
                                   FormatterService formatter) {
        BridgeOptions.setCurrent(req.options);
        ClasspathPrewarm.seen(req);
        return switch (req.method) {
            case "compile" -> {
                // An edit's check of a few units: have their DOMs ready for the requests that follow.
                if (req.uris != null && req.uris.size() <= 4 && !req.collectClassFiles && !req.collectGeneratedSources
                        && req.files instanceof SourceSet) {
                    Map<String, String> requestOptions = req.options;
                    SourceStore connection = SourceStore.CURRENT.get();
                    if (connection != null) BridgeWarmup.documentChecked();
                    ANALYSIS_POOL.execute(() -> {
                        BridgeOptions.setCurrent(requestOptions);
                        try {
                            NavigationDataService.prime(req);
                            HoverService.prime(req);
                            SemanticAstService.prime(req);
                            Ahead.prepare(connection, req, Main::warmupDispatch);
                        } catch (RuntimeException | LinkageError ignored) {
                            // best effort: the first request resolves what is missing
                        }
                    });
                }
                Map<String, String> generated = new LinkedHashMap<>();
                Map<String, Map<String, String>> classes = new LinkedHashMap<>();
                List<BridgeDiagnostic> diags = compiler.compile(
                    req.files, orEmpty(req.classpath), orDefault(req.sourceLevel), req.uris, req.expectedPackages,
                    req.collectGeneratedSources ? generated : null, req.collectClassFiles ? classes : null);
                DiagnosticsResponse response = new DiagnosticsResponse(req.id, diags);
                response.generatedSources = generated;
                response.classFiles = classes;
                yield response;
            }
            case "hoverInfo" -> {
                java.util.Map<String, Object> info = new java.util.LinkedHashMap<>();
                info.put("id", req.id);
                info.put("method", "hoverInfo");
                info.putAll(HoverService.hoverInfo(req, req.line, req.character));
                yield info;
            }
            case "signatureHelpData" -> SIGNATURE_HELP.compute(
                    req.id, req.files, orEmpty(req.classpath), orDefault(req.sourceLevel), req.uri,
                    req.searchOffset, req.contextOffset, req.fallbackName, req.description);
            case "codeAssist" -> new CodeAssistResponse(req.id, CodeAssistService.handle(req));
            case "semanticSearch" -> new SemanticSearchResponse(req.id, SEMANTIC.request(
                req.files, orEmpty(req.classpath), orDefault(req.sourceLevel), req.query));
            case "renameTarget" -> new RenameTargetResponse(req.id, RENAME.target(
                req.files, orEmpty(req.classpath), orDefault(req.sourceLevel), req.uri, req.offset));
            case "renameOccurrences" -> new RenameOccurrencesResponse(req.id, RENAME.occurrences(
                req.files, orEmpty(req.classpath), orDefault(req.sourceLevel), req.uris, req.names, req.packageName));
            case "inlayHints" -> new InlayHintsResponse(req.id, new InlayHintService().collect(req));
            case "format" -> {
                List<BridgeFormatEdit> edits = formatter.format(req.source, req.formatKind, req.offset,
                    req.length, req.indentationLevel, req.lineSeparator, req.options);
                yield new FormatEditsResponse(req.id, edits);
            }
            case "navData" -> NavigationDataService.navData(req);
            case "classFileContents" -> NavigationDataService.classFileContents(req);
            case "classFileInfo" -> NavigationDataService.classFileInfo(req);
            case "astBindings" -> AstBindingsService.handle(req);
            case "readJarEntry" -> {
                // JavaElement.getURLContents for a jar: the charset of the
                // HTML <meta> tag, else UTF-8
                try (java.util.zip.ZipFile zip = new java.util.zip.ZipFile(req.archive)) {
                    java.util.zip.ZipEntry e = zip.getEntry(req.entry);
                    if (e == null) {
                        yield new ErrorResponse(req.id, "missing entry " + req.entry);
                    }
                    byte[] bytes;
                    try (java.io.InputStream in = zip.getInputStream(e)) {
                        bytes = in.readAllBytes();
                    }
                    String head = new String(bytes, 0, Math.min(bytes.length, 4096), java.nio.charset.StandardCharsets.ISO_8859_1);
                    java.util.regex.Matcher m = java.util.regex.Pattern
                            .compile("(?i)<meta[^>]*charset=\\\"?([A-Za-z0-9_\\-]+)").matcher(head);
                    java.nio.charset.Charset cs = java.nio.charset.StandardCharsets.UTF_8;
                    if (m.find()) {
                        try {
                            cs = java.nio.charset.Charset.forName(m.group(1));
                        } catch (Exception ignored) {
                            // keep UTF-8
                        }
                    }
                    yield new NavigationDataService.ClassFileContentsResponse(req.id, new String(bytes, cs));
                } catch (java.io.IOException ex) {
                    yield new ErrorResponse(req.id, ex.toString());
                }
            }
            case "extractJarEntry" -> {
                try (java.util.zip.ZipFile zip = new java.util.zip.ZipFile(req.archive)) {
                    java.util.zip.ZipEntry e = zip.getEntry(req.entry);
                    if (e == null) {
                        yield new ErrorResponse(req.id, "missing entry " + req.entry);
                    }
                    java.nio.file.Path out = java.nio.file.Path.of(req.output);
                    java.nio.file.Files.createDirectories(out.getParent());
                    try (java.io.InputStream in = zip.getInputStream(e)) {
                        java.nio.file.Files.copy(in, out, java.nio.file.StandardCopyOption.REPLACE_EXISTING);
                    }
                    yield new OkResponse(req.id);
                } catch (java.io.IOException ex) {
                    yield new ErrorResponse(req.id, ex.toString());
                }
            }
            case "semanticAst" -> SemanticAstService.handle(req);
            case "formatBatch" -> {
                List<List<BridgeFormatEdit>> results = new ArrayList<>();
                for (FormatJob job : req.jobs == null ? List.<FormatJob>of() : req.jobs) {
                    results.add(formatter.formatExisting(job.source, job.kind, job.offset, job.length,
                        job.indentationLevel, req.lineSeparator, req.options));
                }
                yield new FormatBatchResponse(req.id, results);
            }
            case "compiledClasses" -> new CompiledClassesResponse(req.id, compiler.compiledClasses(
                req.files, orEmpty(req.classpath), orDefault(req.sourceLevel), req.names));
            case "referencedModules" -> new ReferencedModulesResponse(req.id, compiler.referencedModules(
                req.files, orEmpty(req.classpath), orDefault(req.sourceLevel)));
            case "shutdown" -> new OkResponse(req.id);
            default -> new ErrorResponse(req.id, "Unknown method: " + req.method);
        };
    }

    private static List<String> orEmpty(List<String> l) { return l != null ? l : Collections.emptyList(); }
    private static String orDefault(String l) { return (l != null && !l.isEmpty()) ? l : "21"; }
    private static long extractId(String j) {
        try { int i = j.indexOf("\"id\""); int c = j.indexOf(':', i); int s = c + 1; while (j.charAt(s) == ' ') s++; int e = s; while (Character.isDigit(j.charAt(e))) e++; return Long.parseLong(j.substring(s, e)); }
        catch (Exception e) { return 0; }
    }

}
