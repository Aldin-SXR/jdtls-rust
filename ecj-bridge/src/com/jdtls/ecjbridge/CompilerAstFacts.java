package com.jdtls.ecjbridge;

import java.lang.reflect.Method;
import org.eclipse.jdt.core.dom.AST;
import org.eclipse.jdt.core.dom.ASTNode;

/** Flags of the ECJ node backing a resolved DOM node. */
final class CompilerAstFacts {
    private static final Method RESOLVER;
    private static final Method NODE;
    private static final Method TYPE;
    static {
        try {
            RESOLVER = AST.class.getDeclaredMethod("getBindingResolver");
            RESOLVER.setAccessible(true);
            NODE = Class.forName("org.eclipse.jdt.core.dom.DefaultBindingResolver")
                    .getDeclaredMethod("getCorrespondingNode", ASTNode.class);
            NODE.setAccessible(true);
            TYPE = NODE.getDeclaringClass().getDeclaredMethod("getTypeBinding",
                    org.eclipse.jdt.internal.compiler.lookup.TypeBinding.class);
            TYPE.setAccessible(true);
        } catch (ReflectiveOperationException failure) {
            throw new ExceptionInInitializerError(failure);
        }
    }

    static int bits(ASTNode node) {
        var compiler = node(node);
        return compiler == null ? 0 : compiler.bits;
    }

    static org.eclipse.jdt.internal.compiler.ast.ASTNode node(ASTNode node) {
        try {
            Object resolver = RESOLVER.invoke(node.getAST());
            if (!NODE.getDeclaringClass().isInstance(resolver)) return null;
            return (org.eclipse.jdt.internal.compiler.ast.ASTNode) NODE.invoke(resolver, node);
        } catch (ReflectiveOperationException failure) {
            throw new IllegalStateException("cannot read resolved compiler node", failure);
        }
    }

    static org.eclipse.jdt.core.dom.ITypeBinding type(ASTNode node,
            org.eclipse.jdt.internal.compiler.lookup.TypeBinding type) {
        if (type == null) return null;
        try {
            Object resolver = RESOLVER.invoke(node.getAST());
            return (org.eclipse.jdt.core.dom.ITypeBinding) TYPE.invoke(resolver, type);
        } catch (ReflectiveOperationException failure) {
            throw new IllegalStateException("cannot read compiler receiver type", failure);
        }
    }

    /** A type-name binding can survive an unresolved enclosing Javadoc method. */
    static org.eclipse.jdt.internal.compiler.ast.ASTNode typeNameNode(ASTNode node) {
        var compiler = node(node);
        if (compiler == null) {
            // ASTConverter omits the argument mappings when any parameter of
            // a Javadoc method cannot be resolved. The search compiler still
            // resolves the other type references in that argument list.
            for (ASTNode parent = node.getParent(); parent != null; parent = parent.getParent()) {
                if (parent instanceof org.eclipse.jdt.core.dom.MethodRefParameter parameter
                        && parameter.getParent() instanceof org.eclipse.jdt.core.dom.MethodRef method) {
                    int index = method.parameters().indexOf(parameter);
                    var expression = node(method);
                    org.eclipse.jdt.internal.compiler.ast.Expression[] arguments =
                            expression instanceof org.eclipse.jdt.internal.compiler.ast.MessageSend send ? send.arguments
                            : expression instanceof org.eclipse.jdt.internal.compiler.ast.AllocationExpression allocation ? allocation.arguments
                            : null;
                    if (arguments != null && index >= 0 && index < arguments.length
                            && arguments[index] instanceof org.eclipse.jdt.internal.compiler.ast.JavadocArgumentExpression argument) {
                        var reference = argument.argument.type;
                        if (node instanceof org.eclipse.jdt.core.dom.SimpleName name
                                && name.getIdentifier().equals(new String(reference.getLastToken()))
                                || node instanceof org.eclipse.jdt.core.dom.QualifiedName qualified
                                && qualified.getFullyQualifiedName().equals(String.join(".",
                                        java.util.Arrays.stream(reference.getTypeName()).map(String::new).toList()))) compiler = reference;
                    }
                    break;
                }
                if (parent instanceof org.eclipse.jdt.core.dom.Javadoc) break;
            }
        }
        return compiler;
    }

    static org.eclipse.jdt.core.dom.ITypeBinding typeName(ASTNode node) {
        var compiler = typeNameNode(node);
        org.eclipse.jdt.internal.compiler.lookup.TypeBinding binding = null;
        if (compiler instanceof org.eclipse.jdt.internal.compiler.ast.TypeReference reference) {
            binding = reference.resolvedType;
        } else if (compiler instanceof org.eclipse.jdt.internal.compiler.ast.NameReference reference
                && reference.binding instanceof org.eclipse.jdt.internal.compiler.lookup.TypeBinding type) {
            binding = type;
        }
        if (binding instanceof org.eclipse.jdt.internal.compiler.lookup.ArrayBinding array) binding = array.leafComponentType;
        if (binding instanceof org.eclipse.jdt.internal.compiler.lookup.ProblemReferenceBinding problem) binding = problem.closestMatch();
        return type(node, binding);
    }

    /** Compiler Javadoc references, including snippets omitted by ASTConverter. */
    static java.util.List<org.eclipse.jdt.internal.compiler.ast.TypeReference> javadocTypes(
            org.eclipse.jdt.core.dom.CompilationUnit unit) {
        var references = new java.util.ArrayList<org.eclipse.jdt.internal.compiler.ast.TypeReference>();
        if (!(node(unit) instanceof org.eclipse.jdt.internal.compiler.ast.CompilationUnitDeclaration compiler)) return references;
        compiler.traverse(new org.eclipse.jdt.internal.compiler.ASTVisitor() {
            @Override public boolean visit(org.eclipse.jdt.internal.compiler.ast.JavadocSingleTypeReference reference,
                    org.eclipse.jdt.internal.compiler.lookup.ClassScope scope) { references.add(reference); return true; }
            @Override public boolean visit(org.eclipse.jdt.internal.compiler.ast.JavadocSingleTypeReference reference,
                    org.eclipse.jdt.internal.compiler.lookup.BlockScope scope) { references.add(reference); return true; }
            @Override public boolean visit(org.eclipse.jdt.internal.compiler.ast.JavadocQualifiedTypeReference reference,
                    org.eclipse.jdt.internal.compiler.lookup.ClassScope scope) { references.add(reference); return true; }
            @Override public boolean visit(org.eclipse.jdt.internal.compiler.ast.JavadocQualifiedTypeReference reference,
                    org.eclipse.jdt.internal.compiler.lookup.BlockScope scope) { references.add(reference); return true; }
        }, compiler.scope);
        return references;
    }
    /** JDT serializes compiler lambda facts in its Java-model identity. */
    static java.util.Map<String, Object> lambda(org.eclipse.jdt.core.dom.LambdaExpression node) {
        if (!(node(node) instanceof org.eclipse.jdt.internal.compiler.ast.LambdaExpression expression)
                || expression.descriptor == null || expression.resolvedType == null) return java.util.Map.of();
        try {
            var model = org.eclipse.jdt.internal.core.LambdaFactory.createLambdaExpression(null, expression);
            var method = (org.eclipse.jdt.internal.core.LambdaMethod) model.getMethod();
            var serializer = org.eclipse.jdt.internal.core.LambdaExpression.class.getDeclaredMethod(
                    "getHandleMemento", StringBuilder.class, boolean.class, boolean.class);
            serializer.setAccessible(true);
            StringBuilder suffix = new StringBuilder();
            serializer.invoke(model, suffix, false, false);
            method.getHandleMemento(suffix, false);
            suffix.append("=&");
            return java.util.Map.of("handleSuffix", suffix.toString(), "name", method.getElementName(),
                    "parameterSignatures", method.getParameterTypes(), "returnSignature", method.getReturnType(),
                    "sourceStart", expression.sourceStart, "sourceEnd", expression.sourceEnd,
                    "arrowPosition", expression.arrowPosition);
        } catch (ReflectiveOperationException | org.eclipse.jdt.core.JavaModelException failure) {
            throw new IllegalStateException("cannot read compiler lambda identity", failure);
        }
    }

}
