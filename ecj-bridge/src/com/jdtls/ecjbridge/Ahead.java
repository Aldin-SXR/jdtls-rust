package com.jdtls.ecjbridge;

import java.lang.reflect.Field;
import java.util.Map;
import java.util.Objects;
import java.util.function.Function;

import com.jdtls.ecjbridge.BridgeProtocol.Request;

/**
 * Answers made ahead of their requests. What an editor asked about a file last
 * (the hover under the pointer, the definition of the name at the caret) it
 * usually asks again once the file has changed. When an edit is compiled, the
 * last such request of the connection is answered again for the new revision,
 * next to the compilation, and the answer kept: a request that asks exactly
 * that of exactly that revision gets it without waiting for its resolution.
 *
 * <p>The answer is what the request itself would compute, a moment earlier: it
 * is made by the same dispatch, from the request as it was last sent with only
 * its sources replaced, and handed out only to a request equal to that one in
 * every field but its id.
 *
 * <p>{@code JDTLS_BRIDGE_NO_AHEAD} turns it off.
 */
final class Ahead {
    private static final boolean DISABLED = System.getenv("JDTLS_BRIDGE_NO_AHEAD") != null;
    /** A request is repeated ahead while the client asked it this recently. */
    private static final long RECENT_NANOS = 120_000_000_000L;
    private static final Field[] FIELDS = Request.class.getFields();

    /** A request the client sent, and when. */
    record Asked(Request request, long nanos) {}

    /** A request as it is expected, and its answer. */
    record Answered(Request request, Object response) {}

    private Ahead() {}

    /** The kind of repeatable request {@code request} is, with its file; null for any other request. */
    private static String kind(Request request) {
        if (DISABLED || request.uri == null || request.classFile != null || !(request.files instanceof SourceSet)) {
            return null;
        }
        if ("hoverInfo".equals(request.method)) return "hoverInfo|" + request.uri;
        if ("navData".equals(request.method) && "definition".equals(request.op)) return "definition|" + request.uri;
        return null;
    }

    /** The answer made ahead for {@code request}, or null. It is handed out once. */
    static Object take(SourceStore store, Request request) {
        String kind = kind(request);
        if (kind == null) return null;
        Answered ahead = store.answeredAhead.get(kind);
        if (ahead == null || !same(ahead.request(), request) || !store.answeredAhead.remove(kind, ahead)) return null;
        // Asked again: still the request to repeat after the next edit.
        store.lastAsked.put(kind, new Asked(request, System.nanoTime()));
        Object response = ahead.response();
        if (response instanceof BridgeProtocol.Response typed) {
            typed.id = request.id;
        } else if (response instanceof Map<?, ?> map) {
            @SuppressWarnings("unchecked")
            Map<String, Object> fields = (Map<String, Object>) map;
            fields.put("id", request.id);
        } else {
            return null;
        }
        return response;
    }

    /** Remember {@code request}, which has just been answered, as the last of its kind. */
    static void asked(SourceStore store, Request request) {
        String kind = kind(request);
        if (kind == null) return;
        if (store.lastAsked.size() > 64) store.lastAsked.clear();
        store.lastAsked.put(kind, new Asked(request, System.nanoTime()));
    }

    /**
     * Answer the connection's recent requests about the units {@code compile} checks
     * again, for the sources it checks.
     */
    static void prepare(SourceStore store, Request compile, Function<Request, Object> dispatch) {
        if (DISABLED || store == null || compile.uris == null || !(compile.files instanceof SourceSet)) return;
        long now = System.nanoTime();
        for (String uri : compile.uris) {
            for (String name : new String[] {"hoverInfo|", "definition|"}) {
                String kind = name + uri;
                Asked last = store.lastAsked.get(kind);
                if (last == null || now - last.nanos() > RECENT_NANOS) continue;
                Request again = copy(last.request());
                again.id = -1;
                again.files = compile.files;
                Object response;
                try {
                    response = dispatch.apply(again);
                } catch (RuntimeException | LinkageError e) {
                    continue;
                }
                if (response == null) continue;
                if (store.answeredAhead.size() > 64) store.answeredAhead.clear();
                store.answeredAhead.put(kind, new Answered(again, response));
            }
        }
    }

    private static Request copy(Request request) {
        Request copy = new Request();
        try {
            for (Field field : FIELDS) field.set(copy, field.get(request));
        } catch (IllegalAccessException e) {
            throw new IllegalStateException(e);
        }
        return copy;
    }

    /** Whether two requests ask the same of the same sources: every field but the id. */
    private static boolean same(Request expected, Request actual) {
        try {
            for (Field field : FIELDS) {
                if (field.getName().equals("id")) continue;
                Object first = field.get(expected);
                Object second = field.get(actual);
                if (first != second && !Objects.deepEquals(first, second)) return false;
            }
            return true;
        } catch (IllegalAccessException e) {
            return false;
        }
    }
}
