//! Port of the `IProblem.UsingDeprecatedMethod` case of `QuickFixProcessor`:
//! `QuickAssistProcessorUtil.isDeprecatedMethodCallWithReplacement` and the
//! "Replace with inlined method" fix (`InlineMethodFixCore`).

use std::sync::Arc;

use super::edit::Env;
use super::type_mismatch::proposals::compilation_unit_for;
use super::{kind, messages, relevance, Change, Context, ProblemLocation, Proposal};
use crate::refactoring::inline_method::InlineMethod;
use crate::refactoring::{accept, Visitor};
use crate::semantic_ast::{modifier, Ast, Node, NodeKind};

/// `QuickFixProcessor.process`, case `UsingDeprecatedMethod`.
pub async fn proposals(env: &Env<'_>, ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let ast = ctx.ast();
    let Some(mut node) = problem.covered_node(ast) else { return };
    if !node.is(NodeKind::MethodInvocation) {
        match node.parent() {
            Some(p) => node = p,
            None => return,
        }
    }
    if !node.is(NodeKind::MethodInvocation) || !is_deprecated_method_call_with_replacement(env, &ctx.ast, node).await {
        return;
    }
    let (start, length) = (node.start(), node.length());
    let Some(mut refactoring) = InlineMethod::create(env, &ctx.ast, start, length).await else { return };
    // `refactoring.checkAllConditions(..).isOK()`
    let mut status = refactoring.check_initial_conditions(env).await;
    if !status.is_ok() {
        return;
    }
    let (final_status, changes) = refactoring.create_changes(env).await;
    status.merge(final_status);
    if !status.is_ok() || changes.len() != 1 {
        return;
    }
    proposals.push(Proposal::new(messages::fix("InlineDeprecatedMethod_msg"), kind::QUICK_FIX, relevance::INLINE_DEPRECATED_METHOD, Change::Cu(changes)));
}

/// `QuickAssistProcessorUtil.isDeprecatedMethodCallWithReplacement(node)`.
async fn is_deprecated_method_call_with_replacement(env: &Env<'_>, source: &Arc<Ast>, invocation: Node<'_>) -> bool {
    let Some(binding) = invocation.method_binding() else { return false };
    let deprecated = binding.data().annotations.iter().any(|a| source.binding(a.annotation_type).qualified_name() == "java.lang.Deprecated");
    if !deprecated {
        return false;
    }
    // `findCUForMethod`
    let declaration = binding.method_declaration().unwrap_or(binding);
    let target: Arc<Ast> = match declaration.declaring_node() {
        Some(_) => source.clone(),
        None => {
            let Some(class) = binding.declaring_class() else { return false };
            let class = class.type_declaration().unwrap_or(class);
            match compilation_unit_for(env, source, class).await {
                Some(t) => t,
                None => return false,
            }
        }
    };
    let Some(method_declaration) = target.binding_by_key(declaration.key()).and_then(|b| b.declaring_node()).filter(|d| d.is(NodeKind::MethodDeclaration)) else { return false };
    let Some(javadoc) = method_declaration.child("javadoc") else { return false };
    for tag in javadoc.list("tags") {
        if tag.simple("tagName") != Some("@deprecated") {
            continue;
        }
        let fragments = tag.list("fragments");
        if fragments.len() < 2 {
            return false;
        }
        if !fragments[0].is(NodeKind::TextElement) {
            continue;
        }
        let text = fragments[0].simple("text").unwrap_or("").to_lowercase();
        let text = text.trim();
        if !(text.ends_with("use") || text.ends_with("replace by")) {
            continue;
        }
        let link = fragments[1];
        if !link.is(NodeKind::TagElement) || link.simple("tagName") != Some("@link") {
            continue;
        }
        let link_fragments = link.list("fragments");
        if link_fragments.len() != 1 || !link_fragments[0].is(NodeKind::MethodRef) {
            continue;
        }
        let Some(ref_binding) = link_fragments[0].binding().filter(|b| b.is_method()) else { continue };
        let mut finder = FindNewMethod { reference: ref_binding.key().to_owned(), used: false, private: false, protected: false, package_private: false };
        accept(method_declaration, &mut finder);
        if !finder.used {
            return false;
        }
        // check access modifiers to ensure that method can be inlined without causing an error
        let cu1 = invocation.root();
        let cu2 = method_declaration.root();
        let Some(type2) = method_declaration.ancestors().find(|a| a.is(NodeKind::TypeDeclaration)) else { return false };
        let type2_modifiers = type2.modifiers();
        let same_unit = source.uri == target.uri;
        if finder.private || type2_modifiers & modifier::PRIVATE != 0 {
            if !same_unit {
                return false;
            }
        } else if finder.protected || type2_modifiers & modifier::PROTECTED != 0 || finder.package_private || type2_modifiers & modifier::PUBLIC == 0 {
            let package = |root: Node<'_>| root.child("package").and_then(|p| p.child("name")).map(|n| n.identifier());
            let (Some(p1), Some(p2)) = (package(cu1), package(cu2)) else { return false };
            if p1 == p2 {
                return true;
            }
            if finder.package_private || type2_modifiers & modifier::PROTECTED == 0 {
                return false;
            }
            let Some(type1) = invocation.ancestors().find(|a| a.is(NodeKind::TypeDeclaration)) else { return false };
            let (Some(b1), Some(b2)) = (type1.binding(), type2.binding()) else { return false };
            // if methodDeclaration is in superclass, that is ok, otherwise no
            let mut current = Some(b1);
            while let Some(c) = current {
                if c.key() == b2.key() {
                    return true;
                }
                current = c.superclass();
            }
            return false;
        }
        return true;
    }
    false
}

/// `FindNewMethodVisitor`.
struct FindNewMethod {
    reference: String,
    used: bool,
    private: bool,
    protected: bool,
    package_private: bool,
}

impl FindNewMethod {
    fn note_modifiers(&mut self, modifiers: i32) {
        if modifiers & modifier::PRIVATE != 0 {
            self.private = true;
        } else if modifiers & modifier::PROTECTED != 0 {
            self.protected = true;
        } else if modifiers & modifier::PUBLIC != 0 {
            // do nothing
        } else {
            self.package_private = true;
        }
    }
}

impl<'a> Visitor<'a> for FindNewMethod {
    fn pre_visit(&mut self, n: Node<'a>) -> bool {
        !n.is(NodeKind::Javadoc)
    }

    fn visit(&mut self, n: Node<'a>) -> bool {
        match n.kind() {
            NodeKind::MethodInvocation => {
                if let Some(binding) = n.method_binding() {
                    if binding.key() == self.reference {
                        self.used = true;
                    } else {
                        self.note_modifiers(binding.modifiers());
                    }
                }
            }
            NodeKind::SimpleName => {
                if let Some(binding) = n.binding() {
                    if binding.is_variable() && binding.is_field() {
                        self.note_modifiers(binding.modifiers());
                    }
                    if binding.is_type() {
                        self.note_modifiers(binding.modifiers());
                    }
                }
            }
            _ => {}
        }
        true
    }
}
