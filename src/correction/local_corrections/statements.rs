//! Ports of the statement and expression level fixes of
//! `LocalCorrectionsBaseSubProcessor` that `QuickFixProcessor.process`
//! dispatches to: `getUnnecessaryInstanceofProposal`,
//! `getUnnecessaryElseProposalsBase`, `getInterfaceExtendsClassProposalsBase`,
//! `getFallThroughProposals`, `removeDefaultCaseProposalBase`,
//! `getIllegalQualifiedEnumConstantLabelProposal`,
//! `getAssignmentHasNoEffectProposalsBase`,
//! `getUninitializedLocalVariableProposal`, `getUnqualifiedFieldAccessProposal`,
//! `getRemoveRedundantTypeArgumentsProposals`,
//! `getOverrideDefaultMethodProposal` and
//! `getDeprecatedFieldsToMethodsProposals`.

use std::sync::Arc;

use crate::correction::edit::Env;
use crate::correction::unresolved_elements::{create_parameter_proposal, find_field_in_hierarchy, is_control_statement_body, is_super_type, parent_type_binding, type_declaration};
use crate::correction::{kind, messages, relevance, Change, Context, CuChange, LazyChange, ProblemLocation, Proposal};
use crate::rewrite::import_rewrite::{DefaultContext, ImportRewrite};
use crate::rewrite::{ASTRewrite, RNode};
use crate::semantic_ast::problem as p;
use crate::semantic_ast::resolve::unparenthesed_expression;
use crate::semantic_ast::{modifier, Ast, BindingRef, Node, NodeId, NodeKind};

fn rewrite_proposal(label: impl Into<String>, relevance: i32, rw: ASTRewrite) -> Proposal {
    Proposal::new(label, kind::QUICK_FIX, relevance, Change::Cu(vec![CuChange::rewrite(rw)]))
}

fn is_default_case(case: Node<'_>) -> bool {
    case.is(NodeKind::SwitchCase) && case.list("expression").is_empty()
}

/// `getUnnecessaryInstanceofProposal`.
pub fn unnecessary_instanceof(ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(selected) = problem.covering_node(ctx.ast()) else { return };
    let curr = unparenthesed_expression(selected);
    if !curr.is(NodeKind::InstanceofExpression) {
        return;
    }
    let Some(left) = curr.child("leftOperand") else { return };
    let mut rw = ASTRewrite::new(ctx.ast.clone());
    let copy = rw.create_copy_target(left.id);
    let null = rw.new_node(NodeKind::NullLiteral);
    let expression = rw.new_infix_expression(copy, "!=", null);
    rw.replace(RNode::Orig(curr.id), Some(expression));
    let label = messages::correction("LocalCorrectionsSubProcessor_unnecessaryinstanceof_description");
    proposals.push(rewrite_proposal(label, relevance::UNNECESSARY_INSTANCEOF, rw));
}

/// `QuickAssistProcessorUtil.getCopyOfInner(rewrite, statement, toControlStatementBody)`.
pub(crate) fn copy_of_inner(rw: &mut ASTRewrite, statement: Node<'_>, to_control_statement_body: bool) -> Option<RNode> {
    if statement.is(NodeKind::Block) {
        let inner = statement.list("statements");
        match inner.len() {
            0 => None,
            1 => Some(rw.create_copy_target(inner[0].id)),
            _ => {
                if to_control_statement_body {
                    Some(rw.create_copy_target(statement.id))
                } else {
                    Some(rw.list_create_range_target(RNode::Orig(statement.id), "statements", inner[0].id, inner[inner.len() - 1].id, None, false))
                }
            }
        }
    } else {
        Some(rw.create_copy_target(statement.id))
    }
}

/// `getUnnecessaryElseProposalsBase`.
pub fn unnecessary_else(ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(selected) = problem.covering_node(ctx.ast()) else { return };
    let Some(mut parent) = selected.parent() else { return };
    if parent.is(NodeKind::ExpressionStatement) {
        let Some(grand) = parent.parent() else { return };
        parent = grand;
    }
    if !parent.is(NodeKind::IfStatement) {
        return;
    }
    let if_statement = parent;
    let Some(if_parent) = if_statement.parent() else { return };
    if !matches!(if_parent.kind(), NodeKind::Block | NodeKind::SwitchStatement) && !is_control_statement_body(if_statement) {
        return;
    }
    let Some(else_statement) = if_statement.child("elseStatement") else { return };
    let mut rw = ASTRewrite::new(ctx.ast.clone());
    let Some(placeholder) = copy_of_inner(&mut rw, else_statement, false) else { return };
    rw.remove(RNode::Orig(else_statement.id));
    if matches!(if_parent.kind(), NodeKind::Block | NodeKind::SwitchStatement) {
        rw.list_insert_after(RNode::Orig(if_parent.id), "statements", placeholder, RNode::Orig(if_statement.id));
    } else {
        let copy = rw.create_copy_target(if_statement.id);
        let block = rw.new_block(vec![copy, placeholder]);
        rw.replace(RNode::Orig(if_statement.id), Some(block));
    }
    let label = messages::correction("LocalCorrectionsSubProcessor_removeelse_description");
    proposals.push(rewrite_proposal(label, relevance::REMOVE_ELSE, rw));
}

/// `getInterfaceExtendsClassProposalsBase`.
pub fn interface_extends_class(ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(mut selected) = problem.covering_node(ctx.ast()) else { return };
    while let Some(parent) = selected.parent().filter(|p| p.kind().is_type()) {
        selected = parent;
    }
    if !selected.location_is("superclassType") {
        return;
    }
    let Some(type_decl) = selected.parent().filter(|p| p.is(NodeKind::TypeDeclaration)) else { return };
    {
        let mut rw = ASTRewrite::new(ctx.ast.clone());
        let placeholder = rw.create_move_target(selected.id);
        rw.list_insert_first(RNode::Orig(type_decl.id), "superInterfaceTypes", placeholder);
        let label = messages::correction("LocalCorrectionsSubProcessor_extendstoimplements_description");
        proposals.push(rewrite_proposal(label, relevance::CHANGE_EXTENDS_TO_IMPLEMENTS, rw));
    }
    {
        let mut rw = ASTRewrite::new(ctx.ast.clone());
        rw.set_simple(RNode::Orig(type_decl.id), "interface", Some("true"));
        let name = type_decl.child("name").map(|n| n.identifier()).unwrap_or_default();
        let label = messages::format(messages::correction("LocalCorrectionsSubProcessor_classtointerface_description"), &[&name]);
        proposals.push(rewrite_proposal(label, relevance::CHANGE_CLASS_TO_INTERFACE, rw));
    }
}

/// `getFallThroughProposals`.
pub fn fall_through(ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(selected) = problem.covering_node(ctx.ast()) else { return };
    if !selected.is(NodeKind::SwitchCase) || !selected.location_is("statements") {
        return;
    }
    let Some(parent) = selected.parent().filter(|p| p.is(NodeKind::SwitchStatement)) else { return };

    let mut rw = ASTRewrite::new(ctx.ast.clone());
    let statement = rw.new_node(NodeKind::BreakStatement);
    rw.list_insert_before(RNode::Orig(parent.id), "statements", statement, RNode::Orig(selected.id));
    let label = messages::correction("LocalCorrectionsSubProcessor_insert_break_statement");
    proposals.push(rewrite_proposal(label, relevance::INSERT_BREAK_STATEMENT, rw));

    if problem.problem_id == p::IllegalFallthroughToPattern {
        return;
    }
    let mut rw = ASTRewrite::new(ctx.ast.clone());
    rw.set_no_comment_source_ranges();
    let comment = rw.create_string_placeholder("//$FALL-THROUGH$", NodeKind::EmptyStatement);
    rw.list_insert_before(RNode::Orig(parent.id), "statements", comment, RNode::Orig(selected.id));
    let label = messages::correction("LocalCorrectionsSubProcessor_insert_fall_through");
    proposals.push(rewrite_proposal(label, relevance::INSERT_FALL_THROUGH, rw));
}

/// `removeDefaultCaseProposalBase`.
pub fn remove_default_case(ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(selected) = problem.covering_node(ctx.ast()) else { return };
    if !is_default_case(selected) {
        return;
    }
    let Some(parent) = selected.parent().filter(|p| matches!(p.kind(), NodeKind::SwitchStatement | NodeKind::SwitchExpression)) else { return };
    let statements = parent.list("statements");
    let Some(index) = statements.iter().position(|s| s.id == selected.id) else { return };
    let mut rw = ASTRewrite::new(ctx.ast.clone());
    rw.list_remove(RNode::Orig(parent.id), "statements", RNode::Orig(statements[index].id));
    if let Some(next) = statements.get(index + 1) {
        rw.list_remove(RNode::Orig(parent.id), "statements", RNode::Orig(next.id));
    }
    let label = messages::correction("LocalCorrectionsSubProcessor_remove_default_case_description");
    proposals.push(rewrite_proposal(label, relevance::ADD_MISSING_DEFAULT_CASE, rw));
}

/// `getIllegalQualifiedEnumConstantLabelProposal`.
pub fn illegal_qualified_enum_constant_label(ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(covering) = problem.covering_node(ctx.ast()) else { return };
    let curr = unparenthesed_expression(covering);
    if !curr.is(NodeKind::QualifiedName) {
        return;
    }
    let Some(simple_name) = curr.child("name") else { return };
    let mut rw = ASTRewrite::new(ctx.ast.clone());
    let copy = rw.copy_subtree(RNode::Orig(simple_name.id));
    rw.replace(RNode::Orig(covering.id), Some(copy));
    let identifier = simple_name.identifier();
    let label = messages::format(messages::correction("LocalCorrectionsSubProcessor_replace_with_unqualified_enum_constant"), &[&identifier]);
    proposals.push(rewrite_proposal(label, relevance::REPLACE_WITH_UNQUALIFIED_ENUM_CONSTANT, rw));
}

/// `createNoSideEffectProposal`.
fn no_side_effect_proposal(ctx: &Context, name: Node<'_>, field: BindingRef<'_>, label: &str, relevance: i32) -> Proposal {
    let mut rw = ASTRewrite::new(ctx.ast.clone());
    let qualifier = if field.modifiers() & modifier::STATIC != 0 {
        let declaring = field.declaring_class().map(type_declaration);
        rw.new_simple_name(declaring.map(|d| d.name()).unwrap_or_default())
    } else {
        rw.new_this_expression()
    };
    let copy = rw.create_copy_target(name.id);
    let access = rw.new_field_access(qualifier, copy);
    rw.replace(RNode::Orig(name.id), Some(access));
    rewrite_proposal(label, relevance, rw)
}

/// `getAssignmentHasNoEffectProposalsBase`.
pub fn assignment_has_no_effect(ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(selected) = problem.covering_node(ctx.ast()) else { return };
    if !selected.is(NodeKind::Assignment) {
        return;
    }
    let (Some(assigned), Some(expression)) = (selected.child("leftHandSide"), selected.child("rightHandSide")) else { return };
    let lhs_simple = assigned.is(NodeKind::SimpleName);
    let rhs_simple = expression.is(NodeKind::SimpleName);
    if !lhs_simple && !rhs_simple {
        return;
    }
    let binding = if lhs_simple { assigned.binding() } else { expression.binding() };
    let Some(binding) = binding.filter(|b| b.is_variable()) else { return };
    let Some(type_binding) = parent_type_binding(selected) else { return };
    let Some(field) = find_field_in_hierarchy(type_binding, binding.name()) else { return };
    if field.declaring_class() != Some(type_binding) && field.modifiers() & modifier::PRIVATE != 0 {
        return;
    }
    if binding != field {
        if lhs_simple {
            let label = messages::correction("LocalCorrectionsSubProcessor_qualify_left_hand_side_description");
            proposals.push(no_side_effect_proposal(ctx, assigned, field, label, relevance::QUALIFY_LHS));
        }
        if rhs_simple {
            let label = messages::correction("LocalCorrectionsSubProcessor_qualify_right_hand_side_description");
            proposals.push(no_side_effect_proposal(ctx, expression, field, label, relevance::QUALIFY_RHS));
        }
    }
    if binding == field {
        // `ASTResolving.findParentBodyDeclaration(selectedNode) instanceof MethodDeclaration`
        let body = selected.ancestors().find(|a| a.kind().is_body_declaration());
        if body.is_some_and(|b| b.is(NodeKind::MethodDeclaration)) {
            let simple = if lhs_simple { assigned } else { expression };
            proposals.push(create_parameter_proposal(ctx, simple));
        }
    }
}

/// `ASTNodeFactory.newDefaultExpression(ast, type)` for a type without a declaration context.
fn new_default_expression(rw: &mut ASTRewrite, typ: BindingRef<'_>) -> Option<RNode> {
    if typ.is_primitive() {
        return match typ.name() {
            "boolean" => {
                let n = rw.new_node(NodeKind::BooleanLiteral);
                Some(rw.put_simple(n, "booleanValue", "false"))
            }
            "void" => None,
            _ => Some(rw.new_number_literal("0")),
        };
    }
    Some(rw.new_node(NodeKind::NullLiteral))
}

/// `getUninitializedLocalVariableProposal`.
pub fn uninitialized_local_variable(ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(selected) = problem.covering_node(ctx.ast()) else { return };
    if !selected.kind().is_name() {
        return;
    }
    let Some(binding) = selected.binding().filter(|b| b.is_variable()) else { return };
    let Some(fragment) = binding.declaring_node().filter(|n| n.is(NodeKind::VariableDeclarationFragment) && std::ptr::eq(n.ast, ctx.ast())) else { return };
    if fragment.child("initializer").is_some() {
        return;
    }
    let Some(var_type) = binding.var_type() else { return };
    let mut rw = ASTRewrite::new(ctx.ast.clone());
    let Some(expression) = new_default_expression(&mut rw, var_type) else { return };
    rw.set(RNode::Orig(fragment.id), "initializer", Some(expression));
    let label = messages::correction("LocalCorrectionsSubProcessor_uninitializedvariable_description");
    proposals.push(rewrite_proposal(label, relevance::INITIALIZE_VARIABLE, rw));
}

/// `CodeStyleFixCore.getUnqualifiedFieldAccessResolveOperation` /
/// `getThisExpressionQualifier`: `Some("")` for `this`, `Some(outer)` for
/// `Outer.this`, `None` when the field cannot be qualified.
fn this_expression_qualifier(imports: &mut ImportRewrite, declaring_class: BindingRef<'_>, name: Node<'_>) -> Option<String> {
    let parent_type = parent_type_binding(name);
    let mut curr = parent_type;
    while let Some(c) = curr.filter(|c| !is_super_type(declaring_class, *c)) {
        curr = c.declaring_class();
    }
    if curr.is_none() {
        let declaration = type_declaration(declaring_class);
        curr = parent_type;
        while let Some(c) = curr.filter(|c| !is_super_type(declaration, *c)) {
            curr = c.declaring_class();
        }
    }
    if curr != parent_type {
        let curr = curr?;
        if curr.is_anonymous() {
            return None;
        }
        Some(imports.add_import_binding(curr, &DefaultContext))
    } else {
        Some(String::new())
    }
}

/// `getUnqualifiedFieldAccessProposal`.
pub async fn unqualified_field_access(env: &Env<'_>, ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(mut selected) = problem.covering_node(ctx.ast()) else { return };
    while selected.is(NodeKind::QualifiedName) {
        let Some(qualifier) = selected.child("qualifier") else { return };
        selected = qualifier;
    }
    if !selected.is(NodeKind::SimpleName) {
        return;
    }
    let Some(binding) = selected.binding().filter(|b| b.is_variable()) else { return };
    let Some(declaring) = binding.declaring_class() else { return };
    let options = env.options(&ctx.ast.uri).await;
    let mut imports = ImportRewrite::create_for_corrections(ctx.ast.clone(), &options);
    let Some(replacement) = this_expression_qualifier(&mut imports, declaring, selected) else { return };
    let mut rw = ASTRewrite::new(ctx.ast.clone());
    let this = rw.new_this_expression();
    if !replacement.is_empty() {
        let qualifier = rw.new_name(&replacement);
        rw.put_child(this, "qualifier", qualifier);
    }
    let moved = rw.create_move_target(selected.id);
    let access = rw.new_field_access(this, moved);
    rw.replace(RNode::Orig(selected.id), Some(access));
    let name_label = selected.identifier();
    let qualifier_label = if replacement.is_empty() { "this".to_owned() } else { format!("{replacement}.this") };
    let label = messages::format(messages::fix("CodeStyleFix_QualifyWithThis_description"), &[&name_label, &qualifier_label]);
    proposals.push(Proposal::new(label, kind::QUICK_FIX, relevance::ADD_FIELD_QUALIFIER, Change::Cu(vec![CuChange::rewrite(rw).with_imports(imports)])));
}

/// `TypeParametersFixCore.createRemoveRedundantTypeArgumentsFix` /
/// `getRemoveRedundantTypeArgumentsProposals`.
pub fn remove_redundant_type_arguments(ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(selected) = problem.covering_node(ctx.ast()) else { return };
    let target = std::iter::once(selected).chain(selected.ancestors()).find(|n| match n.kind() {
        NodeKind::ParameterizedType => true,
        NodeKind::MethodInvocation | NodeKind::SuperMethodInvocation => !n.list("typeArguments").is_empty(),
        _ => false,
    });
    let Some(target) = target else { return };
    let mut rw = ASTRewrite::new(ctx.ast.clone());
    for argument in target.list("typeArguments") {
        rw.list_remove(RNode::Orig(target.id), "typeArguments", RNode::Orig(argument.id));
    }
    let label = messages::fix("TypeParametersFix_remove_redundant_type_arguments_description").to_owned();
    proposals.push(rewrite_proposal(label, relevance::REMOVE_REDUNDANT_TYPE_ARGUMENTS, rw));
}

/// `getDeprecatedFieldsToMethodsProposals`.
pub async fn deprecated_fields_to_methods(env: &Env<'_>, ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(selected) = problem.covering_node(ctx.ast()) else { return };
    if !selected.kind().is_name() {
        return;
    }
    let Some(binding) = selected.binding().filter(|b| b.is_variable() && b.is_field()) else { return };
    let Some(declaring) = binding.declaring_class() else { return };
    let key = format!("{}.{}", type_declaration(declaring).qualified_name(), binding.name());
    let (type_name, method_name) = match key.as_str() {
        "java.util.Collections.EMPTY_MAP" => ("java.util.Collections", "emptyMap"),
        "java.util.Collections.EMPTY_SET" => ("java.util.Collections", "emptySet"),
        "java.util.Collections.EMPTY_LIST" => ("java.util.Collections", "emptyList"),
        _ => return,
    };
    let options = env.options(&ctx.ast.uri).await;
    let mut imports = ImportRewrite::create_for_corrections(ctx.ast.clone(), &options);
    let mut rw = ASTRewrite::new(ctx.ast.clone());
    let qualified = imports.add_import(type_name, &DefaultContext);
    let qualifier = rw.new_name(&qualified);
    let invocation = rw.new_method_invocation(Some(qualifier), method_name, Vec::new());
    rw.replace(RNode::Orig(selected.id), Some(invocation));
    let shown = format!("{qualified}.{method_name}()");
    let label = messages::format(messages::correction("LocalCorrectionsSubProcessor_replacefieldaccesswithmethod_description"), &[&shown]);
    proposals.push(Proposal::new(label, kind::QUICK_FIX, relevance::REPLACE_FIELD_ACCESS_WITH_METHOD, Change::Cu(vec![CuChange::rewrite(rw).with_imports(imports)])));
}

/// `getOverrideDefaultMethodProposal`.
pub fn override_default_method(ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(selected) = problem.covering_node(ctx.ast()) else { return };
    if !selected.location_is("name") {
        return;
    }
    let Some(type_node) = selected.parent().filter(|n| matches!(n.kind(), NodeKind::TypeDeclaration | NodeKind::EnumDeclaration)) else { return };
    let Some(type_binding) = type_node.binding() else { return };
    let args = &problem.arguments;
    let split = |s: &str| -> Vec<String> { if s.is_empty() { Vec::new() } else { s.split(", ").map(str::to_owned).collect() } };
    if problem.problem_id == p::DuplicateInheritedDefaultMethods {
        if args.len() < 5 {
            return;
        }
        add_override_proposal(ctx, type_node, type_binding, &args[0], &split(&args[1]), &args[3], proposals);
        add_override_proposal(ctx, type_node, type_binding, &args[0], &split(&args[2]), &args[4], proposals);
    } else if problem.problem_id == p::InheritedDefaultMethodConflictsWithOtherInherited {
        if args.len() < 3 {
            return;
        }
        let arg0 = &args[0];
        let (Some(l), Some(r)) = (arg0.find('('), arg0.find(')')) else { return };
        if r < l {
            return;
        }
        let method_name = &arg0[..l];
        let parameters = split(&arg0[l + 1..r]);
        add_override_proposal(ctx, type_node, type_binding, method_name, &parameters, &args[1], proposals);
        add_override_proposal(ctx, type_node, type_binding, method_name, &parameters, &args[2], proposals);
    }
}

/// `Bindings.findMethodWithDeclaredParameterTypesInType`.
fn method_with_declared_parameters<'a>(typ: BindingRef<'a>, name: &str, parameters: &[String]) -> Option<BindingRef<'a>> {
    let typ = if typ.declared_methods().is_some() { typ } else { typ.type_declaration().unwrap_or(typ) };
    typ.declared_methods().unwrap_or_default().into_iter().find(|m| {
        if m.name() != name {
            return false;
        }
        let declared = m.method_declaration().unwrap_or(*m).parameter_types();
        declared.len() == parameters.len()
            && declared.iter().zip(parameters).all(|(d, wanted)| {
                let erased = d.erasure().unwrap_or(*d);
                let wanted = wanted.split('<').next().unwrap_or(wanted);
                erased.qualified_name() == wanted || d.qualified_name() == wanted || erased.name() == wanted
            })
    })
}

fn add_override_proposal(ctx: &Context, type_node: Node<'_>, type_binding: BindingRef<'_>, method_name: &str, parameters: &[String], super_type: &str, proposals: &mut Vec<Proposal>) {
    let super_type = super_type.split('<').next().unwrap_or(super_type);
    let Some(super_binding) = crate::correction::type_mismatch::bindings::find_type_in_hierarchy(type_binding, super_type) else { return };
    let Some(to_override) = method_with_declared_parameters(super_binding, method_name, parameters) else { return };
    let modifiers = to_override.modifiers();
    let super_name = super_binding.name();
    let label = if modifiers & modifier::DEFAULT != 0 {
        messages::format(messages::correction("LocalCorrectionsSubProcessor_override_default_method_description"), &[super_name])
    } else if modifiers & modifier::ABSTRACT != 0 {
        messages::format(messages::correction("LocalCorrectionsSubProcessor_implement_method_description"), &[super_name])
    } else {
        messages::format(messages::correction("LocalCorrectionsSubProcessor_override_method_description"), &[super_name])
    };
    proposals.push(Proposal::new(
        label,
        kind::QUICK_FIX,
        relevance::OVERRIDE_DEFAULT_METHOD,
        Change::Lazy(Box::new(OverrideMethod { ast: ctx.ast.clone(), declaration: type_node.id, method_key: to_override.key().to_owned() })),
    ));
}

struct OverrideMethod {
    ast: Arc<Ast>,
    declaration: NodeId,
    method_key: String,
}

#[tower_lsp::async_trait]
impl LazyChange for OverrideMethod {
    async fn compute(&self, env: &Env<'_>) -> anyhow::Result<Vec<CuChange>> {
        let method = self.ast.binding_by_key(&self.method_key).ok_or_else(|| anyhow::anyhow!("method binding gone"))?;
        Ok(vec![crate::features::overrides::operation::create_unimplemented(env, self.ast.clone(), self.declaration, &[method]).await?])
    }
}
