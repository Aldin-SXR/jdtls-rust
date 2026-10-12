package com.jdtls.ecjbridge;

import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.function.Function;

import com.google.gson.JsonObject;
import com.jdtls.ecjbridge.BridgeProtocol.Request;

/**
 * Runs representative requests over a tiny in-memory project so that the
 * compiler, resolver, navigation, hover, completion and semantic-AST paths are
 * loaded and JIT-compiled before the first editor request needs them. The
 * first request of each kind otherwise pays for class loading and interpreted
 * execution of the whole ECJ/DOM pipeline (hundreds of milliseconds each).
 *
 * Results are discarded and every step is best effort. Set
 * {@code JDTLS_BRIDGE_NO_WARMUP} to skip it.
 */
final class BridgeWarmup {
    private static final String URI_ROOT = "file:///jdtls-bridge-warmup/src/warm/";
    private static boolean started;
    /** The drill runs while no request has been served for this long. */
    private static final long DRILL_IDLE_NANOS = 10_000_000L;
    /** The edit drill keeps further away from requests: its steps are longer, and typing leaves gaps of the other length. */
    private static final long EDIT_DRILL_IDLE_NANOS = 50_000_000L;

    private BridgeWarmup() {}

    /** Start the warm-up once, on a background thread. */
    static synchronized void start(Function<Request, Object> dispatch) {
        if (started || System.getenv("JDTLS_BRIDGE_NO_WARMUP") != null
                || Runtime.getRuntime().availableProcessors() < 4) {
            return;
        }
        started = true;
        Thread thread = new Thread(() -> run(dispatch), "ecj-warmup");
        thread.setDaemon(true);
        thread.setPriority(Thread.MIN_PRIORITY);
        thread.start();
    }

    private static void run(Function<Request, Object> dispatch) {
        Map<String, String> files = new LinkedHashMap<>();
        files.put(URI_ROOT + "Shape.java", """
                package warm;

                import java.util.List;

                /** A shape. */
                public interface Shape {
                    /** Area of the shape. */
                    double area();

                    default String describe() {
                        return getClass().getSimpleName() + " " + area();
                    }

                    static double total(List<? extends Shape> shapes) {
                        return shapes.stream().mapToDouble(Shape::area).sum();
                    }
                }
                """);
        files.put(URI_ROOT + "Circle.java", """
                package warm;

                /** A circle. */
                public class Circle implements Shape {
                    private final double radius;

                    public Circle(double radius) {
                        this.radius = radius;
                    }

                    public double radius() {
                        return radius;
                    }

                    @Override
                    public double area() {
                        return Math.PI * radius * radius;
                    }
                }
                """);
        String main = """
                package warm;

                import java.util.ArrayList;
                import java.util.HashMap;
                import java.util.List;
                import java.util.Map;
                import java.util.Optional;
                import java.util.stream.Collectors;

                public class Main {
                    private final Circle helper = new Circle(2.0);
                    private final Map<String, List<Shape>> groups = new HashMap<>();

                    record Pair<A, B>(A first, B second) {}

                    public double run(int count) {
                        List<Shape> shapes = new ArrayList<>();
                        for (int i = 0; i < count; i++) {
                            shapes.add(new Circle(i));
                        }
                        groups.computeIfAbsent("circles", key -> new ArrayList<>()).addAll(shapes);
                        Optional<Shape> largest = shapes.stream().max((a, b) -> Double.compare(a.area(), b.area()));
                        String names = shapes.stream().map(Shape::describe).collect(Collectors.joining(","));
                        var pair = new Pair<>(names, largest.map(Shape::area).orElse(0.0));
                        switch (count) {
                            case 0 -> System.out.println(pair);
                            default -> System.out.println(names.length());
                        }
                        try {
                            return Shape.total(shapes) + helper.area() + helper.radius();
                        } catch (RuntimeException e) {
                            throw new IllegalStateException(e);
                        }
                    }
                }
                """;
        String uri = URI_ROOT + "Main.java";
        files.put(uri, main);
        int selected = main.indexOf("helper.area") + "helper.a".length();
        int[] position = lineAndCharacter(main, selected);
        long start = System.nanoTime();
        // Further rounds, each an edit followed by the requests an editor sends
        // after one. By default there is none: the server makes what follows an edit
        // ready while it compiles the edit (see Main, "compile"), and rounds that
        // are still running when the first requests arrive slow those down by more
        // than they save (two more rounds and six extra completions: first
        // completion after an early first edit 7.5 ms instead of 4.8, three more
        // CPU-seconds).
        int rounds = Integer.parseInt(System.getenv().getOrDefault("JDTLS_BRIDGE_WARMUP_ROUNDS", "1"));
        // What an editor does: open a file, then edit it and ask about it after
        // every edit. The requests are the ones the server sends, on a source set
        // revised like a connection's, so the paths that follow an edit are loaded
        // and compiled too, not only the first-request ones.
        SourceSet opened = SourceSet.of(files);
        // First the kinds of request an editor may send as soon as it is connected:
        // each loads its own part of the compiler, and the first real request of a
        // kind would otherwise load it while the user waits. Loading several parts
        // at once slows each of them down, so code completion (the request typed
        // against, and the slowest to load) goes first, next to the compiler it
        // shares most classes with; hover, navigation and the index follow.
        for (int[] parts : new int[][] {{0, 2}, {1, 3}}) {
            List<Thread> threads = new java.util.ArrayList<>();
            for (int part : parts) {
                Thread thread = new Thread(() -> session(dispatch, opened, uri, position, selected, part), "ecj-warmup-" + part);
                thread.setDaemon(true);
                thread.setPriority(Thread.MIN_PRIORITY);
                thread.start();
                threads.add(thread);
            }
            for (Thread thread : threads) {
                try {
                    thread.join();
                } catch (InterruptedException e) {
                    return;
                }
            }
        }
        drill(dispatch, opened, uri, main);
        SourceSet revision = opened;
        for (int round = 1; round < rounds; round++) {
            String edited = main.replace("count; i++", "count + " + round + "; i++");
            revision = revision.derive(Map.of(uri, edited), List.of());
            session(dispatch, revision, uri, position, selected, -1);
        }
        Main.LOG.info("ecj-bridge warm-up finished in " + (System.nanoTime() - start) / 1_000_000 + " ms");
        // What follows an edit is drilled once an editor has a document open: the
        // drill costs several CPU-seconds of compilation, which other sessions save.
        try {
            DOCUMENT_CHECKED.await();
        } catch (InterruptedException e) {
            return;
        }
        editDrill(dispatch, files, uri, position);
    }

    private static final java.util.concurrent.CountDownLatch DOCUMENT_CHECKED = new java.util.concurrent.CountDownLatch(1);

    /** A connection had an open document checked, as a server does after it is opened or edited. */
    static void documentChecked() {
        DOCUMENT_CHECKED.countDown();
    }

    /**
     * Definition again, a few hundred times over the names of the file. One pass loads the
     * code that answers a navigation request but leaves it in the interpreter, where a
     * definition takes about 0.3 ms of the bridge's time; a few hundred calls later it is
     * compiled and takes 0.05 ms. A session gets there only after as many requests, and
     * these calls are cheap enough (0.1 s on this one low-priority thread) to make them
     * ahead. They are made only while the bridge is idle: next to the first requests of
     * a session they and the compilations they trigger would take one to two cores from
     * those. {@code JDTLS_BRIDGE_WARMUP_DRILL} sets their number; 0 skips them.
     */
    private static void drill(Function<Request, Object> dispatch, Map<String, String> files, String uri, String text) {
        int count = Integer.parseInt(System.getenv().getOrDefault("JDTLS_BRIDGE_WARMUP_DRILL", "400"));
        // A method of another source file, methods, a type and a constructor of a
        // library, a field, a local variable, a parameter and a source type.
        String[][] names = {{"helper.area", "helper.a"}, {"shapes.add", "shapes.a"}, {"Shape.total", "Shape.t"},
                {"largest.map", "largest.m"}, {"names.length", "na"}, {"groups.computeIfAbsent", "gr"},
                {"new Circle(i)", "new Ci"}, {"count; i++", "co"}, {"Optional<Shape> largest", "Opt"},
                {"new IllegalStateException", "new Ill"}};
        List<int[]> positions = new java.util.ArrayList<>();
        for (String[] name : names) {
            int at = text.indexOf(name[0]);
            if (at >= 0) positions.add(lineAndCharacter(text, at + name[1].length()));
        }
        if (positions.isEmpty()) return;
        Environment environment = Environment.current();
        for (int i = 0; i < count; i++) {
            while (!Main.idleFor(DRILL_IDLE_NANOS)) {
                try {
                    Thread.sleep(1);
                } catch (InterruptedException e) {
                    return;
                }
            }
            int[] position = positions.get(i % positions.size());
            step(dispatch, request("navData", files, uri, environment, r -> {
                r.op = "definition";
                r.line = position[0];
                r.character = position[1];
            }));
        }
    }

    /**
     * An edit and the requests an editor sends right after one, over and over while
     * the bridge is idle. A session runs this code once per edit, so through
     * its first hundreds of edits it is interpreted or barely compiled: resolving
     * the edited unit again and exporting it for completion took 3.9 ms of the
     * bridge's time for the first edits of a session, 1.6 ms after a hundred and
     * 0.6 ms after a thousand. The edits arrive as a connection sends them, a line
     * that names the changed text, because reading that line is part of what is slow
     * at first (0.6 ms, then 0.05). Code completion itself is left out: every
     * completion of a session runs it, edit or not. Most of what the drill costs is
     * the compilation it brings forward (4 CPU-seconds for 60 edits, 6 for 120, 7 for
     * 250, each with the export); the first completion after an edit took 4.1, 3.6,
     * 3.4 and 3.2 ms after none, 60, 120 and 250. The export of the warm-up's file is
     * most of an edit's time here and a small part of what it warms, so only the
     * first edits make it: {@code JDTLS_BRIDGE_WARMUP_EDITS} sets the number of
     * edits (400; 0 skips them), {@code JDTLS_BRIDGE_WARMUP_AST_EDITS} how many of
     * them export (60).
     */
    private static void editDrill(Function<Request, Object> dispatch, Map<String, String> files, String uri, int[] position) {
        int count = Integer.parseInt(System.getenv().getOrDefault("JDTLS_BRIDGE_WARMUP_EDITS", "400"));
        int exported = Integer.parseInt(System.getenv().getOrDefault("JDTLS_BRIDGE_WARMUP_AST_EDITS", "60"));
        if (count <= 0) return;
        String text = files.get(uri);
        Environment environment = Environment.current();
        SourceStore.CURRENT.set(new SourceStore());
        try {
            for (int edit = 0; edit <= count; edit++) {
                JsonObject set = new JsonObject();
                set.addProperty("$id", edit + 1);
                if (edit == 0) {
                    JsonObject whole = new JsonObject();
                    files.forEach(whole::addProperty);
                    set.add("$full", whole);
                } else {
                    // In a method body past the position asked about, which stays where it is.
                    JsonObject changed = new JsonObject();
                    changed.addProperty(uri, text.replace("new IllegalStateException(e)", "new IllegalStateException(\"" + edit + "\", e)"));
                    set.addProperty("$base", edit);
                    set.add("$set", changed);
                    com.google.gson.JsonArray dropped = new com.google.gson.JsonArray();
                    if (edit > 1) dropped.add(edit - 1);
                    set.add("$drop", dropped);
                }
                JsonObject same = new JsonObject();
                same.addProperty("$ref", edit + 1);
                boolean first = true;
                for (String method : edit < exported ? new String[] {"semanticAst", "hoverInfo", "navData"}
                        : new String[] {"hoverInfo", "navData"}) {
                    while (!Main.idleFor(EDIT_DRILL_IDLE_NANOS)) {
                        try {
                            Thread.sleep(5);
                        } catch (InterruptedException e) {
                            return;
                        }
                    }
                    JsonObject line = new JsonObject();
                    line.addProperty("id", -1);
                    line.addProperty("method", method);
                    line.addProperty("uri", uri);
                    line.add("files", first ? set : same);
                    first = false;
                    Request request = Main.parse(line.toString());
                    request.classpath = environment.classpath();
                    request.sourceLevel = environment.sourceLevel();
                    request.options = environment.options();
                    if (method.equals("semanticAst")) {
                        request.shallow = true;
                    } else {
                        if (method.equals("navData")) request.op = "definition";
                        request.line = position[0];
                        request.character = position[1];
                    }
                    step(dispatch, request);
                }
            }
        } catch (RuntimeException e) {
            // best effort, like every step
        } finally {
            SourceStore.CURRENT.remove();
        }
    }

    /** The classpath, compliance and options of the warm-up requests. */
    private record Environment(List<String> classpath, String sourceLevel, Map<String, String> options) {
        /**
         * Those of the workspace once a request named them, so that the caches of
         * its libraries are filled as well; the running JVM's own until then.
         */
        static Environment current() {
            ClasspathPrewarm.Environment workspace = ClasspathPrewarm.first(0);
            return workspace == null ? new Environment(List.of(), "21", null)
                    : new Environment(workspace.classpath(), workspace.sourceLevel(), workspace.options());
        }
    }

    /**
     * The requests that follow opening or editing a file: all of them ({@code part}
     * negative), or one independent part of them.
     */
    private static void session(Function<Request, Object> dispatch, Map<String, String> files, String uri, int[] position,
            int selected, int part) {
        Environment environment = Environment.current();
        java.util.function.BiFunction<String, java.util.function.Consumer<Request>, Object> send = (method, customize) ->
                step(dispatch, request(method, files, uri, environment, customize));
        if (part < 0 || part == 0) {
            send.apply("compile", r -> r.uris = List.of(uri));
        }
        if (part < 0 || part == 1) {
            send.apply("hoverInfo", r -> {
                r.line = position[0];
                r.character = position[1];
            });
            for (String op : new String[] {"definition", "typeDefinition", "referenceTargets", "references"}) {
                if (part < 0 && op.equals("references")) continue;
                send.apply("navData", r -> {
                    r.op = op;
                    r.line = position[0];
                    r.character = position[1];
                    r.includeDeclaration = true;
                });
            }
        }
        if (part < 0 || part == 2) {
            send.apply("codeAssist", r -> {
                r.offset = selected;
                r.query = query("complete");
            });
            send.apply("semanticAst", r -> r.shallow = true);
        }
        if (part < 0 || part == 3) {
            Object selection = send.apply("semanticSearch", r -> {
                r.query = query("select");
                r.query.addProperty("uri", uri);
                r.query.addProperty("line", position[0]);
                r.query.addProperty("character", position[1]);
            });
            String key = selectedKey(selection);
            if (key != null) {
                for (String op : new String[] {"references", "methodDeclarations"}) {
                    send.apply("semanticSearch", r -> {
                        r.query = query(op);
                        r.query.addProperty("key", key);
                        if (op.equals("references")) r.query.addProperty("mode", "references");
                    });
                }
            }
        }
    }

    /** The key of the first element of a {@code select} answer. */
    private static String selectedKey(Object response) {
        try {
            com.google.gson.JsonElement tree = new com.google.gson.Gson().toJsonTree(response);
            com.google.gson.JsonArray elements = tree.getAsJsonObject().getAsJsonObject("result").getAsJsonArray("select");
            return elements == null || elements.isEmpty() ? null : elements.get(0).getAsJsonObject().get("key").getAsString();
        } catch (RuntimeException e) {
            return null;
        }
    }

    private static Request request(String method, Map<String, String> files, String uri, Environment environment,
            java.util.function.Consumer<Request> customize) {
        Request request = new Request();
        request.id = -1;
        request.method = method;
        request.files = files;
        request.uri = uri;
        request.classpath = environment.classpath();
        request.sourceLevel = environment.sourceLevel();
        request.options = environment.options();
        customize.accept(request);
        return request;
    }

    private static JsonObject query(String op) {
        JsonObject query = new JsonObject();
        query.addProperty("op", op);
        return query;
    }

    private static Object step(Function<Request, Object> dispatch, Request request) {
        long started = System.nanoTime();
        Object response = null;
        try {
            response = dispatch.apply(request);
        } catch (RuntimeException | LinkageError ignored) {
            // best effort: a path that fails here is simply not warmed
        }
        PerfTrace.span("warmup " + request.method + (request.op == null ? "" : ":" + request.op), started);
        return response;
    }

    private static int[] lineAndCharacter(String text, int offset) {
        int line = 0;
        int lineStart = 0;
        for (int i = 0; i < offset; i++) {
            if (text.charAt(i) == '\n') {
                line++;
                lineStart = i + 1;
            }
        }
        return new int[] {line, offset - lineStart};
    }
}
