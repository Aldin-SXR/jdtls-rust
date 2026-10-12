package com.jdtls.ecjbridge;

/**
 * What the other files of a project can see of a source file: its text with the
 * bodies of methods, constructors, enum constants and anonymous classes left out.
 *
 * <p>A compiler resolving another unit only builds the declarations of this
 * file (a diet parse), never its bodies. Two texts with the same skeleton
 * therefore give every other unit the same bindings, and what was resolved for
 * those units stays valid when a body is edited.
 *
 * <p>The bodies are found lexically, so the result does not depend on a source
 * level: a block is left out only when it directly follows a parameter list (and
 * an optional {@code throws} clause) inside a type body or at the top level, and
 * its header is not a record declaration. Everything else is kept: initializer
 * blocks, field initializers, lambda bodies. A text whose blocks cannot be
 * matched this way (unterminated literals or comments, unbalanced braces), or
 * that contains text blocks or unicode escapes, is kept whole.
 */
final class SourceSkeleton {
    private SourceSkeleton() {}

    /** Two independent hashes and the length of the kept text. */
    record Signature(long first, long second, int length) {}

    private static final ContentMemo<Signature> SIGNATURES = new ContentMemo<>(64L << 20);

    static Signature of(String text) {
        return SIGNATURES.get(text, SourceSkeleton::scan);
    }

    private static final class Hash {
        long first = 0xcbf29ce484222325L;
        long second = 7;
        int length;

        void add(char c) {
            first = (first ^ c) * 0x100000001b3L;
            second = second * 1_000_003L + c;
            length++;
        }

        void add(String text, int from, int to) {
            for (int i = from; i < to; i++) add(text.charAt(i));
        }

        Signature signature() {
            return new Signature(first, second, length);
        }
    }

    private static Signature whole(String text) {
        Hash hash = new Hash();
        hash.add(text, 0, text.length());
        // Never equal to the signature of a text that was scanned.
        hash.add('￿');
        return hash.signature();
    }

    private static final int TYPE = 0;
    private static final int OTHER = 1;

    private static Signature scan(String text) {
        if (text.contains("\"\"\"") || text.contains("\\u")) return whole(text);
        int n = text.length();
        Hash hash = new Hash();
        int[] kinds = new int[16];
        int depth = 0;
        int keptFrom = 0;
        int parens = 0;
        // State of the member header being read (reset at every member boundary).
        boolean typeHeader = false;
        boolean recordHeader = false;
        boolean afterParameters = false;
        boolean throwsClause = false;
        boolean afterDot = false;
        int i = 0;
        while (i < n) {
            char c = text.charAt(i);
            if (Character.isWhitespace(c)) {
                i++;
                continue;
            }
            if (c == '/' && i + 1 < n && text.charAt(i + 1) == '/') {
                int end = text.indexOf('\n', i);
                i = end < 0 ? n : end + 1;
                continue;
            }
            if (c == '/' && i + 1 < n && text.charAt(i + 1) == '*') {
                int end = text.indexOf("*/", i + 2);
                if (end < 0) return whole(text);
                i = end + 2;
                continue;
            }
            boolean member = depth == 0 || kinds[depth - 1] == TYPE;
            if (c == '"' || c == '\'') {
                int end = literalEnd(text, i);
                if (end < 0) return whole(text);
                i = end;
                afterParameters = false;
                afterDot = false;
                continue;
            }
            if (Character.isJavaIdentifierStart(c)) {
                int end = i + 1;
                while (end < n && Character.isJavaIdentifierPart(text.charAt(end))) end++;
                if (member && parens == 0) {
                    int length = end - i;
                    if (!afterDot) {
                        if (length == 5 && text.startsWith("class", i) || length == 9 && text.startsWith("interface", i)
                                || length == 4 && text.startsWith("enum", i)) {
                            typeHeader = true;
                        } else if (length == 6 && text.startsWith("record", i)) {
                            recordHeader = true;
                        }
                    }
                    if (afterParameters) {
                        if (!throwsClause) {
                            if (length == 6 && text.startsWith("throws", i)) {
                                throwsClause = true;
                            } else {
                                afterParameters = false;
                            }
                        }
                    }
                }
                afterDot = false;
                i = end;
                continue;
            }
            switch (c) {
                case '(' -> {
                    if (member) {
                        parens++;
                        afterParameters = false;
                        throwsClause = false;
                    }
                }
                case ')' -> {
                    if (member) {
                        if (parens > 0) parens--;
                        afterParameters = parens == 0;
                        throwsClause = false;
                    }
                }
                case '{' -> {
                    if (member && parens == 0 && afterParameters && !typeHeader && !recordHeader) {
                        // A body: keep its braces, leave out its content.
                        int close = blockEnd(text, i);
                        if (close < 0) return whole(text);
                        hash.add(text, keptFrom, i + 1);
                        hash.add('\0');
                        keptFrom = close;
                        i = close + 1;
                        typeHeader = recordHeader = afterParameters = throwsClause = afterDot = false;
                        continue;
                    }
                    if (depth == kinds.length) kinds = java.util.Arrays.copyOf(kinds, depth * 2);
                    kinds[depth++] = member && parens == 0 && (typeHeader || recordHeader) ? TYPE : OTHER;
                    if (member && parens == 0) {
                        typeHeader = recordHeader = afterParameters = throwsClause = false;
                    }
                }
                case '}' -> {
                    if (depth == 0) return whole(text);
                    depth--;
                    if (depth == 0 || kinds[depth - 1] == TYPE) {
                        if (parens == 0) typeHeader = recordHeader = afterParameters = throwsClause = false;
                    }
                }
                case ';' -> {
                    if (member && parens == 0) {
                        typeHeader = recordHeader = afterParameters = throwsClause = false;
                    }
                }
                case '.', ',' -> {
                    // Part of a throws clause.
                    if (member && parens == 0 && afterParameters && !throwsClause) afterParameters = false;
                }
                default -> {
                    if (member && parens == 0) afterParameters = false;
                }
            }
            afterDot = c == '.';
            i++;
        }
        if (depth != 0) return whole(text);
        hash.add(text, keptFrom, n);
        return hash.signature();
    }

    /** The index after the string or character literal starting at {@code start}, or -1. */
    private static int literalEnd(String text, int start) {
        char quote = text.charAt(start);
        int n = text.length();
        for (int i = start + 1; i < n; i++) {
            char c = text.charAt(i);
            if (c == '\\') {
                i++;
            } else if (c == quote) {
                return i + 1;
            } else if (c == '\n' || c == '\r') {
                return -1;
            }
        }
        return -1;
    }

    /** The index of the brace closing the block opened at {@code open}, or -1. */
    private static int blockEnd(String text, int open) {
        int n = text.length();
        int depth = 0;
        int i = open;
        while (i < n) {
            char c = text.charAt(i);
            if (c == '/' && i + 1 < n && text.charAt(i + 1) == '/') {
                int end = text.indexOf('\n', i);
                if (end < 0) return -1;
                i = end + 1;
            } else if (c == '/' && i + 1 < n && text.charAt(i + 1) == '*') {
                int end = text.indexOf("*/", i + 2);
                if (end < 0) return -1;
                i = end + 2;
            } else if (c == '"' || c == '\'') {
                int end = literalEnd(text, i);
                if (end < 0) return -1;
                i = end;
            } else {
                if (c == '{') {
                    depth++;
                } else if (c == '}' && --depth == 0) {
                    return i;
                }
                i++;
            }
        }
        return -1;
    }
}
