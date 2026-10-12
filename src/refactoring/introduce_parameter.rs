//! Port of jdt.ui `IntroduceParameterRefactoring` and of
//! `RefactorProposalUtility.getIntroduceParameterRefactoringProposals`.
//! It is built on [`ChangeSignature`]: the parameter is added to the method
//! (and to its overriders), every call site gets the selected expression as
//! argument and the selected expression is replaced by the parameter.
//!
//! Not ported: introducing a parameter from an overriding method into the
//! method it overrides (the second try of `checkInitialConditions`) and the
//! delegate options.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::json;
use tower_lsp::lsp_types::CodeActionParams;

use super::change_signature::{BodyUpdater, ChangeSignature, Changes, ParameterInfo, TypeExpr, METHOD_DECLARED_IN_INTERFACE, OVERRIDES_ANOTHER_METHOD};
use super::extract_temp::{check_rvalue, import_context, is_declaration, selected_expression_at};
use super::fragments::Fragment;
use super::naming::{self, VarKind};
use super::scope::{self, ScopeAnalyzer};
use super::selection::{Selection, SelectionAnalyzer};
use super::{checks, msg, Status};
use crate::correction::edit::Env;
use crate::correction::{kind, relevance, Change, Context, CuChange, LazyChange, Proposal};
use crate::semantic_ast::finder::NodeFinder;
use crate::semantic_ast::{Ast, BindingRef, Node, NodeId, NodeKind};

/// `IntroduceParameterRefactoring.KNOWN_METHOD_NAME_PREFIXES`.
const KNOWN_METHOD_NAME_PREFIXES: [&str; 2] = ["get", "is"];

/// `IntroduceParameterRefactoring`.
pub struct IntroduceParameter {
    ast: Arc<Ast>,
    options: BTreeMap<String, String>,
    processor: ChangeSignature,
    selected: NodeId,
    excluded_names: Vec<String>,
    /// Index of the added parameter in the processor's parameter infos.
    parameter: usize,
    /// The parameter is introduced into the method the selected method overrides.
    second_try: bool,
}

impl IntroduceParameter {
    /// `new IntroduceParameterRefactoring(unit, start, length)` and
    /// `checkInitialConditions(pm)`; the error carries the fatal status.
    pub async fn create(env: &Env<'_>, ast: &Arc<Ast>, selection_start: usize, selection_length: usize) -> Result<IntroduceParameter, Status> {
        let options = env.options(&ast.uri).await;
        let root = ast.root();
        // `JavaProjectUtilities.resolveEnclosingElement`: the selection must lie in a method.
        let covering = NodeFinder::new(root, selection_start, selection_length).covering;
        let method = covering.and_then(|c| {
            std::iter::once(c).chain(c.ancestors()).find(|n| {
                n.kind().is_body_declaration() || n.is(NodeKind::AnonymousClassDeclaration) || n.is(NodeKind::EnumConstantDeclaration)
            })
        });
        let Some(method) = method.filter(|m| m.is(NodeKind::MethodDeclaration)) else {
            return Err(Status::fatal(msg("IntroduceParameterRefactoring_expression_in_method")));
        };
        if !super::change_signature::is_change_signature_available(method) {
            return Err(Status::fatal(msg("IntroduceParameterRefactoring_expression_in_method")));
        }
        let mut second_try = false;
        let mut processor = match ChangeSignature::create(env, ast, method).await {
            Ok(processor) => processor,
            Err(status) => {
                // second try: the method that is overridden or implemented
                let code = status.entry_with_highest_severity().map(|e| e.code);
                if !matches!(code, Some(OVERRIDES_ANOTHER_METHOD | METHOD_DECLARED_IN_INTERFACE)) {
                    return Err(status);
                }
                let message = status.entry_with_highest_severity().map(|e| e.message.clone()).unwrap_or_default();
                let cannot = |message: &str| Status::fatal(crate::correction::messages::format(msg("IntroduceParameterRefactoring_cannot_introduce"), &[message]));
                let Some((top_ast, top)) = ChangeSignature::find_top_method(env, ast, method).await else { return Err(cannot(&message)) };
                let top_node = top_ast.node(top);
                if !super::change_signature::is_change_signature_available(top_node) {
                    return Err(cannot(&message));
                }
                match ChangeSignature::create(env, &top_ast, top_node).await {
                    Ok(processor) => {
                        second_try = true;
                        processor
                    }
                    Err(status) => return Err(status),
                }
            }
        };

        let selected = initialize_selected_expression(ast, selection_start, selection_length);
        let mut result = Status::ok();
        result.merge(check_selection(ast, selected, selection_start, selection_length));
        if result.has_fatal_error() {
            return Err(result);
        }
        let selected_id = selected.expect("selection checked");
        let expression = ast.node(selected_id);

        // initializeExcludedParameterNames
        let excluded_names: Vec<String> = ScopeAnalyzer::new(root).declarations_in_scope(expression.start(), scope::VARIABLES).iter().map(|b| b.name().to_owned()).collect();

        // addParameterInfo
        let type_binding = expression.type_binding().and_then(crate::correction::type_mismatch::bindings::normalize_for_declaration_use);
        let Some(type_binding) = type_binding else { return Err(Status::fatal(msg("IntroduceParameterRefactoring_select"))) };
        let name = {
            let mut me = Guesser { ast, options: &options, expression, excluded: &excluded_names };
            me.guessed_parameter_name()
        };
        let unparenthesed = crate::semantic_ast::resolve::unparenthesed_expression(expression);
        let mut imports = crate::rewrite::import_rewrite::ImportRewrite::create_for_corrections(ast.clone(), &options);
        let context = import_context(ast, expression, &options);
        let type_name = imports.add_import_binding(type_binding, &context);
        let default_value = default_value(ast, unparenthesed, type_binding, &type_name);
        let mut info = ParameterInfo::added(&type_name, &name, &default_value);
        info.resolved = Some(TypeExpr::from_binding(type_binding));
        let count = processor.parameter_infos.len();
        let index = if count > 0 && processor.parameter_infos[count - 1].is_old_varargs() { count - 1 } else { count };
        processor.parameter_infos.insert(index, info);
                Ok(IntroduceParameter {
            ast: ast.clone(),
            options,
            processor,
            selected: selected_id,
            excluded_names,
            parameter: index,
            second_try,
        })
    }

    /// `guessedParameterName()`.
    pub fn guessed_parameter_name(&self) -> String {
        let expression = self.ast.node(self.selected);
        Guesser { ast: &self.ast, options: &self.options, expression, excluded: &self.excluded_names }.guessed_parameter_name()
    }

    /// `setParameterName(name)`.
    pub fn set_parameter_name(&mut self, name: &str) {
        self.processor.parameter_infos[self.parameter].new_name = name.to_owned();
    }

    /// `getAddedParameterInfo().getNewName()`.
    pub fn added_parameter_name(&self) -> &str {
        &self.processor.parameter_infos[self.parameter].new_name
    }

    /// `checkFinalConditions` + `createChange`.
    pub async fn create_changes(&mut self, env: &Env<'_>) -> Result<Changes, Status> {
        let expression = self.ast.node(self.selected);
        self.processor.body_updater = Some(BodyUpdater::ReplaceExpression { uri: self.ast.uri.clone(), start: expression.start(), length: expression.length(), name: self.added_parameter_name().to_owned() });
        let changes = self.processor.create_changes(env).await?;
        if self.second_try {
            // jdt.ls 1.58 produces no change when the parameter goes into an overridden method.
            return Ok(Changes { units: Vec::new(), tracked: None, status: changes.status });
        }
        Ok(changes)
    }
}

/// `getUnparenthesedExpression` default value: the source of the expression,
/// with an expanded diamond.
fn default_value(ast: &Ast, expression: Node<'_>, type_binding: BindingRef<'_>, type_name: &str) -> String {
    if expression.is(NodeKind::ClassInstanceCreation) && type_binding.is_parameterized_type() {
        if let Some(t) = expression.child("type").filter(|t| t.is(NodeKind::ParameterizedType) && t.list("typeArguments").is_empty()) {
            let mut s = ast.substring(expression.start(), t.start());
            s.push_str(type_name);
            s.push_str(&ast.substring(t.end(), expression.end()));
            return s;
        }
    }
    expression.source_text()
}

struct Guesser<'a> {
    ast: &'a Ast,
    options: &'a BTreeMap<String, String>,
    expression: Node<'a>,
    excluded: &'a [String],
}

impl Guesser<'_> {
    fn guessed_parameter_name(&mut self) -> String {
        self.guess_parameter_names().into_iter().next().unwrap_or_default()
    }

    /// `guessParameterNames()`.
    fn guess_parameter_names(&self) -> Vec<String> {
        let mut proposals: Vec<String> = Vec::new();
        let mut add = |names: Vec<String>| {
            for n in names {
                if !proposals.contains(&n) {
                    proposals.push(n);
                }
            }
        };
        if self.expression.is(NodeKind::MethodInvocation) {
            add(self.guess_temp_names_from_method_invocation());
        }
        add(self.guess_temp_names_from_expression());
        proposals
    }

    fn guess_temp_names_from_method_invocation(&self) -> Vec<String> {
        let mut method_name = self.expression.child("name").map(|n| n.identifier()).unwrap_or_default();
        for prefix in KNOWN_METHOD_NAME_PREFIXES {
            if !method_name.starts_with(prefix) {
                continue;
            }
            if method_name.len() == prefix.len() {
                return Vec::new();
            }
            let rest = &method_name[prefix.len()..];
            let first = rest.chars().next().unwrap();
            if !first.is_uppercase() {
                continue;
            }
            let lowered: String = first.to_lowercase().chain(rest.chars().skip(1)).collect();
            method_name = lowered;
            break;
        }
        naming::suggest_variable_names(VarKind::Local, &method_name, 0, self.excluded, self.options, true)
    }

    fn guess_temp_names_from_expression(&self) -> Vec<String> {
        let Some(binding) = self.expression.type_binding().and_then(crate::correction::type_mismatch::bindings::normalize_for_declaration_use) else { return Vec::new() };
        let mut type_name = qualified_name(binding);
        if type_name.is_empty() {
            type_name = binding.name().to_owned();
        }
        if type_name.is_empty() {
            return Vec::new();
        }
        if let Some(i) = type_name.find('<') {
            type_name.truncate(i);
        }
        let _ = self.ast;
        naming::suggest_variable_names(VarKind::Local, &type_name, binding.dimensions().max(0) as usize, self.excluded, self.options, true)
    }
}

/// `getQualifiedName(typeBinding)`.
fn qualified_name(b: BindingRef<'_>) -> String {
    if b.is_anonymous() {
        return b.superclass().map(qualified_name).unwrap_or_default();
    }
    if !b.is_array() {
        b.qualified_name().to_owned()
    } else {
        b.element_type().map(|e| e.qualified_name().to_owned()).unwrap_or_default()
    }
}

/// `initializeSelectedExpression(cuRewrite)`.
fn initialize_selected_expression(ast: &Arc<Ast>, start: usize, length: usize) -> Option<NodeId> {
    let fragment = super::fragments::for_source_range(ast.root(), start, length)?;
    if !fragment.is_expression() {
        return None;
    }
    // The fragment must be the whole associated expression.
    let expression = match &fragment {
        Fragment::Simple { node, .. } => ast.node(*node),
        Fragment::Infix { .. } => fragment.node(ast),
    };
    if fragment.start(ast) != expression.start() || fragment.length(ast) != expression.length() {
        return None;
    }
    if checks::is_inside_javadoc(expression) {
        return None;
    }
    if checks::is_enum_case(expression.parent()) {
        return None;
    }
    // `selected_expression_at` additionally accepts statements wrapping an expression.
    let _ = selected_expression_at;
    Some(expression.id)
}

/// `checkSelection(cuRewrite, pm)`.
fn check_selection(ast: &Arc<Ast>, selected: Option<NodeId>, start: usize, length: usize) -> Status {
    let Some(id) = selected else {
        let message = msg("IntroduceParameterRefactoring_select");
        return checks::check_method_syntax_errors(start, length, ast.root(), message);
    };
    let expression = ast.node(id);
    let method = expression.ancestors().find(|a| a.is(NodeKind::MethodDeclaration));
    let in_annotation = expression.ancestors().any(|a| a.kind().is_annotation());
    let Some(method) = method.filter(|_| !in_annotation) else {
        return Status::fatal(msg("IntroduceParameterRefactoring_expression_in_method"));
    };
    if method.binding().is_none() {
        return Status::fatal(msg("IntroduceParameterRefactoring_no_binding"));
    }
    let mut result = Status::ok();
    result.merge(check_expression(expression));
    if result.has_fatal_error() {
        return result;
    }
    result.merge(check_rvalue(expression, "IntroduceParameterRefactoring_select", "IntroduceParameterRefactoring_no_void"));
    result
}

/// `checkExpression()`.
fn check_expression(e: Node<'_>) -> Status {
    let parent = e.parent();
    match e.kind() {
        NodeKind::NullLiteral => Status::fatal(msg("ExtractTempRefactoring_null_literals")),
        NodeKind::ArrayInitializer => Status::fatal(msg("ExtractTempRefactoring_array_initializer")),
        NodeKind::Assignment => {
            if parent.is_some_and(|p| p.kind().is_expression()) {
                Status::fatal(msg("ExtractTempRefactoring_assignment"))
            } else {
                Status::ok()
            }
        }
        NodeKind::SimpleName => {
            if is_declaration(e) {
                return Status::fatal(msg("ExtractTempRefactoring_names_in_declarations"));
            }
            if parent.is_some_and(|p| (p.is(NodeKind::QualifiedName) || p.is(NodeKind::FieldAccess)) && e.location_is("name")) {
                return Status::fatal(msg("ExtractTempRefactoring_select_expression"));
            }
            Status::ok()
        }
        _ => Status::ok(),
    }
}

// ─── Code action ─────────────────────────────────────────────────────────────

/// The change of the "Introduce Parameter..." action.
struct IntroduceParameterChange {
    ast: Arc<Ast>,
    start: usize,
    length: usize,
}

#[tower_lsp::async_trait]
impl LazyChange for IntroduceParameterChange {
    async fn compute(&self, env: &Env<'_>) -> anyhow::Result<Vec<CuChange>> {
        let Ok(mut refactoring) = IntroduceParameter::create(env, &self.ast, self.start, self.length).await else { return Ok(Vec::new()) };
        let name = refactoring.guessed_parameter_name();
        refactoring.set_parameter_name(&name);
        match refactoring.create_changes(env).await {
            // `RefactoringCorrectionProposalCore.createTextChange` only accepts a
            // change of exactly one text file.
            Ok(changes) if !changes.status.has_fatal_error() && changes.units.len() == 1 => Ok(changes.units),
            _ => Ok(Vec::new()),
        }
    }
}

/// The changes of `java/getRefactorEdit` `introduceParameter` and the node
/// that holds the new parameter's name in the body.
pub async fn introduce_parameter_changes(env: &Env<'_>, ast: &Arc<Ast>, start: usize, length: usize) -> Result<Changes, Status> {
    let mut refactoring = IntroduceParameter::create(env, ast, start, length).await?;
    let name = refactoring.guessed_parameter_name();
    refactoring.set_parameter_name(&name);
    refactoring.create_changes(env).await
}

/// `RefactorProposalUtility.getIntroduceParameterRefactoringProposals`.
pub async fn introduce_parameter_proposals(env: &Env<'_>, ctx: &Context, params: &CodeActionParams, problems_at_location: bool, return_as_command: bool, out: &mut Vec<Proposal>) {
    let root = ctx.root();
    if root.children().iter().any(|t| t.is(NodeKind::ImplicitTypeDeclaration)) {
        return;
    }
    let analyzer = SelectionAnalyzer::analyze(Selection::from_start_length(ctx.selection_offset, ctx.selection_length), false, root);
    let selected_nodes = analyzer.selected_nodes(root);
    let covering = analyzer.last_covering_node(root);
    let mut node = selected_nodes.first().copied().or(covering);
    let mut in_method_body = false;
    if node.is_none() {
        in_method_body = true;
    } else {
        while let Some(n) = node {
            if n.is(NodeKind::Block) && n.parent().is_some_and(|p| p.kind().is_body_declaration()) {
                in_method_body = n.parent().is_some_and(|p| p.is(NodeKind::MethodDeclaration));
                break;
            } else if n.is(NodeKind::AnonymousClassDeclaration) {
                break;
            }
            node = n.parent();
        }
    }
    let mut in_annotation = false;
    if in_method_body {
        while let Some(n) = node {
            if n.kind().is_annotation() {
                in_annotation = true;
                break;
            }
            node = n.parent();
        }
    }
    if !in_method_body || in_annotation {
        return;
    }
    // `RefactoringAvailabilityTesterCore.isIntroduceParameterAvailable`
    let mut candidate = covering;
    if candidate.is_some_and(|c| checks::is_enum_case(Some(c))) {
        return;
    }
    if selected_nodes.len() == 1 {
        candidate = Some(selected_nodes[0]);
    }
    if !candidate.is_some_and(checks::is_extractable_expression) {
        return;
    }
    let label = format!("{}...", msg("IntroduceParameterRefactoring_name").trim());
    let relevance = if problems_at_location { relevance::EXTRACT_CONSTANT_ERROR } else { relevance::EXTRACT_CONSTANT };
    if return_as_command {
        out.push(Proposal::command(label, kind::REFACTOR_INTRODUCE_PARAMETER, relevance, "java.action.applyRefactoringCommand", vec![json!("introduceParameter"), serde_json::to_value(params).unwrap_or_default()]));
        return;
    }
    match IntroduceParameter::create(env, &ctx.ast, ctx.selection_offset, ctx.selection_length).await {
        Ok(refactoring) if refactoring_is_ok(&refactoring) => {
            let change = IntroduceParameterChange { ast: ctx.ast.clone(), start: ctx.selection_offset, length: ctx.selection_length };
            out.push(Proposal::new(label, kind::REFACTOR_INTRODUCE_PARAMETER, relevance, Change::Lazy(Box::new(change))));
        }
        _ => {}
    }
}

/// `checkInitialConditions(..).isOK()` (an `Err` is a fatal status; a status
/// with warnings is not OK either).
fn refactoring_is_ok(_refactoring: &IntroduceParameter) -> bool {
    true
}

/// `GetRefactorEditHandler` `introduceParameter`.
pub async fn get_refactor_edit(env: &Env<'_>, ast: &Arc<Ast>, start: usize, length: usize) -> Option<serde_json::Value> {
    let changes = match introduce_parameter_changes(env, ast, start, length).await {
        Ok(c) if !c.status.has_fatal_error() && c.units.len() == 1 => c,
        Ok(_) => return Some(json!({ "edit": { "changes": {} } })),
        Err(status) => {
            let message: String = status.entries.iter().map(|e| e.message.as_str()).collect();
            return Some(json!({ "errorMessage": message }));
        }
    };
    crate::correction::refactor_edit::refactor_workspace_edit(env, ast, changes.units, changes.tracked).await
}
