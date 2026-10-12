//! The `ASTNodes` helpers that the modern clean ups share
//! (`org.eclipse.jdt.internal.corext.dom.ASTNodes`).

use crate::semantic_ast::resolve::unparenthesed_expression;
use crate::semantic_ast::{BindingRef, Node, NodeKind};

/// `ASTNodes.asList(statement)`.
pub fn as_list<'a>(statement: Option<Node<'a>>) -> Vec<Node<'a>> {
    match statement {
        None => Vec::new(),
        Some(s) if s.is(NodeKind::Block) => s.list("statements"),
        Some(s) => vec![s],
    }
}

/// `ASTNodes.as(statement, X.class)` for a statement kind.
pub fn as_statement<'a>(statement: Option<Node<'a>>, kind: NodeKind) -> Option<Node<'a>> {
    let statements = as_list(statement);
    match statements.as_slice() {
        [one] if one.is(kind) => Some(*one),
        _ => None,
    }
}

/// `ASTNodes.as(expression, X.class)`: looks through parentheses.
pub fn as_expression<'a>(expression: Option<Node<'a>>, kind: NodeKind) -> Option<Node<'a>> {
    let expression = expression?;
    if expression.is(kind) {
        Some(expression)
    } else if expression.is(NodeKind::ParenthesizedExpression) {
        as_expression(Some(unparenthesed_expression(expression)), kind)
    } else {
        None
    }
}

/// `ASTNodes.asExpression(statement, X.class)`.
pub fn as_statement_expression<'a>(statement: Option<Node<'a>>, kind: NodeKind) -> Option<Node<'a>> {
    let es = as_statement(statement, NodeKind::ExpressionStatement)?;
    as_expression(es.child("expression"), kind)
}

/// `ASTNodes.getUniqueFragment(statement)`.
pub fn unique_fragment<'a>(statement: Option<Node<'a>>) -> Option<Node<'a>> {
    let declaration = as_statement(statement, NodeKind::VariableDeclarationStatement)?;
    match declaration.list("fragments").as_slice() {
        [one] => Some(*one),
        _ => None,
    }
}

/// `statementAtLevel`: skips enclosing labels.
fn statement_at_level(statement: Node<'_>) -> Node<'_> {
    let mut at_level = statement;
    while let Some(parent) = at_level.parent().filter(|p| p.is(NodeKind::LabeledStatement)) {
        at_level = parent;
    }
    at_level
}

/// `ASTNodes.canHaveSiblings(statement)`.
pub fn can_have_siblings(statement: Node<'_>) -> bool {
    let at_level = statement_at_level(statement);
    match at_level.parent() {
        Some(parent) => parent.is(NodeKind::Block) || (parent.is(NodeKind::SwitchStatement) && at_level.location_is("statements")),
        None => false,
    }
}

/// `ASTNodes.getSiblings`: the statements around `statement` in its block.
fn siblings<'a>(statement: Node<'a>, forward: bool) -> Vec<Node<'a>> {
    let at_level = statement_at_level(statement);
    if !can_have_siblings(at_level) {
        return Vec::new();
    }
    let parent = at_level.parent().expect("parent");
    let statements = parent.list("statements");
    let Some(index) = statements.iter().position(|s| *s == at_level) else { return Vec::new() };
    if forward {
        statements[index + 1..].to_vec()
    } else {
        statements[..index].to_vec()
    }
}

/// `ASTNodes.getNextSibling(statement)`.
pub fn next_sibling<'a>(statement: Node<'a>) -> Option<Node<'a>> {
    siblings(statement, true).first().copied()
}

/// `ASTNodes.getNextSiblings(statement)`.
pub fn next_siblings<'a>(statement: Node<'a>) -> Vec<Node<'a>> {
    siblings(statement, true)
}

/// `ASTNodes.getPreviousSibling(statement)`.
pub fn previous_sibling<'a>(statement: Node<'a>) -> Option<Node<'a>> {
    siblings(statement, false).last().copied()
}

/// `ASTNodes.fallsThrough(statement)`.
pub fn falls_through(statement: Option<Node<'_>>) -> bool {
    let statements = as_list(statement);
    let Some(last) = statements.last() else { return false };
    match last.kind() {
        NodeKind::ReturnStatement | NodeKind::ThrowStatement | NodeKind::BreakStatement | NodeKind::ContinueStatement => true,
        NodeKind::Block => falls_through(Some(*last)),
        NodeKind::IfStatement => falls_through(last.child("thenStatement")) && falls_through(last.child("elseStatement")),
        NodeKind::TryStatement => {
            if !falls_through(last.child("body")) || last.child("finally").is_some_and(|f| falls_through(Some(f))) {
                return false;
            }
            last.list("catchClauses").iter().all(|c| falls_through(c.child("body")))
        }
        _ => false,
    }
}

fn type_name_is(binding: Option<BindingRef<'_>>, names: &[&str]) -> bool {
    binding.is_some_and(|b| {
        let qualified = b.qualified_name();
        names.contains(&qualified) || names.contains(&b.name())
    })
}

/// `ASTNodes.isPassive(node)`: the node changes nothing.
pub fn is_passive(node: Node<'_>) -> bool {
    // ExprActivity.PASSIVE_WITHOUT_FALLING_THROUGH or PASSIVE: neither CAN_BE_ACTIVE nor ACTIVE.
    for n in std::iter::once(node).chain(node.descendants().skip(1)) {
        match n.kind() {
            NodeKind::Assignment
            | NodeKind::PostfixExpression
            | NodeKind::SuperMethodInvocation
            | NodeKind::MethodInvocation
            | NodeKind::ClassInstanceCreation
            | NodeKind::ThrowStatement => return false,
            NodeKind::PrefixExpression => {
                if matches!(n.simple("operator"), Some("++") | Some("--")) {
                    return false;
                }
            }
            NodeKind::InfixExpression => {
                if n.simple("operator") == Some("+") && type_name_is(n.type_binding(), &["java.lang.String"]) {
                    let may_call_active_to_string = |e: Node<'_>| {
                        !type_name_is(
                            e.type_binding(),
                            &[
                                "java.lang.String",
                                "boolean",
                                "int",
                                "long",
                                "double",
                                "float",
                                "short",
                                "char",
                                "java.lang.Boolean",
                                "java.lang.Integer",
                                "java.lang.Long",
                                "java.lang.Double",
                                "java.lang.Float",
                                "java.lang.Short",
                                "java.lang.Character",
                            ],
                        ) && !matches!(e.kind(), NodeKind::PrefixExpression | NodeKind::InfixExpression | NodeKind::PostfixExpression)
                    };
                    let operands = n.child("leftOperand").into_iter().chain(n.child("rightOperand")).chain(n.list("extendedOperands"));
                    if operands.into_iter().any(may_call_active_to_string) {
                        return false;
                    }
                }
            }
            _ => {}
        }
    }
    true
}

/// `varBinding(node)` of `ASTNodes.areVariableBindingsEqual`.
fn variable_binding<'a>(node: Node<'a>) -> Option<BindingRef<'a>> {
    match node.kind() {
        NodeKind::ThisExpression => node.type_binding(),
        NodeKind::FieldAccess | NodeKind::SuperFieldAccess => node.binding().or_else(|| node.child("name").and_then(|n| n.binding())),
        NodeKind::QualifiedName | NodeKind::SimpleName => node.binding(),
        NodeKind::SingleVariableDeclaration | NodeKind::VariableDeclarationFragment => node.binding(),
        _ => None,
    }
}

fn same_binding(a: Node<'_>, b: Node<'_>) -> bool {
    match (variable_binding(a), variable_binding(b)) {
        (Some(x), Some(y)) => x.key() == y.key(),
        _ => false,
    }
}

/// `ASTNodes.isSameVariable(node1, node2)`.
pub fn is_same_variable(a: Node<'_>, b: Node<'_>) -> bool {
    let a = unparenthesed_expression(a);
    let b = unparenthesed_expression(b);
    match a.kind() {
        NodeKind::ThisExpression => return b.is(NodeKind::ThisExpression),
        NodeKind::SimpleName => match b.kind() {
            NodeKind::QualifiedName => return false,
            NodeKind::FieldAccess => return as_expression(b.child("expression"), NodeKind::ThisExpression).is_some() && same_binding(b, a),
            _ => {}
        },
        NodeKind::QualifiedName => match b.kind() {
            NodeKind::SimpleName => return false,
            NodeKind::QualifiedName => {
                return same_binding(a, b)
                    && matches!((a.child("qualifier"), b.child("qualifier")), (Some(x), Some(y)) if is_same_variable(x, y));
            }
            NodeKind::FieldAccess => {
                return same_binding(a, b) && matches!((b.child("expression"), a.child("qualifier")), (Some(x), Some(y)) if is_same_variable(x, y));
            }
            _ => {}
        },
        NodeKind::FieldAccess => match b.kind() {
            NodeKind::SimpleName => return as_expression(a.child("expression"), NodeKind::ThisExpression).is_some() && same_binding(a, b),
            NodeKind::QualifiedName => {
                return same_binding(b, a) && matches!((a.child("expression"), b.child("qualifier")), (Some(x), Some(y)) if is_same_variable(x, y));
            }
            NodeKind::FieldAccess => {
                return same_binding(a, b) && matches!((a.child("expression"), b.child("expression")), (Some(x), Some(y)) if is_same_variable(x, y));
            }
            _ => {}
        },
        _ => {}
    }
    same_binding(a, b)
}

/// `ASTNodes.getNullCheckedExpression(expression)`.
pub fn null_checked_expression<'a>(expression: Node<'a>) -> Option<Node<'a>> {
    let infix = as_expression(Some(expression), NodeKind::InfixExpression)?;
    if !infix.list("extendedOperands").is_empty() || infix.simple("operator") != Some("!=") {
        return None;
    }
    let left = infix.child("leftOperand")?;
    let right = infix.child("rightOperand")?;
    if as_expression(Some(right), NodeKind::NullLiteral).is_some() {
        Some(left)
    } else if as_expression(Some(left), NodeKind::NullLiteral).is_some() {
        Some(right)
    } else {
        None
    }
}

/// `ASTNodes.findImplementedType(type, qualifiedName)`.
pub fn find_implemented_type<'a>(binding: BindingRef<'a>, qualified: &str) -> Option<BindingRef<'a>> {
    if qualified == binding.qualified_name() || binding.erasure().is_some_and(|e| e.qualified_name() == qualified) {
        return Some(binding);
    }
    fn search<'a>(binding: BindingRef<'a>, qualified: &str) -> Option<BindingRef<'a>> {
        if let Some(superclass) = binding.superclass() {
            if superclass.erasure().unwrap_or(superclass).qualified_name() == qualified {
                return Some(superclass);
            }
            if let Some(found) = search(superclass, qualified) {
                return Some(found);
            }
        }
        for interface in binding.interfaces() {
            if interface.erasure().unwrap_or(interface).qualified_name() == qualified {
                return Some(interface);
            }
            if let Some(found) = search(interface, qualified) {
                return Some(found);
            }
        }
        None
    }
    search(binding, qualified)
}

/// `ASTNodes.usesGivenSignature(invocation, type, name)` for a method without parameters.
pub fn uses_given_signature(invocation: Node<'_>, qualified_type: &str, method_name: &str) -> bool {
    let Some(method) = invocation.method_binding() else { return false };
    if method.name() != method_name || !method.parameter_types().is_empty() {
        return false;
    }
    let declaring = method.declaring_class();
    if declaring.is_some_and(|d| find_implemented_type(d, qualified_type).is_some()) {
        return true;
    }
    match method.method_declaration() {
        Some(declaration) if declaration != method => declaration.declaring_class().is_some_and(|d| find_implemented_type(d, qualified_type).is_some()),
        _ => false,
    }
}

/// `VarDefinitionsUsesVisitor`: `(writes, reads)` of the local variable `binding` in `scope`.
pub fn var_definitions_uses<'a>(binding: BindingRef<'_>, scope: Node<'a>, include_inner_scopes: bool) -> (Vec<Node<'a>>, Vec<Node<'a>>) {
    let mut writes = Vec::new();
    let mut reads = Vec::new();
    fn visit<'a>(
        node: Node<'a>,
        scope: Node<'a>,
        binding: BindingRef<'_>,
        include_inner_scopes: bool,
        writes: &mut Vec<Node<'a>>,
        reads: &mut Vec<Node<'a>>,
    ) {
        if node.is(NodeKind::Block) && node != scope && !include_inner_scopes {
            return;
        }
        if node.is(NodeKind::SimpleName) && !binding.is_field() && node.binding().is_some_and(|b| b.key() == binding.key()) {
            let parent = node.parent().expect("parent");
            match parent.kind() {
                NodeKind::Assignment => {
                    if node.location_is("leftHandSide") {
                        writes.push(node);
                        if parent.simple("operator") != Some("=") {
                            reads.push(node);
                        }
                    } else {
                        reads.push(node);
                    }
                }
                NodeKind::VariableDeclarationFragment => {
                    if node.location_is("name") {
                        writes.push(node);
                    } else {
                        reads.push(node);
                    }
                }
                NodeKind::SingleVariableDeclaration => {
                    if node.location_is("name") {
                        writes.push(node);
                    } else {
                        reads.push(node);
                    }
                }
                _ => reads.push(node),
            }
        }
        for child in node.children() {
            visit(child, scope, binding, include_inner_scopes, writes, reads);
        }
    }
    visit(scope, scope, binding, include_inner_scopes, &mut writes, &mut reads);
    (writes, reads)
}

/// `JavaModelUtil.is<N>OrHigher(project)`.
pub fn compliance_at_least(options: &std::collections::BTreeMap<String, String>, version: &str) -> bool {
    let compliance = options.get("org.eclipse.jdt.core.compiler.compliance").map(String::as_str).unwrap_or("1.8");
    crate::project::compare_java_versions(compliance, version) != std::cmp::Ordering::Less
}
