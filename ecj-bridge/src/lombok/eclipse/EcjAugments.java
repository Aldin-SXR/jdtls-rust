package lombok.eclipse;

import lombok.core.FieldAugment;

/**
 * Lombok's agent patches the JDT with code that refers to this class, but the
 * class itself is hidden in Lombok's own class loader. Eclipse makes it visible
 * to the JDT through OSGi; here this stand-in leads to the hidden one. Lombok's
 * loader prefers its own classes, so Lombok never sees the stand-in.
 */
public final class EcjAugments {
    public static final FieldAugment ASTNode_generatedBy = FieldAugment.hidden("ASTNode_generatedBy");
    public static final FieldAugment CompilationUnit_javadoc = FieldAugment.hidden("CompilationUnit_javadoc");

    private EcjAugments() {}
}
