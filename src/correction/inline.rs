//! `RefactorProcessor.getInlineProposal`: inline local variable, constant
//! and method.

use super::edit::Env;
use super::{kind, messages, relevance, Context, CuChange, Proposal};
use crate::refactoring::inline_constant::InlineConstant;
use crate::refactoring::inline_method::InlineMethod;
use crate::refactoring::inline_temp::InlineTemp;
use crate::refactoring::{checks, confirmation, msg, Status};
use crate::semantic_ast::{Node, NodeKind};
use serde_json::{json, Value};
use tower_lsp::lsp_types::{CodeActionParams, DocumentChanges, WorkspaceEdit};

const INLINE_METHOD: &str = "inlineMethod";
const INLINE_CONSTANT: &str = "inlineConstant";
const INLINE_LOCAL_VARIABLE: &str = "inlineLocalVariable";

/// `ClientPreferences.isInlineRefactoringConfirmationSupported`.
fn confirmation_supported() -> bool {
    crate::features::preferences::extended_capability("inlineRefactoringConfirmationSupport")
}

/// `RefactorProposalUtility.getInlineProposal`: the edit, or for clients that can confirm problems a
/// command that asks for the edit.
pub async fn inline_proposals(env: &Env<'_>, params: &CodeActionParams, ctx: &Context, node: Node<'_>, out: &mut Vec<Proposal>) -> bool {
    let mut proposals = Vec::new();
    if !edit_proposals(env, ctx, node, &mut proposals).await {
        return false;
    }
    if !confirmation_supported() {
        out.append(&mut proposals);
        return true;
    }
    let command = match node.binding() {
        Some(b) if b.is_method() => INLINE_METHOD,
        Some(b) if b.is_field() => INLINE_CONSTANT,
        _ => INLINE_LOCAL_VARIABLE,
    };
    for mut proposal in proposals {
        // A command must not expose an action that the edit-based proposal would filter out.
        let Ok(edit) = super::edit::to_workspace_edit(env, &mut proposal.change).await else { continue };
        if has_changes(&edit) {
            let arguments = vec![json!(command), serde_json::to_value(params).unwrap_or_default()];
            out.push(Proposal::command(proposal.name, kind::REFACTOR_INLINE, relevance::INLINE_LOCAL, "java.action.applyRefactoringCommand", arguments));
        }
    }
    true
}

/// `ChangeUtil.hasChanges(edit)`.
fn has_changes(edit: &WorkspaceEdit) -> bool {
    let documents = match &edit.document_changes {
        Some(DocumentChanges::Edits(edits)) => !edits.is_empty(),
        Some(DocumentChanges::Operations(operations)) => !operations.is_empty(),
        None => false,
    };
    documents || edit.changes.as_ref().is_some_and(|c| c.values().any(|edits| !edits.is_empty()))
}

/// `GetRefactorEditHandler.getInlineEdit(params, context, unit)`; `None` when `command` isn't an
/// inline command.
pub async fn inline_edit(env: &Env<'_>, command: &str, ctx: &Context, params: &Value) -> Option<Value> {
    let description = match command {
        INLINE_METHOD => "inline method",
        INLINE_CONSTANT => "inline constant",
        INLINE_LOCAL_VARIABLE => "inline local variable",
        _ => return None,
    };
    let (status, changes) = match inline_changes(env, command, ctx).await {
        Ok(result) => result,
        Err(message) => return Some(json!({ "errorMessage": message })),
    };
    let edit = if status.has_fatal_error() {
        WorkspaceEdit::default()
    } else {
        super::edit::to_workspace_edit(env, &mut super::Change::Cu(changes)).await.unwrap_or_default()
    };
    if !has_changes(&edit) {
        return Some(json!({ "errorMessage": failure(description, &status) }));
    }
    if confirmation_supported() {
        let context = &params["context"];
        let inputs = [context["textDocument"].clone(), context["range"].clone(), json!(ctx.ast.text())];
        let messages = confirmation::messages(&status, false);
        if let Some(answer) = confirmation::check(command, description, &status, messages, &inputs, params["confirmationToken"].as_str()) {
            return Some(answer);
        }
    }
    Some(json!({ "edit": edit }))
}

fn failure(description: &str, status: &Status) -> String {
    format!("Failed to {description}. Reason:\n{}", confirmation::messages(status, true))
}

/// The conditions and changes of an inline refactoring, or why it can't start.
async fn inline_changes(env: &Env<'_>, command: &str, ctx: &Context) -> Result<(Status, Vec<CuChange>), String> {
    let (start, length) = (ctx.selection_offset, ctx.selection_length);
    match command {
        INLINE_METHOD => {
            let Some(mut refactoring) = InlineMethod::create(env, &ctx.ast, start, length).await else {
                return Err("Failed to inline method because the selection is not an inlineable method declaration or invocation.".to_owned());
            };
            let mut status = refactoring.check_initial_conditions(env).await;
            if status.has_fatal_error() {
                return Err(failure("inline method", &status));
            }
            let (conditions, changes) = refactoring.create_changes(env).await;
            status.merge(conditions);
            Ok((status, changes))
        }
        INLINE_CONSTANT => {
            let options = env.options(&ctx.ast.uri).await;
            let mut refactoring = InlineConstant::create(env, &ctx.ast, options, start, length).await.map_err(|s| failure("inline constant", &s))?;
            let references = refactoring.references(env).await;
            if references.is_empty() {
                return Err("Failed to inline constant because no references were found.".to_owned());
            }
            refactoring.set_remove_declaration(refactoring.is_declaration_selected());
            refactoring.set_replace_all_references(refactoring.is_declaration_selected());
            Ok((Status::ok(), refactoring.changes(env, &references).await))
        }
        _ => {
            let Some(declaration) = selected_variable(ctx) else {
                let status = checks::check_method_syntax_errors(start, length, ctx.root(), msg("InlineTempRefactoring_select_temp"));
                return Err(failure("inline local variable", &status));
            };
            if declaration.parent().is_some_and(|p| p.is(NodeKind::FieldDeclaration)) {
                return Err(failure("inline local variable", &Status::fatal(msg("InlineTemRefactoring_error_message_fieldsCannotBeInlined"))));
            }
            let refactoring = InlineTemp::new(ctx.ast.clone(), env.options(&ctx.ast.uri).await, declaration);
            let mut status = refactoring.check_initial_conditions();
            if status.has_fatal_error() {
                return Err(failure("inline local variable", &status));
            }
            if refactoring.references().is_empty() {
                return Err("Failed to inline local variable because no references were found.".to_owned());
            }
            let cu = refactoring.create_rewrite();
            let mut change = CuChange::rewrite(cu.rewrite).with_imports(cu.imports);
            status.merge(crate::refactoring::check_source::check_new_source(env, &mut change).await);
            let cu = refactoring.create_rewrite();
            Ok((status, vec![CuChange::rewrite(cu.rewrite).with_imports(cu.imports)]))
        }
    }
}

/// `TempDeclarationFinder.findTempDeclaration(cu, selectionOffset, selectionLength)`.
fn selected_variable(ctx: &Context) -> Option<Node<'_>> {
    let is_declaration = |n: &Node<'_>| matches!(n.kind(), NodeKind::VariableDeclarationFragment | NodeKind::SingleVariableDeclaration);
    let node = ctx.covering_node()?;
    if is_declaration(&node) {
        return Some(node);
    }
    if !node.is(NodeKind::SimpleName) {
        return None;
    }
    node.binding().filter(|b| b.is_variable())?.declaring_node().filter(is_declaration)
}

async fn edit_proposals(env: &Env<'_>, ctx: &Context, node: Node<'_>, out: &mut Vec<Proposal>) -> bool {
    if !node.is(NodeKind::SimpleName) {
        return false;
    }
    let Some(binding) = node.binding() else { return false };
    if binding.is_variable() {
        if binding.is_parameter() {
            return false;
        }
        if binding.is_field() {
            return inline_constant(ctx, binding, out);
        }
        let Some(decl) = binding.declaring_node() else { return false };
        if !decl.is(NodeKind::VariableDeclarationFragment) || !decl.parent().is_some_and(|p| p.is(NodeKind::VariableDeclarationStatement) && decl.location_is("fragments")) {
            return false;
        }
        return inline_local_variable(env, ctx, decl, out).await;
    }
    if binding.is_method() {
        return crate::refactoring::inline_method::inline_method_proposal(env, ctx, node, out).await;
    }
    false
}

struct InlineConstantChange {
    ast: std::sync::Arc<crate::semantic_ast::Ast>,
    offset: usize,
    length: usize,
}

#[tower_lsp::async_trait]
impl super::LazyChange for InlineConstantChange {
    async fn compute(&self, env: &Env<'_>) -> anyhow::Result<Vec<CuChange>> {
        let options = env.options(&self.ast.uri).await;
        let Ok(mut refactoring) = InlineConstant::create(env, &self.ast, options, self.offset, self.length).await else { return Ok(Vec::new()) };
        let references = refactoring.references(env).await;
        if references.is_empty() {
            return Ok(Vec::new());
        }
        refactoring.set_remove_declaration(refactoring.is_declaration_selected());
        refactoring.set_replace_all_references(refactoring.is_declaration_selected());
        Ok(refactoring.changes(env, &references).await)
    }
}

/// `RefactoringAvailabilityTesterCore.isInlineConstantAvailable`.
fn inline_constant(ctx: &Context, field: crate::semantic_ast::BindingRef<'_>, out: &mut Vec<Proposal>) -> bool {
    use crate::semantic_ast::modifier;
    let source = field.declaring_class().is_some_and(|c| c.is_from_source());
    if !source || field.modifiers() & modifier::STATIC == 0 || field.modifiers() & modifier::FINAL == 0 || field.is_enum_constant() {
        return false;
    }
    let label = messages::ls_action("InlineConstantRefactoringAction_label");
    let change = InlineConstantChange { ast: ctx.ast.clone(), offset: ctx.selection_offset, length: ctx.selection_length };
    out.push(Proposal::new(label, kind::REFACTOR_INLINE, relevance::INLINE_LOCAL, super::Change::Lazy(Box::new(change))));
    true
}

async fn inline_local_variable(env: &Env<'_>, ctx: &Context, decl: Node<'_>, out: &mut Vec<Proposal>) -> bool {
    let options = env.options(&ctx.ast.uri).await;
    let refactoring = InlineTemp::new(ctx.ast.clone(), options, decl);
    if !refactoring.check_initial_conditions().is_ok() {
        return false;
    }
    // A reference inside the initializer would be replaced by a copy of the
    // initializer containing itself; JDT rejects it as a compile error.
    if decl.child("initializer").is_some_and(|i| refactoring.references().iter().any(|r| i.is_ancestor_or_self_of(*r))) {
        return false;
    }
    let cu = refactoring.create_rewrite();
    let mut change = CuChange::rewrite(cu.rewrite).with_imports(cu.imports);
    if !crate::refactoring::check_source::check_new_source(env, &mut change).await.is_ok() || refactoring.references().is_empty() {
        return false;
    }
    let cu = refactoring.create_rewrite();
    let label = messages::ls_correction("QuickAssistProcessor_inline_local_description");
    out.push(Proposal::new(label, kind::REFACTOR_INLINE, relevance::INLINE_LOCAL, super::Change::Cu(vec![CuChange::rewrite(cu.rewrite).with_imports(cu.imports)])));
    true
}
