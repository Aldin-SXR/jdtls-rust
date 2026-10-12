//! `RenameUnusedVariableFixCore.createCleanUp(ast, removeUnusedLocalVariables=true)`:
//! renames unused lambda parameters and locals to the unnamed variable `_`.

use super::Fix;
use crate::rewrite::{ASTRewrite, RNode};
use crate::semantic_ast::finder::NodeFinder;
use crate::semantic_ast::problem as ids;
use crate::semantic_ast::{Ast, Node, NodeKind};
use std::collections::BTreeMap;
use std::sync::Arc;

/// `RenameUnusedVariableFixCore.getUnusedName`.
fn unused_name(covering: Node<'_>) -> Option<Node<'_>> {
    match covering.kind() {
        NodeKind::MethodDeclaration => covering.child("name"),
        NodeKind::SimpleName => Some(covering),
        _ => None,
    }
}

/// `RenameUnusedVariableFixCore.canRenameToUnnamedVariable`.
fn can_rename_to_unnamed_variable(name: Node<'_>, options: &BTreeMap<String, String>) -> bool {
    if !super::is_22_or_higher(options) {
        return false;
    }
    let Some(parent) = name.parent() else { return false };
    match parent.kind() {
        NodeKind::SingleVariableDeclaration => parent.parent().is_some_and(|p| {
            matches!(
                p.kind(),
                NodeKind::TypePattern | NodeKind::RecordPattern | NodeKind::GuardedPattern | NodeKind::NullPattern | NodeKind::EitherOrMultiPattern | NodeKind::EnhancedForStatement
            )
        }),
        NodeKind::VariableDeclarationFragment => parent.parent().is_some_and(|p| match p.kind() {
            NodeKind::LambdaExpression => true,
            NodeKind::VariableDeclarationExpression => p.parent().is_some_and(|g| matches!(g.kind(), NodeKind::TryStatement | NodeKind::ForStatement)),
            _ => false,
        }),
        _ => false,
    }
}

pub(super) fn create_clean_up(ast: &Arc<Ast>, options: &BTreeMap<String, String>) -> Option<Fix> {
    let mut names = Vec::new();
    for problem in &ast.problems {
        if problem.id != ids::LocalVariableIsNeverUsed && problem.id != ids::LambdaParameterIsNeverUsed {
            continue;
        }
        let length = (problem.source_end - problem.source_start + 1).max(0) as usize;
        let covering = NodeFinder::new(ast.root(), problem.source_start.max(0) as usize, length).covering;
        let Some(name) = covering.and_then(unused_name) else { continue };
        if name.binding().is_some_and(|b| b.is_variable()) && can_rename_to_unnamed_variable(name, options) {
            names.push(name.id);
        }
    }
    if names.is_empty() {
        return None;
    }
    let mut rewrite = ASTRewrite::new(ast.clone());
    for name in names {
        let unnamed = rewrite.new_simple_name("_");
        rewrite.replace(RNode::Orig(name), Some(unnamed));
    }
    Some(Fix::new(rewrite))
}
