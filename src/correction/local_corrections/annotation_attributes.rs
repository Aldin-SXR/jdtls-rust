//! Port of `LocalCorrectionsBaseSubProcessor.getValueForAnnotationProposals` and
//! `MissingAnnotationAttributesProposalOperation`: add the annotation members that have no default.

use std::collections::HashSet;

use crate::correction::{kind, messages, Change, Context, CuChange, ProblemLocation, Proposal};
use crate::rewrite::import_rewrite::{DefaultContext, ImportRewrite, TypeLocation};
use crate::rewrite::{ASTRewrite, RNode};
use crate::semantic_ast::{bflag, BindingRef, NodeKind};

/// `getValueForAnnotationProposals(context, problem, proposals)`.
pub fn missing_annotation_attributes_proposals(ctx: &Context, options: &std::collections::BTreeMap<String, String>, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(annotation) = problem.covering_node(ctx.ast()).filter(|n| n.kind().is_annotation()) else { return };
    let Some(binding) = annotation.type_binding() else { return };
    let mut rw = ASTRewrite::new(ctx.ast.clone());
    let mut imports = ImportRewrite::create_for_corrections(ctx.ast.clone(), options);

    // A marker or single member annotation becomes a normal annotation.
    let target = if annotation.is(NodeKind::NormalAnnotation) {
        RNode::Orig(annotation.id)
    } else {
        let Some(type_name) = annotation.child("typeName") else { return };
        let replacement = rw.new_node(NodeKind::NormalAnnotation);
        let moved = rw.create_move_target(type_name.id);
        rw.put_child(replacement, "typeName", moved);
        rw.replace(RNode::Orig(annotation.id), Some(replacement));
        replacement
    };

    let mut implemented: HashSet<String> = HashSet::new();
    if annotation.is(NodeKind::NormalAnnotation) {
        for pair in annotation.list("values") {
            if let Some(name) = pair.child("name") {
                implemented.insert(name.identifier());
            }
        }
    } else if annotation.is(NodeKind::SingleMemberAnnotation) {
        implemented.insert("value".to_owned());
    }

    let mut pairs = Vec::new();
    for member in binding.declared_methods().unwrap_or_default() {
        if implemented.contains(member.name()) || member.has(bflag::DEFAULT_VALUE) {
            continue;
        }
        let pair = rw.new_node(NodeKind::MemberValuePair);
        let name = rw.new_simple_name(member.name());
        rw.put_child(pair, "name", name);
        let Some(return_type) = member.return_type() else { continue };
        let value = default_expression(&mut rw, &mut imports, return_type);
        rw.put_child(pair, "value", value);
        pairs.push(pair);
    }
    for pair in pairs {
        rw.list_insert_last(target, "values", pair);
    }
    proposals.push(Proposal::new(
        messages::correction("MissingAnnotationAttributesProposal_add_missing_attributes_label"),
        kind::QUICK_FIX,
        10,
        Change::Cu(vec![CuChange::rewrite(rw).with_imports(imports)]),
    ));
}

/// `newDefaultExpression(ast, type, context, importRewrite)`.
fn default_expression(rw: &mut ASTRewrite, imports: &mut ImportRewrite, typ: BindingRef<'_>) -> RNode {
    if typ.is_primitive() {
        return if typ.name() == "boolean" {
            let literal = rw.new_node(NodeKind::BooleanLiteral);
            rw.put_simple(literal, "booleanValue", "false")
        } else {
            rw.new_number_literal("0")
        };
    }
    if typ.qualified_name() == "java.lang.String" {
        let literal = rw.new_node(NodeKind::StringLiteral);
        return rw.put_simple(literal, "escapedValue", "\"\"");
    }
    if typ.is_array() {
        let element = typ.element_type().unwrap_or(typ);
        let inner = default_expression(rw, imports, element);
        let initializer = rw.new_node(NodeKind::ArrayInitializer);
        return rw.put_list(initializer, "expressions", vec![inner]);
    }
    if typ.is_annotation() {
        let marker = rw.new_node(NodeKind::MarkerAnnotation);
        let simple_name = imports.add_import_type_string(typ, &DefaultContext, TypeLocation::Unknown);
        let name = rw.new_name(&simple_name);
        return rw.put_child(marker, "typeName", name);
    }
    rw.new_node(NodeKind::NullLiteral)
}
