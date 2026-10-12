//! The clean ups that remove redundant code, registered by jdt.ls' `CleanUpRegistry`:
//! `RedundantSuperCallCleanUp` (`REDUNDANT_SUPER_CALL`), `RedundantIfConditionCleanUp`
//! (`REDUNDANT_IF_CONDITION`), `RedundantComparisonStatementCleanUp`
//! (`REMOVE_REDUNDANT_COMPARISON_STATEMENT`) and `RedundantFallingThroughBlockEndCleanUp`
//! (`REDUNDANT_FALLING_THROUGH_BLOCK_END`). Their operations are
//! `CompilationUnitRewriteOperationWithSourceRange`s: the nodes they change are
//! `UNTOUCH_COMMENT`ed, so their comments stay.

use super::semantic_matcher::{is_exception_expected, is_hard_coded, is_passive_without_falling_through, Matcher};
use super::Fix;
use crate::features::cleanup_modern::dom::{as_expression, as_list, as_statement, as_statement_expression, falls_through, is_passive, next_sibling, next_siblings};
use crate::rewrite::{ASTRewrite, RNode};
use crate::semantic_ast::{Ast, Node, NodeKind};
use std::sync::Arc;

/// `node.setProperty(UNTOUCH_COMMENT, TRUE)`: the node's range without its comments.
fn untouch(rewrite: &mut ASTRewrite, node: Node<'_>) {
    rewrite.set_source_range(node.id, node.start(), node.length());
}

/// `ASTNodes.removeButKeepComment`.
fn remove_but_keep_comment(rewrite: &mut ASTRewrite, node: Node<'_>) {
    untouch(rewrite, node);
    rewrite.remove(RNode::Orig(node.id));
}

/// `ASTNodes.replaceButKeepComment(rewrite, node, replacement)`.
fn replace_but_keep_comment(rewrite: &mut ASTRewrite, node: Node<'_>, replacement: RNode) {
    untouch(rewrite, node);
    rewrite.replace(RNode::Orig(node.id), Some(replacement));
}

/// `RedundantSuperCallCleanUp.createFix`: `super();` is implied.
pub(super) fn redundant_super_call(ast: &Arc<Ast>) -> Option<Fix> {
    let mut rewrite = ASTRewrite::new(ast.clone());
    let mut changed = false;
    let mut handled: Vec<Node<'_>> = Vec::new();
    for node in ast.root().descendants() {
        if node.is(NodeKind::SuperConstructorInvocation) && node.list("arguments").is_empty() && !handled.iter().any(|h| h.is_ancestor_or_self_of(node)) {
            remove_but_keep_comment(&mut rewrite, node);
            handled.push(node);
            changed = true;
        }
    }
    changed.then(|| Fix::new(rewrite))
}

/// `RedundantIfConditionCleanUp.createFix`: `else if (!condition)` after `if (condition)`.
pub(super) fn redundant_if_condition(ast: &Arc<Ast>) -> Option<Fix> {
    let matcher = Matcher::default();
    let mut rewrite = ASTRewrite::new(ast.clone());
    let mut changed = false;
    let mut handled: Vec<Node<'_>> = Vec::new();
    for node in ast.root().descendants() {
        if !node.is(NodeKind::IfStatement) || handled.iter().any(|h| h.is_ancestor_or_self_of(node)) {
            continue;
        }
        let Some(second) = as_statement(node.child("elseStatement"), NodeKind::IfStatement) else { continue };
        let (Some(condition), Some(second_condition)) = (node.child("expression"), second.child("expression")) else { continue };
        let (Some(then), Some(second_then)) = (node.child("thenStatement"), second.child("thenStatement")) else { continue };
        if (second.child("elseStatement").is_none() || !is_exception_expected(node))
            && (!falls_through(Some(then)) || !falls_through(Some(second_then)))
            && is_passive(condition)
            && is_passive(second_condition)
            && matcher.match_negative(condition, second_condition)
        {
            let moved = rewrite.create_move_target(second_then.id);
            replace_but_keep_comment(&mut rewrite, second, moved);
            handled.push(node);
            changed = true;
        }
    }
    changed.then(|| Fix::new(rewrite))
}

/// Visits `start`'s subtree in document order without entering any other `Block`
/// (`IfAndReturnVisitor.visit(Block)` / `BlocksAndFollowingCodeVisitor.visit(Block)`).
fn walk_in_block<'a>(node: Node<'a>, start: Node<'a>, visit: &mut dyn FnMut(Node<'a>) -> bool) {
    for child in node.children() {
        if child.is(NodeKind::Block) {
            continue;
        }
        if visit(child) {
            walk_in_block(child, start, visit);
        }
    }
}

/// The blocks that the outer visitors of both clean ups visit: a block whose visitor found
/// something stops the descent into its children.
fn for_each_block<'a>(ast: &'a Arc<Ast>, mut each: impl FnMut(Node<'a>) -> bool) {
    fn visit<'a>(node: Node<'a>, each: &mut dyn FnMut(Node<'a>) -> bool) {
        if node.is(NodeKind::Block) && !each(node) {
            return;
        }
        for child in node.children() {
            visit(child, each);
        }
    }
    visit(ast.root(), &mut each);
}

/// `RedundantComparisonStatementCleanUp.createFix`.
pub(super) fn redundant_comparison_statement<'a>(ast: &'a Arc<Ast>) -> Option<Fix> {
    struct Operation<'a> {
        node: Node<'a>,
        to_move: Node<'a>,
        to_remove: Option<Node<'a>>,
    }
    let mut operations: Vec<Operation<'a>> = Vec::new();
    for_each_block(ast, |block| {
        let mut result = true;
        walk_in_block(block, block, &mut |node| {
            if !node.is(NodeKind::IfStatement) {
                return true;
            }
            let condition = as_expression(node.child("expression"), NodeKind::InfixExpression);
            let then_statement = single_statement(node.child("thenStatement"));
            let else_statement = else_statement(node, then_statement);
            let (true, Some(then_statement), Some(else_statement), Some(condition)) = (result, then_statement, else_statement, condition) else {
                return true;
            };
            if !condition.list("extendedOperands").is_empty() || !matches!(condition.simple("operator"), Some("==") | Some("!=")) {
                return true;
            }
            let is_equal = condition.simple("operator") == Some("==");
            let then_assignment = as_statement_expression(Some(then_statement), NodeKind::Assignment);
            let else_assignment = as_statement_expression(Some(else_statement), NodeKind::Assignment);
            let mut maybe_replace = |hard_coded: Option<Node<'_>>, valued: Option<Node<'_>>, to_move: Node<'_>, to_remove: Option<Node<'_>>| -> bool {
                let (Some(hard_coded), Some(valued)) = (hard_coded, valued) else { return true };
                let matcher = Matcher::default();
                let (Some(left), Some(right)) = (condition.child("leftOperand"), condition.child("rightOperand")) else { return true };
                if !is_hard_coded(Some(hard_coded))
                    || !is_passive_without_falling_through(hard_coded)
                    || !is_passive(valued)
                    || !((matcher.matches(right, hard_coded) && matcher.matches(left, valued)) || (matcher.matches(right, valued) && matcher.matches(left, hard_coded)))
                {
                    return true;
                }
                // SAFETY of lifetimes: the nodes live as long as the AST.
                let extend = |n: Node<'_>| -> Node<'a> { ast.node(n.id) };
                operations.push(Operation { node: extend(node), to_move: extend(to_move), to_remove: to_remove.map(extend) });
                result = false;
                false
            };
            if let (Some(then_assignment), Some(else_assignment)) = (then_assignment, else_assignment) {
                if then_assignment.simple("operator") == Some("=")
                    && else_assignment.simple("operator") == Some("=")
                    && matches!((then_assignment.child("leftHandSide"), else_assignment.child("leftHandSide")), (Some(a), Some(b)) if Matcher::default().matches(a, b))
                {
                    return if is_equal {
                        maybe_replace(then_assignment.child("rightHandSide"), else_assignment.child("rightHandSide"), else_statement, None)
                    } else {
                        maybe_replace(else_assignment.child("rightHandSide"), then_assignment.child("rightHandSide"), then_statement, None)
                    };
                }
            }
            if then_statement.is(NodeKind::ReturnStatement) && else_statement.is(NodeKind::ReturnStatement) {
                return if is_equal {
                    maybe_replace(then_statement.child("expression"), else_statement.child("expression"), else_statement, Some(then_statement))
                } else {
                    maybe_replace(else_statement.child("expression"), then_statement.child("expression"), then_statement, Some(else_statement))
                };
            }
            true
        });
        result
    });
    if operations.is_empty() {
        return None;
    }
    let mut rewrite = ASTRewrite::new(ast.clone());
    for operation in operations {
        let moved = rewrite.create_move_target(operation.to_move.id);
        replace_but_keep_comment(&mut rewrite, operation.node, moved);
        if let Some(to_remove) = operation.to_remove {
            rewrite.remove(RNode::Orig(to_remove.id));
        }
    }
    Some(Fix::new(rewrite))
}

/// `getThenStatement`: the only statement of the branch.
fn single_statement<'a>(statement: Option<Node<'a>>) -> Option<Node<'a>> {
    match as_list(statement).as_slice() {
        [one] => Some(*one),
        _ => None,
    }
}

/// `getElseStatement`: the only statement of the `else`, else the statement after the `if`
/// when the `then` branch returns.
fn else_statement<'a>(node: Node<'a>, then_statement: Option<Node<'a>>) -> Option<Node<'a>> {
    match as_list(node.child("elseStatement")).as_slice() {
        [one] => Some(*one),
        _ if then_statement.is_some_and(|t| t.is(NodeKind::ReturnStatement)) => next_sibling(node),
        _ => None,
    }
}

/// `RedundantFallingThroughBlockEndCleanUp.createFix`.
pub(super) fn redundant_falling_through_block_end<'a>(ast: &'a Arc<Ast>) -> Option<Fix> {
    struct Operation<'a> {
        redundant: Node<'a>,
        to_compare: Vec<Node<'a>>,
        last: Option<Node<'a>>,
    }
    let matcher = Matcher { bind_variables: true };
    let mut operations: Vec<Operation<'a>> = Vec::new();
    for_each_block(ast, |block| {
        let mut result = true;
        walk_in_block(block, block, &mut |node| {
            if !matches!(node.kind(), NodeKind::TryStatement | NodeKind::IfStatement) {
                return true;
            }
            if !result {
                return true;
            }
            let mut redundant = Vec::new();
            collect_statements(Some(node), &mut redundant);
            let reference = next_siblings(node);
            if redundant.is_empty() || reference.is_empty() {
                return true;
            }
            for redundant_statement in redundant {
                let statements = as_list(Some(redundant_statement));
                let Some(last_of_statements) = statements.last().copied() else { continue };
                if !falls_through(Some(last_of_statements)) {
                    continue;
                }
                let mut last: Option<Node<'_>> = None;
                let mut to_compare: Vec<Node<'_>> = if statements.len() > reference.len() { statements[statements.len() - reference.len()..].to_vec() } else { statements.clone() };
                let mut matched = matcher.match_lists(&reference, &to_compare);
                if !matched {
                    last = Some(last_of_statements);
                    let return_statement = as_statement(Some(last_of_statements), NodeKind::ReturnStatement);
                    let continue_statement = as_statement(Some(last_of_statements), NodeKind::ContinueStatement);
                    let in_method = is_in(node, &[NodeKind::MethodDeclaration]) && return_statement.is_some_and(|r| r.child("expression").is_none());
                    let in_loop = is_in(node, &[NodeKind::EnhancedForStatement, NodeKind::ForStatement, NodeKind::WhileStatement, NodeKind::DoStatement])
                        && continue_statement.is_some_and(|c| c.child("label").is_none());
                    if in_method || in_loop {
                        to_compare = if statements.len() > reference.len() + 1 {
                            statements[statements.len() - reference.len() - 1..statements.len() - 1].to_vec()
                        } else {
                            statements[..statements.len() - 1].to_vec()
                        };
                        matched = matcher.match_lists(&reference, &to_compare);
                    }
                }
                if matched {
                    operations.push(Operation { redundant: redundant_statement, to_compare, last });
                    result = false;
                }
            }
            true
        });
        result
    });
    if operations.is_empty() {
        return None;
    }
    let mut rewrite = ASTRewrite::new(ast.clone());
    for operation in operations {
        if operation.redundant.is(NodeKind::Block) {
            for statement in &operation.to_compare {
                untouch(&mut rewrite, *statement);
                rewrite.remove(RNode::Orig(statement.id));
            }
            if let Some(last) = operation.last {
                untouch(&mut rewrite, last);
                rewrite.remove(RNode::Orig(last.id));
            }
        } else if operation.redundant.location_is("elseStatement") {
            untouch(&mut rewrite, operation.redundant);
            rewrite.remove(RNode::Orig(operation.redundant.id));
        } else {
            untouch(&mut rewrite, operation.redundant);
            let block = rewrite.new_block(Vec::new());
            rewrite.replace(RNode::Orig(operation.redundant.id), Some(block));
        }
    }
    Some(Fix::new(rewrite))
}

/// `collectStatements`: the branches of `node` that end its flow, recursively.
fn collect_statements<'a>(node: Option<Node<'a>>, redundant: &mut Vec<Node<'a>>) {
    let Some(node) = node else { return };
    let try_statement = as_statement(Some(node), NodeKind::TryStatement);
    let if_statement = as_statement(Some(node), NodeKind::IfStatement);
    if let Some(try_statement) = try_statement.filter(|t| t.child("finally").is_none()) {
        for catch in try_statement.list("catchClauses") {
            do_collect_statements(catch.child("body"), redundant);
        }
    } else if let Some(if_statement) = if_statement {
        do_collect_statements(if_statement.child("thenStatement"), redundant);
        do_collect_statements(if_statement.child("elseStatement"), redundant);
    }
}

fn do_collect_statements<'a>(node: Option<Node<'a>>, redundant: &mut Vec<Node<'a>>) {
    let Some(node) = node else { return };
    redundant.push(node);
    let statements = as_list(Some(node));
    if let Some(last) = statements.last() {
        collect_statements(Some(*last), redundant);
    }
}

/// `isIn(node, classes)`.
fn is_in(node: Node<'_>, kinds: &[NodeKind]) -> bool {
    let Some(parent) = node.parent() else { return false };
    kinds.iter().any(|kind| parent.is(*kind) || (parent.is(NodeKind::Block) && parent.parent().is_some_and(|p| p.is(*kind))))
}
