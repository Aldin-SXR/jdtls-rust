//! `org.eclipse.jdt.internal.corext.dom.ASTSemanticMatcher` (an `ASTMatcher` that also
//! accepts commutative operands, negated conditions, swapped `if`/`else` branches,
//! `i++` against `i += 1`, a single statement against a block holding only it, and
//! numeric literals of equal value) and the `ASTNodes` helpers its users need.

use crate::features::cleanup_modern::dom::{as_expression, as_list, is_same_variable};
use crate::semantic_ast::resolve::unparenthesed_expression;
use crate::semantic_ast::{Node, NodeKind, PropValue};

/// `ASTSemanticMatcher.INSTANCE` is `Matcher::default()`; the matcher of
/// `RedundantFallingThroughBlockEndCleanUp` resolves simple names to variables.
#[derive(Clone, Copy, Default)]
pub(super) struct Matcher {
    pub bind_variables: bool,
}

fn operator<'a>(node: Node<'a>) -> &'a str {
    node.simple("operator").unwrap_or("")
}

fn unbracket<'a>(node: Node<'a>) -> Node<'a> {
    if node.is(NodeKind::ParenthesizedExpression) {
        node.child("expression").unwrap_or(node)
    } else {
        node
    }
}

fn type_name_of(node: Node<'_>) -> Option<String> {
    node.type_binding().map(|t| t.erasure().unwrap_or(t).qualified_name().to_owned())
}

/// `ASTNodes.hasType(expression, names)`.
pub(super) fn has_type(node: Option<Node<'_>>, names: &[&str]) -> bool {
    node.and_then(type_name_of).is_some_and(|name| names.contains(&name.as_str()))
}

const NUMERIC_TYPES: &[&str] = &[
    "short", "int", "long", "float", "double", "java.lang.Short", "java.lang.Integer", "java.lang.Long", "java.lang.Float", "java.lang.Double",
];

/// `ASTNodes.allOperands(infix)`: nested infixes of the same operator are flattened.
pub(super) fn all_operands<'a>(node: Node<'a>) -> Vec<Node<'a>> {
    let mut operands: Vec<Node<'a>> = Vec::new();
    operands.extend(node.child("leftOperand"));
    operands.extend(node.child("rightOperand"));
    operands.extend(node.list("extendedOperands"));
    let mut optimized = Vec::new();
    for expression in operands {
        if expression.is(NodeKind::InfixExpression) && operator(expression) == operator(node) {
            optimized.extend(all_operands(expression));
        } else {
            optimized.push(expression);
        }
    }
    optimized
}

/// `ASTNodes.isHardCoded(expression)`.
pub(super) fn is_hard_coded(expression: Option<Node<'_>>) -> bool {
    let Some(expression) = expression else { return false };
    match expression.kind() {
        NodeKind::BooleanLiteral | NodeKind::CharacterLiteral | NodeKind::NumberLiteral | NodeKind::StringLiteral | NodeKind::NullLiteral => true,
        NodeKind::InfixExpression => all_operands(expression).into_iter().all(|o| is_hard_coded(Some(o))),
        NodeKind::PrefixExpression | NodeKind::PostfixExpression => is_hard_coded(expression.child("operand")),
        NodeKind::CastExpression | NodeKind::ParenthesizedExpression => is_hard_coded(expression.child("expression")),
        // The upstream method also looks at constant `final` fields.
        NodeKind::SimpleName | NodeKind::QualifiedName | NodeKind::FieldAccess => {
            expression.binding().is_some_and(|b| b.is_variable() && b.is_field() && b.constant_value().is_some() && b.modifiers() & crate::semantic_ast::modifier::FINAL != 0)
        }
        _ => false,
    }
}

/// `ASTNodes.isPassiveWithoutFallingThrough(node)`: nothing is changed and nothing can throw.
pub(super) fn is_passive_without_falling_through(node: Node<'_>) -> bool {
    if !crate::features::cleanup_modern::dom::is_passive(node) {
        return false;
    }
    for n in std::iter::once(node).chain(node.descendants().skip(1)) {
        match n.kind() {
            NodeKind::CastExpression | NodeKind::ArrayAccess | NodeKind::FieldAccess => return false,
            NodeKind::QualifiedName => {
                // A qualifier that is a package or a type does not dereference anything.
                let qualifier_is_type = n.child("qualifier").and_then(|q| q.binding()).is_some_and(|b| !b.is_variable() && !b.is_method());
                if !qualifier_is_type {
                    return false;
                }
            }
            NodeKind::PrefixExpression => {
                if has_type(n.child("operand"), &["java.lang.Object"]) {
                    return false;
                }
            }
            NodeKind::InfixExpression => {
                if operator(n) == "/" || all_operands(n).into_iter().any(|o| has_type(Some(o), &["java.lang.Object"])) {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

/// `ASTNodes.isExceptionExpected(node)`: an enclosing `try` catches a checked exception.
pub(super) fn is_exception_expected(node: Node<'_>) -> bool {
    fn enclosing<'a>(from: Node<'a>) -> Option<Node<'a>> {
        from.ancestors().find(|a| a.is(NodeKind::TryStatement) || a.kind().is_body_declaration())
    }
    let mut parent = enclosing(node);
    while let Some(try_statement) = parent.filter(|p| p.is(NodeKind::TryStatement)) {
        for catch in try_statement.list("catchClauses") {
            let Some(exception_type) = catch.child("exception").and_then(|e| e.child("type")) else { continue };
            let binding = exception_type.type_binding();
            let runtime = binding.is_some_and(|b| crate::features::cleanup_modern::dom::find_implemented_type(b, "java.lang.RuntimeException").is_some());
            if !runtime {
                return true;
            }
        }
        parent = enclosing(try_statement);
    }
    false
}

/// `ASTNodes.getIntegerLiteral(expression)`: the integral value of a constant expression.
pub(super) fn integer_literal(node: Node<'_>) -> Option<i64> {
    let node = unparenthesed_expression(node);
    match node.kind() {
        NodeKind::NumberLiteral => parse_integer(node.simple("token")?),
        NodeKind::PrefixExpression => {
            let operand = integer_literal(node.child("operand")?)?;
            match operator(node) {
                "-" => Some(operand.wrapping_neg()),
                "+" => Some(operand),
                "~" => Some(!operand),
                _ => None,
            }
        }
        NodeKind::InfixExpression => {
            if !node.is_constant_expression() {
                return None;
            }
            let operands = all_operands(node);
            let mut values = operands.into_iter().map(integer_literal);
            let mut value = values.next()??;
            for next in values {
                let next = next?;
                value = match operator(node) {
                    "+" => value.wrapping_add(next),
                    "-" => value.wrapping_sub(next),
                    "*" => value.wrapping_mul(next),
                    "/" if next != 0 => value.wrapping_div(next),
                    "%" if next != 0 => value.wrapping_rem(next),
                    "&" => value & next,
                    "|" => value | next,
                    "^" => value ^ next,
                    "<<" => value.wrapping_shl(next as u32),
                    ">>" => value.wrapping_shr(next as u32),
                    _ => return None,
                };
            }
            Some(value)
        }
        NodeKind::SimpleName | NodeKind::QualifiedName => {
            let binding = node.binding()?;
            if !binding.is_variable() {
                return None;
            }
            parse_integer(binding.constant_value()?)
        }
        _ => None,
    }
}

fn parse_integer(token: &str) -> Option<i64> {
    let token: String = token.chars().filter(|c| *c != '_').collect();
    let token = token.trim_end_matches(['l', 'L']);
    if let Some(hex) = token.strip_prefix("0x").or_else(|| token.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok().map(|v| v as i64)
    } else if let Some(binary) = token.strip_prefix("0b").or_else(|| token.strip_prefix("0B")) {
        u64::from_str_radix(binary, 2).ok().map(|v| v as i64)
    } else if token.len() > 1 && token.starts_with('0') && token.chars().all(|c| c.is_ascii_digit()) {
        u64::from_str_radix(&token[1..], 8).ok().map(|v| v as i64)
    } else {
        token.parse::<i64>().ok()
    }
}

/// `ASTNodes.getBooleanLiteral(node)`.
pub(super) fn boolean_literal(node: Node<'_>) -> Option<bool> {
    if !node.kind().is_expression() {
        return None;
    }
    if let Some(literal) = as_expression(Some(node), NodeKind::BooleanLiteral) {
        return Some(literal.flag("booleanValue"));
    }
    let name = as_expression(Some(node), NodeKind::QualifiedName)?;
    if !has_type(Some(name), &["java.lang.Boolean"]) {
        return None;
    }
    let qualifier = name.child("qualifier")?.source_text();
    if !(qualifier == "Boolean" || qualifier == "java.lang.Boolean") {
        return None;
    }
    match name.child("name")?.identifier().as_str() {
        "TRUE" => Some(true),
        "FALSE" => Some(false),
        _ => None,
    }
}

fn negated_infix_operator(operator: &str) -> Option<&'static str> {
    Some(match operator {
        "<" => ">=",
        "<=" => ">",
        ">" => "<=",
        ">=" => "<",
        "==" => "!=",
        "!=" => "==",
        "&&" => "||",
        "||" => "&&",
        _ => return None,
    })
}

fn mirror_operator(operator: &str) -> Option<&'static str> {
    Some(match operator {
        "==" => "==",
        "!=" => "!=",
        "&&" => "&&",
        "||" => "||",
        "&" => "&",
        "|" => "|",
        "^" => "^",
        "+" => "+",
        "*" => "*",
        ">" => "<",
        "<" => ">",
        "<=" => ">=",
        ">=" => "<=",
        _ => return None,
    })
}

fn assign_to_infix(operator: &str) -> Option<&'static str> {
    Some(match operator {
        "+=" => "+",
        "-=" => "-",
        "*=" => "*",
        "/=" => "/",
        "&=" => "&",
        "|=" => "|",
        "^=" => "^",
        "%=" => "%",
        "<<=" => "<<",
        ">>=" => ">>",
        ">>>=" => ">>>",
        _ => return None,
    })
}

fn is_statement_parent(node: Node<'_>) -> bool {
    node.parent().is_some_and(|p| p.kind().is_statement())
}

fn is_one_literal(node: Node<'_>) -> bool {
    integer_literal(node) == Some(1)
}

impl Matcher {
    /// `ASTMatcher.safeSubtreeMatch(a, b)` with this matcher's overrides.
    pub fn matches(&self, a: Node<'_>, b: Node<'_>) -> bool {
        match a.kind() {
            NodeKind::NumberLiteral => self.match_number(a, unbracket(b)),
            NodeKind::InfixExpression => self.match_infix(a, b),
            NodeKind::ParenthesizedExpression => {
                let Some(inner) = a.child("expression") else { return false };
                self.matches(inner, unbracket(b))
            }
            NodeKind::PrefixExpression => self.match_prefix(a, b),
            NodeKind::PostfixExpression => self.match_postfix(a, b),
            NodeKind::Assignment => self.match_assignment(a, b),
            NodeKind::ConditionalExpression => self.match_conditional(a, b),
            NodeKind::IfStatement => self.match_if(a, b),
            NodeKind::Block => {
                let other = unbracket(b);
                if is_plain_statement(other) {
                    self.match_block(a, other)
                } else {
                    self.structural(a, other)
                }
            }
            kind if is_plain_kind(kind) => {
                let other = unbracket(b);
                if other.is(NodeKind::Block) {
                    self.match_block(other, a)
                } else {
                    self.structural(a, other)
                }
            }
            NodeKind::SimpleName if self.bind_variables => {
                let other = unbracket(b);
                if !other.is(NodeKind::SimpleName) {
                    return false;
                }
                let (Some(x), Some(y)) = (a.binding(), other.binding()) else { return false };
                (!x.is_variable() && !y.is_variable() || is_same_variable(a, other)) && self.structural(a, other)
            }
            _ => self.structural(a, b),
        }
    }

    /// `ASTMatcher.match(X, Object)`: same kind, same simple properties, children matched.
    fn structural(&self, a: Node<'_>, b: Node<'_>) -> bool {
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
            let ok = match (va, vb) {
                (PropValue::Child(None), PropValue::Child(None)) => true,
                (PropValue::Child(Some(x)), PropValue::Child(Some(y))) => self.matches(a.ast.node(*x), b.ast.node(*y)),
                (PropValue::List(x), PropValue::List(y)) => {
                    x.len() == y.len() && x.iter().zip(y.iter()).all(|(p, q)| self.matches(a.ast.node(*p), b.ast.node(*q)))
                }
                (PropValue::Simple(x), PropValue::Simple(y)) => x == y,
                _ => false,
            };
            if !ok {
                return false;
            }
        }
        true
    }

    /// `ASTNodes.match(matcher, referenceStatements, comparedStatements)`.
    pub fn match_lists(&self, reference: &[Node<'_>], compared: &[Node<'_>]) -> bool {
        reference.len() == compared.len() && reference.iter().zip(compared).all(|(a, b)| self.matches(*a, *b))
    }

    /// `match(NumberLiteral node, Object other)`.
    fn match_number(&self, node: Node<'_>, other: Node<'_>) -> bool {
        if self.structural(node, other) {
            return true;
        }
        if !other.kind().is_expression() {
            return false;
        }
        let (Some(t1), Some(t2)) = (node.type_binding(), other.type_binding()) else { return false };
        t1.key() == t2.key() && integer_literal(node).is_some() && integer_literal(node) == integer_literal(other)
    }

    fn match_infix(&self, node: Node<'_>, other: Node<'_>) -> bool {
        let other = unbracket(other);
        if other.is(NodeKind::NumberLiteral) {
            return self.match_number(other, node);
        }
        if other.is(NodeKind::PrefixExpression) && operator(other) == "!" {
            if let Some(operand) = other.child("operand") {
                return self.match_negative(node, operand);
            }
        }
        if other.is(NodeKind::InfixExpression) {
            let numeric = has_type(node.child("leftOperand"), NUMERIC_TYPES) && has_type(node.child("rightOperand"), NUMERIC_TYPES);
            if operator(other) != "+" || numeric {
                let (Some(left), Some(right), Some(other_left), Some(other_right)) =
                    (node.child("leftOperand"), node.child("rightOperand"), other.child("leftOperand"), other.child("rightOperand"))
                else {
                    return self.structural(node, other);
                };
                if node.list("extendedOperands").is_empty()
                    && other.list("extendedOperands").is_empty()
                    && mirror_operator(operator(other)) == Some(operator(node))
                    && is_passive_without_falling_through(left)
                    && is_passive_without_falling_through(right)
                    && self.matches(left, other_right)
                    && self.matches(right, other_left)
                {
                    return true;
                }
                if operator(node) == operator(other)
                    && matches!(operator(other), "+" | "*" | "&" | "&&" | "|" | "||" | "^")
                    && self.is_operands_matching(node, other, true)
                {
                    return true;
                }
            }
        }
        self.structural(node, other)
    }

    fn match_prefix(&self, node: Node<'_>, other: Node<'_>) -> bool {
        let other = unbracket(other);
        if other.is(NodeKind::NumberLiteral) {
            return self.match_number(other, node);
        }
        if !other.is(NodeKind::PrefixExpression) && operator(node) == "!" {
            if let Some(operand) = node.child("operand") {
                return self.match_negative(operand, other);
            }
        }
        if is_statement_parent(node) {
            if other.is(NodeKind::Assignment) {
                return self.match_prefix_assignment(node, other);
            }
            if other.is(NodeKind::PostfixExpression) {
                return self.match_prefix_postfix(node, other);
            }
        }
        self.structural(node, other)
    }

    fn match_postfix(&self, node: Node<'_>, other: Node<'_>) -> bool {
        let other = unbracket(other);
        if other.is(NodeKind::NumberLiteral) {
            return self.match_number(other, node);
        }
        if is_statement_parent(node) {
            if other.is(NodeKind::Assignment) {
                return self.match_postfix_assignment(node, other);
            }
            if other.is(NodeKind::PrefixExpression) {
                return self.match_prefix_postfix(other, node);
            }
        }
        self.structural(node, other)
    }

    fn match_assignment(&self, node: Node<'_>, other: Node<'_>) -> bool {
        let other = unbracket(other);
        if other.is(NodeKind::PrefixExpression) && is_statement_parent(other) {
            return self.match_prefix_assignment(other, node);
        }
        if other.is(NodeKind::PostfixExpression) && is_statement_parent(other) {
            return self.match_postfix_assignment(other, node);
        }
        if other.is(NodeKind::Assignment) {
            return self.match_assignment_with_and_without_equal(node, other)
                || self.match_assignment_with_and_without_equal(other, node)
                || self.structural(node, other);
        }
        self.structural(node, other)
    }

    fn match_assignment_with_and_without_equal(&self, node: Node<'_>, assignment: Node<'_>) -> bool {
        if operator(node) != "=" {
            return false;
        }
        let Some(infix) = node.child("rightHandSide").filter(|r| r.is(NodeKind::InfixExpression)) else { return false };
        if !infix.list("extendedOperands").is_empty() {
            return false;
        }
        if assign_to_infix(operator(assignment)) != Some(operator(infix)) {
            return false;
        }
        let (Some(lhs), Some(other_lhs), Some(left), Some(right), Some(other_rhs)) = (
            node.child("leftHandSide"),
            assignment.child("leftHandSide"),
            infix.child("leftOperand"),
            infix.child("rightOperand"),
            assignment.child("rightHandSide"),
        ) else {
            return false;
        };
        self.matches(lhs, other_lhs) && self.matches(left, other_lhs) && self.matches(right, other_rhs)
    }

    fn match_prefix_postfix(&self, prefix: Node<'_>, postfix: Node<'_>) -> bool {
        operator(prefix) == operator(postfix)
            && matches!((prefix.child("operand"), postfix.child("operand")), (Some(a), Some(b)) if self.matches(a, b))
    }

    fn match_prefix_assignment(&self, prefix: Node<'_>, assignment: Node<'_>) -> bool {
        let Some(operand) = prefix.child("operand") else { return false };
        self.match_increment(assignment, operand, operator(prefix))
    }

    fn match_postfix_assignment(&self, postfix: Node<'_>, assignment: Node<'_>) -> bool {
        let Some(operand) = postfix.child("operand") else { return false };
        self.match_increment(assignment, operand, operator(postfix))
    }

    /// `match0(assignment, operand, infixAssociatedOperator, assignmentAssociatedOperator)`.
    fn match_increment(&self, assignment: Node<'_>, operand: Node<'_>, increment: &str) -> bool {
        let (infix_operator, assign_operator) = match increment {
            "++" => ("+", "+="),
            "--" => ("-", "-="),
            _ => return false,
        };
        let infix = assignment.child("rightHandSide").filter(|r| r.is(NodeKind::InfixExpression));
        if operator(assignment) == "=" && infix.is_some() {
            let infix = infix.expect("infix");
            if infix.list("extendedOperands").is_empty() && operator(infix) == infix_operator {
                let (Some(left), Some(right), Some(lhs)) = (infix.child("leftOperand"), infix.child("rightOperand"), assignment.child("leftHandSide")) else {
                    return false;
                };
                if is_one_literal(right) {
                    return self.matches(operand, lhs) && self.matches(operand, left);
                }
                if operator(infix) == "+" && is_one_literal(left) {
                    return self.matches(operand, lhs) && self.matches(operand, right);
                }
            }
        } else if matches!(operator(assignment), "+=" | "-=") && operator(assignment) == assign_operator && is_one_literal(assignment) {
            // Upstream passes the whole assignment to `isOneLiteral`, which is never an integer.
            return assignment.child("leftHandSide").is_some_and(|lhs| self.matches(operand, lhs));
        }
        false
    }

    fn match_conditional(&self, node: Node<'_>, other: Node<'_>) -> bool {
        let other = unbracket(other);
        if self.structural(node, other) {
            return true;
        }
        if other.is(NodeKind::ConditionalExpression) {
            if let (Some(_), Some(_)) = (node.child("elseExpression"), other.child("elseExpression")) {
                let (Some(c1), Some(t1), Some(e1)) = (node.child("expression"), node.child("thenExpression"), node.child("elseExpression")) else { return false };
                let (Some(c2), Some(t2), Some(e2)) = (other.child("expression"), other.child("thenExpression"), other.child("elseExpression")) else { return false };
                return self.match_negative(c1, c2) && self.matches(t1, e2) && self.matches(e1, t2);
            }
        }
        false
    }

    fn match_if(&self, node: Node<'_>, other: Node<'_>) -> bool {
        let other = unbracket(other);
        if other.is(NodeKind::Block) {
            return self.match_block(other, node);
        }
        if self.structural(node, other) {
            return true;
        }
        if other.is(NodeKind::IfStatement) {
            if let (Some(else1), Some(else2)) = (node.child("elseStatement"), other.child("elseStatement")) {
                let (Some(c1), Some(t1)) = (node.child("expression"), node.child("thenStatement")) else { return false };
                let (Some(c2), Some(t2)) = (other.child("expression"), other.child("thenStatement")) else { return false };
                return self.match_negative(c1, c2) && self.matches(t1, else2) && self.matches(else1, t2);
            }
        }
        false
    }

    /// `match0(Block node, Statement other)`.
    fn match_block(&self, block: Node<'_>, other: Node<'_>) -> bool {
        let in_statement = block
            .parent()
            .is_some_and(|p| matches!(p.kind(), NodeKind::IfStatement | NodeKind::ForStatement | NodeKind::EnhancedForStatement | NodeKind::WhileStatement | NodeKind::DoStatement));
        let statements = block.list("statements");
        if in_statement && statements.len() == 1 {
            return self.matches(statements[0], other) || self.structural(block, other);
        }
        self.structural(block, other)
    }

    /// `ASTSemanticMatcher.matchNegative(node, other)`: `other` is the negation of `node`.
    pub fn match_negative(&self, node: Node<'_>, other: Node<'_>) -> bool {
        let other = unbracket(other);
        if node.is(NodeKind::ParenthesizedExpression) {
            return node.child("expression").is_some_and(|inner| self.match_negative(inner, other));
        }
        if node.is(NodeKind::PrefixExpression) {
            if operator(node) == "!" {
                let Some(operand) = node.child("operand") else { return false };
                if other.is(NodeKind::PrefixExpression) && operator(other) == "!" {
                    return other.child("operand").is_some_and(|o| self.match_negative(operand, o));
                }
                return self.matches(operand, other);
            }
        } else if other.is(NodeKind::PrefixExpression) && operator(other) == "!" {
            return other.child("operand").is_some_and(|o| self.matches(node, o));
        }
        if let (Some(value), Some(other_value)) = (boolean_literal(node), boolean_literal(other)) {
            return value ^ other_value;
        }
        if !(node.is(NodeKind::InfixExpression) && other.is(NodeKind::InfixExpression)) {
            return false;
        }
        let (Some(left1), Some(right1), Some(left2), Some(right2)) =
            (node.child("leftOperand"), node.child("rightOperand"), other.child("leftOperand"), other.child("rightOperand"))
        else {
            return false;
        };
        let extended = !node.list("extendedOperands").is_empty() || !other.list("extendedOperands").is_empty();
        let passive = |n: Node<'_>| is_passive_without_falling_through(n);
        let (op1, op2) = (operator(node), operator(other));
        if op1 == op2 {
            if extended {
                return false;
            }
            if matches!(op1, "==" | "!=") {
                let boolean = |n: Node<'_>| has_type(Some(n), &["boolean"]);
                if !((boolean(left1) || boolean(right1)) && (boolean(left2) || boolean(right2))) {
                    return false;
                }
            }
            if !matches!(op1, "==" | "!=" | "^") {
                return false;
            }
            return self.match_one_negative_other(left1, left2, right2, right1)
                || self.match_one_negative_other(right2, right1, left1, left2)
                || passive(left1)
                    && passive(right1)
                    && passive(left2)
                    && passive(right2)
                    && (self.match_one_negative_other(left1, left2, right2, right1) || self.match_one_negative_other(right2, right1, left1, left2));
        }
        if negated_infix_operator(op1) == Some(op2) {
            if matches!(op1, "&&" | "||" | "&" | "|") {
                return self.is_operands_matching(node, other, false);
            }
            if extended {
                return false;
            }
            if matches!(op1, "==" | "!=") {
                return self.is_operands_matching(node, other, true) || self.is_operands_matching(node, other, false);
            }
            if matches!(op1, ">" | ">=" | "<" | "<=") && passive(left1) && passive(right1) && passive(left2) && passive(right2) {
                return self.matches(left1, left2) && self.matches(right1, right2);
            }
            return false;
        }
        let adjacent = matches!((op1, op2), (">", ">=") | (">=", ">") | ("<", "<=") | ("<=", "<"));
        if adjacent {
            return !extended
                && passive(left1)
                && passive(right1)
                && passive(left2)
                && passive(right2)
                && self.matches(left1, right2)
                && self.matches(right1, left2);
        }
        false
    }

    fn match_one_negative_other(&self, equal1: Node<'_>, equal2: Node<'_>, negative1: Node<'_>, negative2: Node<'_>) -> bool {
        self.matches(equal1, equal2) && self.match_negative(negative1, negative2)
    }

    fn consistent_operands<'a>(&self, infix: Node<'a>) -> Vec<Node<'a>> {
        let mut operands = all_operands(infix);
        let mut index = 0;
        while index < operands.len() && operands.len() > 1 {
            let operand = operands[index];
            let number = integer_literal(operand);
            let boolean = boolean_literal(operand);
            let remove = match operator(infix) {
                "&&" => boolean == Some(true),
                "||" => boolean == Some(false),
                "+" => number == Some(0),
                "*" => number == Some(1),
                _ => false,
            };
            if remove {
                operands.remove(index);
            } else {
                index += 1;
            }
        }
        operands
    }

    fn is_operands_matching(&self, infix1: Node<'_>, infix2: Node<'_>, equal: bool) -> bool {
        let mut operands1 = self.consistent_operands(infix1);
        let mut operands2 = self.consistent_operands(infix2);
        if operands1.len() != operands2.len() {
            return false;
        }
        let test = |a: Node<'_>, b: Node<'_>| if equal { self.matches(a, b) } else { self.match_negative(a, b) };
        if operands1.iter().zip(&operands2).all(|(a, b)| test(*a, *b)) {
            return true;
        }
        if !operands1.iter().chain(&operands2).all(|o| is_passive_without_falling_through(*o)) {
            return false;
        }
        // The operands may come in any order: pair them off.
        let mut index = 0;
        while index < operands1.len() {
            let Some(found) = operands2.iter().position(|b| test(operands1[index], *b)) else {
                index += 1;
                continue;
            };
            operands1.remove(index);
            operands2.remove(found);
        }
        operands1.is_empty() && operands2.is_empty()
    }
}

fn is_plain_kind(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::AssertStatement
            | NodeKind::BreakStatement
            | NodeKind::ConstructorInvocation
            | NodeKind::ContinueStatement
            | NodeKind::DoStatement
            | NodeKind::EmptyStatement
            | NodeKind::EnhancedForStatement
            | NodeKind::ExpressionStatement
            | NodeKind::ForStatement
            | NodeKind::LabeledStatement
            | NodeKind::ReturnStatement
            | NodeKind::SuperConstructorInvocation
            | NodeKind::SwitchStatement
            | NodeKind::SynchronizedStatement
            | NodeKind::ThrowStatement
            | NodeKind::TryStatement
            | NodeKind::TypeDeclarationStatement
            | NodeKind::VariableDeclarationStatement
            | NodeKind::WhileStatement
    )
}

/// The statements `match(Block, Object)` hands to `match0(Block, Statement)`: every
/// statement kind but `Block` itself.
fn is_plain_statement(node: Node<'_>) -> bool {
    is_plain_kind(node.kind()) || node.is(NodeKind::IfStatement)
}

/// `ASTNodes.asList(statement)` for an optional statement.
pub(super) fn statements_of<'a>(statement: Option<Node<'a>>) -> Vec<Node<'a>> {
    as_list(statement)
}
