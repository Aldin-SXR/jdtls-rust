package com.jdtls.ecjbridge;

import java.lang.reflect.Method;
import java.util.List;
import java.util.function.Supplier;
import org.eclipse.jdt.core.dom.*;

/**
 * What a JDT patched by the Lombok agent needs beyond compiling. In Eclipse,
 * Lombok hides the nodes it generates from the tooling and stands aside while
 * the formatter parses; it does neither for a JDT that runs without OSGi.
 */
final class LombokSupport {
    /** Whether the bridge runs with the Lombok agent. */
    static final boolean ACTIVE = ClassLoader.getSystemResource("lombok/launch/Agent.class") != null;

    private static Method push;
    private static Method pop;

    private LombokSupport() {}

    /**
     * Whether Lombok generated {@code node}. Such a node carries the position
     * of its annotation, where the source does not have the node's text.
     */
    static boolean isGenerated(ASTNode node, String source) {
        if (!ACTIVE || source == null) {
            return false;
        }
        if (node instanceof MethodDeclaration method) {
            // The compact constructor and the like keep their real name.
            return !isWritten(method.getName(), source);
        }
        if (node instanceof AbstractTypeDeclaration type) {
            return !isWritten(type.getName(), source);
        }
        if (node instanceof FieldDeclaration field) {
            List<?> fragments = field.fragments();
            return !fragments.isEmpty() && fragments.stream()
                    .noneMatch(f -> isWritten(((VariableDeclarationFragment) f).getName(), source));
        }
        if (node instanceof Modifier modifier) {
            // @Value and @FieldDefaults add modifiers to written fields.
            return !source.startsWith(modifier.getKeyword().toString(), Math.max(0, modifier.getStartPosition()));
        }
        return false;
    }

    private static boolean isWritten(SimpleName name, String source) {
        int start = name.getStartPosition(), end = start + name.getLength();
        if ((name.getFlags() & (ASTNode.RECOVERED | ASTNode.MALFORMED)) != 0) {
            return true;
        }
        if (start < 0 || end > source.length() || end <= start) {
            // A recovered or implicit declaration has no name either.
            return name.getIdentifier().startsWith("$missing$") || start < 0;
        }
        String text = source.substring(start, end);
        return text.equals(name.getIdentifier()) || text.contains("\\u");
    }

    /** Whether {@code name} stands in the source, rather than in code Lombok generated. */
    static boolean isInSource(SimpleName name, String source) {
        return !ACTIVE || source == null || isWritten(name, source);
    }

    /** Run {@code action} on this thread without Lombok ({@code lombok.disable}). */
    static <T> T without(Supplier<T> action) {
        if (!ACTIVE) {
            return action.get();
        }
        try {
            symbols();
            push.invoke(null, "lombok.disable");
        } catch (ReflectiveOperationException e) {
            java.util.logging.Logger.getLogger(LombokSupport.class.getName()).warning("Lombok cannot be disabled: " + e);
            return action.get();
        }
        try {
            return action.get();
        } finally {
            try {
                pop.invoke(null);
            } catch (ReflectiveOperationException e) {
                throw new IllegalStateException(e);
            }
        }
    }

    private static synchronized void symbols() throws ReflectiveOperationException {
        if (push == null) {
            Method loader = Class.forName("lombok.launch.Main").getDeclaredMethod("getShadowClassLoader");
            loader.setAccessible(true);
            Class<?> symbols = ((ClassLoader) loader.invoke(null)).loadClass("lombok.patcher.Symbols");
            pop = symbols.getMethod("pop");
            push = symbols.getMethod("push", String.class);
        }
    }
}
