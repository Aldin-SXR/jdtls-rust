//! `Java50FixCore.createCleanUp(ast, addOverride, addOverrideInterface,
//! addDeprecated, rawTypeReference=false)`: add the missing `@Override` and
//! `@Deprecated` annotations the compiler reports.

use super::Fix;
use crate::rewrite::{ASTRewrite, RNode};
use crate::semantic_ast::finder::NodeFinder;
use crate::semantic_ast::problem as ids;
use crate::semantic_ast::{Ast, Node, NodeId, NodeKind};
use std::sync::Arc;

const OVERRIDE: &str = "Override";
const DEPRECATED: &str = "Deprecated";

/// `Java50FixCore.isMissingOverrideAnnotationProblem`.
fn is_missing_override(id: i32) -> bool {
    id == ids::MissingOverrideAnnotation || id == ids::MissingOverrideAnnotationForInterfaceMethodImplementation
}

/// `Java50FixCore.isMissingDeprecationProblem`.
fn is_missing_deprecation(id: i32) -> bool {
    matches!(
        id,
        ids::FieldMissingDeprecatedAnnotation | ids::MethodMissingDeprecatedAnnotation | ids::TypeMissingDeprecatedAnnotation | ids::MemberOfDeprecatedTypeNotDeprecated
    )
}

/// `Java50FixCore.getDeclaringNode`.
fn declaring_node(selected: Node<'_>) -> Option<Node<'_>> {
    match selected.kind() {
        NodeKind::MethodDeclaration => Some(selected),
        NodeKind::SimpleName => {
            let parent = selected.parent()?;
            match (parent.kind(), selected.location()) {
                (NodeKind::MethodDeclaration, Some("name")) | (NodeKind::TypeDeclaration, Some("name")) | (NodeKind::EnumConstantDeclaration, Some("name")) => Some(parent),
                (NodeKind::VariableDeclarationFragment, Some("name")) => parent.parent(),
                _ => None,
            }
        }
        _ => None,
    }
}

/// `Java50FixCore.getCopyAnnotation`.
fn copy_annotation<'a>(declaring: Node<'a>, annotation: &str) -> Option<Node<'a>> {
    let type_declaration = declaring.ancestors().find(|a| a.kind().is_abstract_type_declaration())?;
    let mut copy = None;
    for modifier in type_declaration.list("modifiers") {
        if modifier.kind().is_annotation() && modifier.child("typeName").is_some_and(|name| name.identifier() == annotation) && !modifier.is(NodeKind::MarkerAnnotation) {
            copy = Some(modifier);
        }
    }
    copy
}

/// `AnnotationRewriteOperation`.
struct Operation {
    declaration: NodeId,
    annotation: &'static str,
    copy: Option<NodeId>,
}

impl Operation {
    fn rewrite(&self, rewrite: &mut ASTRewrite) {
        let new_annotation = match self.copy {
            Some(copy) => rewrite.create_copy_target(copy),
            None => {
                let node = rewrite.new_node(NodeKind::MarkerAnnotation);
                let name = rewrite.new_simple_name(self.annotation);
                rewrite.put_child(node, "typeName", name);
                node
            }
        };
        rewrite.list_insert_first(RNode::Orig(self.declaration), "modifiers", new_annotation);
    }
}

pub(super) fn create_clean_up(ast: &Arc<Ast>, add_override: bool, add_override_interface: bool, add_deprecated: bool) -> Option<Fix> {
    let mut operations: Vec<Operation> = Vec::new();
    let locations: Vec<(i32, usize, usize)> = ast
        .problems
        .iter()
        .map(|p| (p.id, p.source_start.max(0) as usize, (p.source_end - p.source_start + 1).max(0) as usize))
        .collect();
    let covering = |offset: usize, length: usize| NodeFinder::new(ast.root(), offset, length).covering;
    if add_override {
        for &(id, offset, length) in &locations {
            if is_missing_override(id) && (id != ids::MissingOverrideAnnotationForInterfaceMethodImplementation || add_override_interface) {
                if let Some(declaration) = covering(offset, length).and_then(declaring_node).filter(|d| d.kind().is_body_declaration()) {
                    operations.push(Operation { declaration: declaration.id, annotation: OVERRIDE, copy: None });
                }
            }
        }
    }
    if add_deprecated {
        for &(id, offset, length) in &locations {
            if is_missing_deprecation(id) {
                if let Some(declaration) = covering(offset, length).and_then(declaring_node).filter(|d| d.kind().is_body_declaration()) {
                    let copy = if id == ids::MemberOfDeprecatedTypeNotDeprecated { copy_annotation(declaration, DEPRECATED).map(|a| a.id) } else { None };
                    operations.push(Operation { declaration: declaration.id, annotation: DEPRECATED, copy });
                }
            }
        }
    }
    if operations.is_empty() {
        return None;
    }
    let mut rewrite = ASTRewrite::new(ast.clone());
    for operation in &operations {
        operation.rewrite(&mut rewrite);
    }
    Some(Fix::new(rewrite))
}
