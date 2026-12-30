package com.jdtls.ecjbridge;

import java.util.ArrayList;
import java.util.List;
import java.util.Locale;
import java.util.Set;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

import org.eclipse.jdt.core.dom.TextBlock;
import org.eclipse.jdt.core.manipulation.internal.javadoc.JavaCodeTokenizer;
import org.eclipse.jdt.core.manipulation.internal.javadoc.JavaCodeTokenizer.JavaCodeToken;

/** Tokens of a text block below a {@code // language=java} comment (jdt.ls {@code SemanticTokensVisitor.visit(TextBlock)}). */
final class TextBlockHighlighter {

    record Token(int offset, int length, String type) {}

    private static final Pattern LANGUAGE_COMMENT = Pattern.compile("^\\s*//\\s*language\\s*=\\s*(\\w+)\\s*$");

    private static final Set<String> MODIFIERS = Set.of("abstract", "class", "enum", "extends", "final", "implements", "interface", "native", "permits", "private", "protected", "public", "record", "sealed", "static", "strictfp", "synchronized", "transient", "volatile");

    private TextBlockHighlighter() {}

    static List<Token> tokens(String source, TextBlock block) {
        if (!"java".equals(language(source, block))) {
            return List.of();
        }
        String escaped = block.getEscapedValue();
        int start = escaped.indexOf('\n') + 1;
        int end = escaped.length() - 3; // before closing """
        if (start == 0 || end <= start) {
            return List.of();
        }
        String content = escaped.substring(start, end);
        int base = block.getStartPosition() + start;
        List<Token> result = new ArrayList<>();
        for (JavaCodeToken t : JavaCodeTokenizer.tokenizeToTokens(content)) {
            String type = type(t.cssClass(), content.substring(t.offset(), t.offset() + t.length()));
            if (type != null) {
                result.add(new Token(base + t.offset(), t.length(), type));
            }
        }
        return result;
    }

    private static String language(String source, TextBlock block) {
        int end = lineStart(source, block.getStartPosition()) - 1;
        while (end >= 0 && (source.charAt(end) == '\n' || source.charAt(end) == '\r')) {
            end--;
        }
        if (end < 0) {
            return null;
        }
        Matcher m = LANGUAGE_COMMENT.matcher(source.substring(lineStart(source, end), end + 1));
        return m.matches() ? m.group(1).toLowerCase(Locale.ROOT) : null;
    }

    private static int lineStart(String source, int offset) {
        int pos = offset;
        while (pos > 0 && source.charAt(pos - 1) != '\n' && source.charAt(pos - 1) != '\r') {
            pos--;
        }
        return pos;
    }

    private static String type(String cssClass, String text) {
        if (cssClass == null) {
            return null;
        }
        return switch (cssClass) {
            case "jc-keyword" -> MODIFIERS.contains(text) ? "modifier" : "keyword";
            case "jc-keyword-return" -> "keyword";
            case "jc-string" -> "string";
            case "jc-comment" -> "comment";
            case "jc-annotation" -> "decorator";
            case "jc-type" -> "class";
            case "jc-method-decl", "jc-method" -> "method";
            case "jc-param" -> "parameter";
            case "jc-local-var-decl", "jc-local-var" -> "variable";
            case "jc-number" -> "number";
            case "jc-type-arg" -> "typeParameter";
            case "jc-field", "jc-static-field", "jc-static-final-field" -> "property";
            case "jc-enum" -> "enum";
            default -> null;
        };
    }
}
