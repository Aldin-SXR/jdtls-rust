//! `RefactorProcessor.getAddImportProposal` and `RefactorProposalUtility.getRenameProposal`.

use std::collections::BTreeMap;

use serde_json::json;

use crate::correction::type_mismatch::proposals::import_context;
use crate::correction::{kind, messages, relevance, Change, Context, CuChange, Proposal};
use crate::rewrite::import_rewrite::{ImportRewrite, TypeLocation};
use crate::rewrite::{ASTRewrite, RNode};
use crate::semantic_ast::{BindingKind, Node, NodeKind};

/// "Add import" for a qualified type.
pub fn add_import_proposal(ctx: &Context, options: &BTreeMap<String, String>, node: Node<'_>, out: &mut Vec<Proposal>) {
    let Some(typ) = qualified_type(node) else { return };
    let Some(binding) = typ.type_binding().or_else(|| typ.binding()) else { return };
    if binding.is_primitive() || binding.is_array() || binding.is_anonymous() || binding.is_null_type() {
        return;
    }
    let mut imports = ImportRewrite::create_for_corrections(ctx.ast.clone(), options);
    let context = import_context(&ctx.ast, typ, options);
    let mut rw = ASTRewrite::new(ctx.ast.clone());
    let imported = imports.add_import_type(binding, &mut rw, &context, TypeLocation::Other);
    if is_qualified(&rw, imported) {
        return;
    }
    rw.replace(RNode::Orig(typ.id), Some(imported));
    out.push(Proposal::new(
        messages::ls_correction("QuickAssistProcessor_add_import"),
        kind::REFACTOR,
        relevance::ADD_STATIC_IMPORT,
        Change::Cu(vec![CuChange::rewrite(rw).with_imports(imports)]),
    ));
}

/// `getQualifiedType(node)`.
fn qualified_type(node: Node<'_>) -> Option<Node<'_>> {
    let mut current = Some(node);
    while let Some(n) = current {
        if n.is(NodeKind::ParameterizedType) && n.child("type").is_some_and(is_qualified_type) {
            return Some(n);
        }
        if is_qualified_type(n) {
            return Some(n.parent().filter(|p| p.is(NodeKind::ParameterizedType) && p.child("type") == Some(n)).unwrap_or(n));
        }
        if n.kind().is_statement()
            || n.kind().is_abstract_type_declaration()
            || matches!(n.kind(), NodeKind::MethodDeclaration | NodeKind::AnonymousClassDeclaration | NodeKind::CompilationUnit)
        {
            return None;
        }
        current = n.parent();
    }
    None
}

fn is_qualified_type(typ: Node<'_>) -> bool {
    match typ.kind() {
        NodeKind::SimpleType => typ.child("name").is_some_and(|n| n.is(NodeKind::QualifiedName)),
        kind => matches!(kind, NodeKind::QualifiedType | NodeKind::NameQualifiedType),
    }
}

fn is_qualified(rw: &ASTRewrite, typ: RNode) -> bool {
    match rw.kind(typ) {
        NodeKind::SimpleType => rw.new_value(typ, "name").node().is_some_and(|n| rw.kind(n) == NodeKind::QualifiedName),
        kind => matches!(kind, NodeKind::QualifiedType | NodeKind::NameQualifiedType),
    }
}

/// "Rename...": the name at the selection, for clients that start the rename themselves.
pub fn rename_proposal(ctx: &Context) -> Option<Proposal> {
    let name = ctx.covering_node().filter(|n| n.is(NodeKind::SimpleName))?;
    let binding = name.binding()?;
    // `RefactoringAvailabilityTesterCore.isRenameElementAvailable`: an element of the sources.
    let available = match binding.kind() {
        BindingKind::Type => binding.is_type_variable() || (binding.is_from_source() && !binding.is_anonymous()),
        BindingKind::Method => {
            let to_string = binding.name() == "toString"
                && binding.parameter_types().is_empty()
                && binding.return_type().is_some_and(|t| t.qualified_name() == "java.lang.String");
            binding.declaring_class().is_some_and(|t| t.is_from_source() && !(t.is_anonymous() && binding.is_constructor())) && !to_string
        }
        BindingKind::Variable => !binding.is_field() || binding.declaring_class().is_some_and(|t| t.is_from_source()),
        _ => false,
    };
    if !available || binding.is_recovered() {
        return None;
    }
    let uri = tower_lsp::lsp_types::Url::parse(&ctx.ast.uri).map_or_else(|_| ctx.ast.uri.clone(), |u| u.to_string());
    let position = json!({ "uri": uri, "offset": name.start(), "length": name.length() });
    Some(Proposal::command(
        messages::ls_correction("RefactorProcessor_rename"),
        kind::REFACTOR_RENAME,
        relevance::RENAME_REFACTORING,
        crate::correction::refactor_edit::RENAME_COMMAND,
        vec![position],
    ))
}
