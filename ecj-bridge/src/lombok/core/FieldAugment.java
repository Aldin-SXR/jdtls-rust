package lombok.core;

import java.lang.reflect.Method;

/** See {@link lombok.eclipse.EcjAugments}. */
public final class FieldAugment {
    private final Object augment;
    private final Method get;

    private FieldAugment(Object augment, Method get) {
        this.augment = augment;
        this.get = get;
    }

    public static FieldAugment hidden(String field) {
        try {
            Method loader = Class.forName("lombok.launch.Main").getDeclaredMethod("getShadowClassLoader");
            loader.setAccessible(true);
            ClassLoader lombok = (ClassLoader) loader.invoke(null);
            Object augment = lombok.loadClass("lombok.eclipse.EcjAugments").getField(field).get(null);
            return new FieldAugment(augment, lombok.loadClass("lombok.core.FieldAugment").getMethod("get", Object.class));
        } catch (ReflectiveOperationException e) {
            java.util.logging.Logger.getLogger(FieldAugment.class.getName()).warning("Lombok's " + field + " is not available: " + e);
            return new FieldAugment(null, null);
        }
    }

    public Object get(Object node) {
        try {
            return augment == null ? null : get.invoke(augment, node);
        } catch (ReflectiveOperationException e) {
            throw new IllegalStateException(e);
        }
    }
}
