//! `ASTNodes` / `ASTResolving` helpers (jdt.core.manipulation) over the
//! semantic AST.

use super::{BindingRef, Node, NodeKind};

/// `ASTNodes.getUnparenthesedExpression(node)`.
pub fn unparenthesed_expression(node: Node<'_>) -> Node<'_> {
    let mut n = node;
    while n.is(NodeKind::ParenthesizedExpression) {
        match n.child("expression") {
            Some(e) => n = e,
            None => break,
        }
    }
    n
}

/// `ASTNodes.getNormalizedNode(node)`.
pub fn normalized_node(node: Node<'_>) -> Node<'_> {
    let mut current = node;
    if node.location_is("name") && node.parent().is_some_and(|p| p.is(NodeKind::QualifiedName)) {
        current = node.parent().unwrap();
    }
    if current.location_is("name")
        && current.parent().is_some_and(|p| matches!(p.kind(), NodeKind::QualifiedType | NodeKind::SimpleType | NodeKind::NameQualifiedType))
    {
        current = current.parent().unwrap();
    }
    if current.location_is("type") && current.parent().is_some_and(|p| p.is(NodeKind::ParameterizedType)) {
        current = current.parent().unwrap();
    }
    current
}

/// `ASTResolving.findParentStatement(node)`.
pub fn find_parent_statement(node: Node<'_>) -> Option<Node<'_>> {
    let mut n = node;
    while !n.kind().is_statement() {
        n = n.parent()?;
        if n.kind().is_body_declaration() {
            return None;
        }
    }
    Some(n)
}

/// `ASTResolving.findParentBodyDeclaration(node)`.
pub fn find_parent_body_declaration(node: Node<'_>) -> Option<Node<'_>> {
    let mut n = Some(node);
    while let Some(x) = n {
        if x.kind().is_body_declaration() {
            return Some(x);
        }
        n = x.parent();
    }
    None
}

/// `ASTResolving.findParentType(node)`: the enclosing type declaration or
/// anonymous class (excluding `node` itself unless it is one).
pub fn find_parent_type(node: Node<'_>) -> Option<Node<'_>> {
    let mut n = Some(node);
    while let Some(x) = n {
        if x.kind().is_abstract_type_declaration() || x.is(NodeKind::AnonymousClassDeclaration) {
            return Some(x);
        }
        n = x.parent();
    }
    None
}

/// `ASTNodes.getParent(node, kind)` (the node itself excluded).
pub fn parent_of_kind(node: Node<'_>, kind: NodeKind) -> Option<Node<'_>> {
    node.ancestors().find(|a| a.is(kind))
}

/// `AbstractTypeDeclaration.getBodyDeclarationsProperty()` /
/// `AnonymousClassDeclaration.BODY_DECLARATIONS_PROPERTY`.
pub const BODY_DECLARATIONS: &str = "bodyDeclarations";

/// `ASTNode.subtreeMatch(new ASTMatcher(), other)`: structural equality.
pub fn subtree_match(a: Node<'_>, b: Node<'_>) -> bool {
    if a.kind() != b.kind() {
        return false;
    }
    let (pa, pb) = (a.props(), b.props());
    if pa.len() != pb.len() {
        return false;
    }
    for ((na, va), (nb, vb)) in pa.iter().zip(pb.iter()) {
        if na != nb {
            return false;
        }
        use super::PropValue::*;
        let ok = match (va, vb) {
            (Child(None), Child(None)) => true,
            (Child(Some(x)), Child(Some(y))) => subtree_match(a.ast.node(*x), b.ast.node(*y)),
            (List(x), List(y)) => x.len() == y.len() && x.iter().zip(y.iter()).all(|(p, q)| subtree_match(a.ast.node(*p), b.ast.node(*q))),
            (Simple(x), Simple(y)) => x == y,
            _ => false,
        };
        if !ok {
            return false;
        }
    }
    true
}

/// `ASTResolving.getParameterTypeBinding(methodBinding, argumentIndex)`.
fn parameter_type_binding<'a>(method: BindingRef<'a>, index: usize) -> Option<BindingRef<'a>> {
    let parameters = method.parameter_types();
    if method.is_varargs() && index + 1 >= parameters.len() {
        return parameters.last().and_then(|p| p.element_type());
    }
    parameters.get(index).copied()
}

/// `ASTNodes.getTargetType(expression)`: the type the context expects of the expression.
pub fn target_type<'a>(expression: Node<'a>) -> Option<BindingRef<'a>> {
    let parent = expression.parent()?;
    let location = expression.location()?;
    let ast = expression.ast;
    match (parent.kind(), location) {
        (NodeKind::VariableDeclarationFragment | NodeKind::SingleVariableDeclaration, "initializer") => parent.child("name")?.type_binding(),
        (NodeKind::Assignment, "rightHandSide") => parent.child("leftHandSide")?.type_binding(),
        (NodeKind::ReturnStatement, "expression") => {
            // `getTargetTypeForReturnStmt`: the enclosing lambda's or method's return type.
            let enclosing = parent.ancestors().find(|a| matches!(a.kind(), NodeKind::LambdaExpression | NodeKind::MethodDeclaration))?;
            if enclosing.is(NodeKind::LambdaExpression) {
                enclosing.method_binding()?.return_type()
            } else {
                enclosing.binding()?.return_type()
            }
        }
        (NodeKind::ArrayAccess, "index") => ast.type_by_name("int"),
        (NodeKind::ConditionalExpression, "expression") | (NodeKind::IfStatement | NodeKind::WhileStatement | NodeKind::DoStatement, "expression") => ast.type_by_name("boolean"),
        (NodeKind::MethodInvocation | NodeKind::SuperMethodInvocation, "arguments") => {
            let method = parent.method_binding()?;
            parameter_type_binding(method, parent.list("arguments").iter().position(|a| *a == expression)?)
        }
        (NodeKind::ConstructorInvocation | NodeKind::SuperConstructorInvocation | NodeKind::ClassInstanceCreation | NodeKind::EnumConstantDeclaration, "arguments") => {
            let constructor = parent.method_binding()?;
            parameter_type_binding(constructor, parent.list("arguments").iter().position(|a| *a == expression)?)
        }
        (NodeKind::LambdaExpression, "body") => parent.method_binding()?.return_type(),
        (NodeKind::ConditionalExpression, "thenExpression" | "elseExpression") => target_type(parent),
        (NodeKind::CastExpression, "expression") => parent.child("type")?.binding(),
        (NodeKind::ParenthesizedExpression, "expression") => target_type(parent),
        _ => None,
    }
}
