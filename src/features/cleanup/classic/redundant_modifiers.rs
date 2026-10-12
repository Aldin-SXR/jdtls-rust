//! `RedundantModifiersCleanUp.createFix(unit)` (`REMOVE_REDUNDANT_MODIFIERS`):
//! removes modifiers implied by the declaration's context.

use super::Fix;
use crate::correction::modifier_corrections::set_modifiers;
use crate::rewrite::{ASTRewrite, RNode};
use crate::semantic_ast::{modifier, Ast, NodeId, NodeKind};
use std::sync::Arc;

pub(super) fn create_clean_up(ast: &Arc<Ast>) -> Option<Fix> {
    // `RemoveModifiersOperation(node, excludedModifiers)`
    let mut operations: Vec<(NodeId, i32)> = Vec::new();
    for node in ast.root().descendants() {
        let parent = node.parent();
        let parent_type = parent.filter(|p| p.is(NodeKind::TypeDeclaration));
        match node.kind() {
            NodeKind::FieldDeclaration => {
                if parent_type.is_some_and(|t| t.flag("interface")) {
                    let excluded = modifier::PUBLIC | modifier::STATIC | modifier::FINAL;
                    if node.modifiers() & excluded > 0 {
                        operations.push((node.id, excluded));
                    }
                }
            }
            NodeKind::MethodDeclaration => {
                if let Some(type_declaration) = parent_type {
                    let modifiers = node.modifiers();
                    if type_declaration.flag("interface") {
                        if modifiers & modifier::ABSTRACT != 0 {
                            operations.push((node.id, modifier::ABSTRACT));
                        }
                        if modifiers & modifier::PUBLIC != 0 {
                            operations.push((node.id, modifier::PUBLIC));
                        }
                    } else if type_declaration.modifiers() & modifier::FINAL != 0 && modifiers & modifier::FINAL != 0 && !is_varargs(node) {
                        operations.push((node.id, modifier::FINAL));
                    }
                } else if parent.is_some_and(|p| p.is(NodeKind::EnumDeclaration)) && node.flag("constructor") && node.modifiers() & modifier::PRIVATE != 0 {
                    operations.push((node.id, modifier::PRIVATE));
                }
            }
            NodeKind::TypeDeclaration => {
                if node.flag("interface") {
                    if node.modifiers() & modifier::ABSTRACT != 0 {
                        operations.push((node.id, modifier::ABSTRACT));
                    }
                    if node.ancestors().any(|a| a.is(NodeKind::TypeDeclaration)) && node.modifiers() & modifier::STATIC != 0 {
                        operations.push((node.id, modifier::STATIC));
                    }
                }
            }
            NodeKind::EnumDeclaration => {
                if parent_type.is_some() && node.modifiers() & modifier::STATIC != 0 {
                    operations.push((node.id, modifier::STATIC));
                }
            }
            _ => {}
        }
    }
    if operations.is_empty() {
        return None;
    }
    let mut rewrite = ASTRewrite::new(ast.clone());
    for (node, excluded) in operations {
        // `ModifierRewrite.create(rewrite, node).setModifiers(Modifier.NONE, excluded, group)`
        set_modifiers(&mut rewrite, RNode::Orig(node), 0, excluded);
    }
    Some(Fix::new(rewrite))
}

/// `MethodDeclaration.isVarargs()`.
fn is_varargs(method: crate::semantic_ast::Node<'_>) -> bool {
    method.list("parameters").last().is_some_and(|p| p.flag("varargs"))
}
