//! Port of the `IProblem.UsingDeprecatedField` case of `QuickFixProcessor` with
//! `QuickAssistProcessorUtil.getDeprecatedFieldReplacement` and
//! `ReplaceDeprecatedFieldFixCore.ReplaceDeprecatedFieldProposalOperation`.

use std::sync::Arc;

use super::edit::Env;
use super::type_mismatch::proposals::compilation_unit_for;
use super::{kind, messages, relevance, Change, Context, CuChange, ProblemLocation, Proposal};
use crate::rewrite::import_rewrite::{DefaultContext, ImportRewrite};
use crate::rewrite::{ASTRewrite, RNode};
use crate::semantic_ast::{Ast, Node, NodeKind};

fn is_field_reference(kind: NodeKind) -> bool {
    matches!(kind, NodeKind::QualifiedName | NodeKind::FieldAccess | NodeKind::SuperFieldAccess)
}

/// `QuickFixProcessor.process`, case `UsingDeprecatedField`.
pub async fn proposals(env: &Env<'_>, ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let ast = ctx.ast();
    let Some(mut node) = problem.covered_node(ast) else { return };
    if !is_field_reference(node.kind()) {
        let original = node;
        match node.ancestors().find(|a| is_field_reference(a.kind())) {
            Some(ancestor) => node = ancestor,
            None if original.is(NodeKind::SimpleName) => node = original,
            None => return,
        }
    }
    let Some((node, replacement)) = deprecated_field_replacement(env, &ctx.ast, node).await else { return };
    let Some(field_binding) = node_field_binding(node) else { return };
    let options = env.options(&ast.uri).await;
    let mut rw = ASTRewrite::new(ctx.ast.clone());
    let mut imports = ImportRewrite::create_for_corrections(ctx.ast.clone(), &options);
    let mut remover = crate::rewrite::import_remover::ImportRemover::new();
    rewrite_ast(ast, node, &replacement, field_binding.declaring_class().map(|c| c.qualified_name().to_owned()), &mut rw, &mut imports);
    remover.register_removed_node(node.id);
    remover.apply_removes(ast, &mut imports);
    proposals.push(Proposal::new(
        messages::fix("ReplaceDeprecatedField_msg"),
        kind::QUICK_FIX,
        relevance::REPLACE_DEPRECATED_FIELD,
        Change::Cu(vec![CuChange::rewrite(rw).with_imports(imports)]),
    ));
}

/// The field binding a (qualified) name or field access resolves to.
fn node_field_binding<'a>(node: Node<'a>) -> Option<crate::semantic_ast::BindingRef<'a>> {
    node.binding().filter(|b| b.is_variable() && b.is_field())
}

/// `QuickAssistProcessorUtil.getDeprecatedFieldReplacement`: the node (a `SimpleName` that is the name of a
/// `QualifiedName` is replaced by that name) and the fully qualified replacement field.
async fn deprecated_field_replacement<'a>(env: &Env<'_>, source: &Arc<Ast>, node: Node<'a>) -> Option<(Node<'a>, String)> {
    let mut node = node;
    match node.kind() {
        NodeKind::QualifiedName | NodeKind::FieldAccess | NodeKind::SuperFieldAccess => {}
        NodeKind::SimpleName => {
            if node.location_is("name") && node.parent().is_some_and(|p| p.is(NodeKind::QualifiedName)) {
                node = node.parent()?;
            }
        }
        _ => return None,
    }
    let var_binding = node_field_binding(node)?;
    let deprecated = var_binding.data().annotations.iter().any(|a| source.binding(a.annotation_type).qualified_name() == "java.lang.Deprecated");
    if !deprecated {
        return None;
    }
    // `findCUForField`
    let declaring = var_binding.declaring_class()?;
    let declaring = declaring.type_declaration().unwrap_or(declaring);
    let target = compilation_unit_for(env, source, declaring).await?;
    let declaration = var_binding.variable_declaration().unwrap_or(var_binding);
    let fragment = target.binding_by_key(declaration.key())?.declaring_node()?;
    let field_declaration = fragment.parent().filter(|p| p.is(NodeKind::FieldDeclaration))?;
    let javadoc = field_declaration.child("javadoc")?;
    for tag in javadoc.list("tags") {
        if tag.simple("tagName") != Some("@deprecated") {
            continue;
        }
        let fragments = tag.list("fragments");
        if fragments.len() < 2 {
            return None;
        }
        if fragments[0].is(NodeKind::TextElement) {
            let text = fragments[0].simple("text").unwrap_or("").to_lowercase();
            let text = text.trim();
            if text.ends_with("use") || text.ends_with("replace by") {
                let link = fragments[1];
                if link.is(NodeKind::TagElement) && link.simple("tagName") == Some("@link") {
                    let link_fragments = link.list("fragments");
                    if link_fragments.len() == 1 && link_fragments[0].is(NodeKind::MemberRef) {
                        let replace = link_fragments[0].binding();
                        if let Some(replace) = replace.filter(|b| b.is_variable() && b.is_field()) {
                            let class = replace.declaring_class()?;
                            return Some((node, format!("{}.{}", class.qualified_name(), replace.name())));
                        }
                    }
                }
            }
        }
    }
    None
}

/// `ReplaceDeprecatedFieldProposalOperation.rewriteAST`.
fn rewrite_ast(ast: &Ast, node: Node<'_>, replacement: &str, declaring_class: Option<String>, rw: &mut ASTRewrite, imports: &mut ImportRewrite) {
    let mut same_class = false;
    let mut must_qualify = false;
    let mut simple_name_qualifier_index = 0usize;
    let last_dot = replacement.rfind('.');
    if let Some(last_dot) = last_dot.filter(|&d| d > 0) {
        let bytes: Vec<char> = replacement.chars().collect();
        // `lastDot` is a char index in Java; names here are ASCII-dominated, so work on chars.
        let last_dot_chars = replacement[..last_dot].chars().count();
        let mut start = last_dot_chars as isize - 1;
        while start >= 0 && (bytes[start as usize].is_alphanumeric() || bytes[start as usize] == '_' || bytes[start as usize] == '$') {
            start -= 1;
        }
        let q_start = (start + 1) as usize;
        let prefix = &replacement[..last_dot];
        let simple_qualifier: String = bytes[q_start..last_dot_chars].iter().collect();
        simple_name_qualifier_index = replacement.char_indices().nth(q_start).map_or(0, |(i, _)| i);
        if declaring_class.as_deref() == Some(prefix) {
            same_class = true;
        }
        let package = ast.root().child("package").and_then(|p| p.child("name")).map(|n| n.identifier()).unwrap_or_default();
        for import in ast.root().list("imports") {
            if import.flag("onDemand") {
                continue;
            }
            let element_name = import.child("name").map(|n| n.identifier()).unwrap_or_default();
            if let Some(dot) = element_name.rfind('.').filter(|&d| d > 0) {
                let import_name = &element_name[dot + 1..];
                if import_name == simple_qualifier && element_name != prefix && prefix != package {
                    must_qualify = !same_class;
                    break;
                }
            }
        }
    }

    if must_qualify {
        let new_name = rw.new_name(replacement);
        rw.replace(RNode::Orig(node.id), Some(new_name));
    } else if same_class {
        // `GetSimpleNameVisitor`: the last name of a field access / qualified name in the subtree.
        let mut name_to_replace = node.is(NodeKind::SimpleName).then_some(node);
        for n in node.descendants().filter(|n| n.is(NodeKind::SimpleName)) {
            let in_name = n.location_is("name") && n.parent().is_some_and(|p| matches!(p.kind(), NodeKind::FieldAccess | NodeKind::SuperFieldAccess | NodeKind::QualifiedName));
            if in_name {
                name_to_replace = Some(n);
            }
        }
        let Some(name_to_replace) = name_to_replace else { return };
        let simple = rw.new_simple_name(&replacement[replacement.rfind('.').map_or(0, |d| d + 1)..]);
        rw.replace(RNode::Orig(name_to_replace.id), Some(simple));
    } else {
        let end = replacement.rfind('.').unwrap_or(0);
        imports.add_import(&replacement[..end], &DefaultContext);
        let new_name = rw.new_name(&replacement[simple_name_qualifier_index..]);
        rw.replace(RNode::Orig(node.id), Some(new_name));
    }
}
