//! Ports of `getObjectReferenceProposal`, `getVariableReferenceProposal` and
//! `getNewObjectProposal` of `LocalCorrectionsBaseSubProcessor`
//! (`CreateObjectReferenceProposalCore`, `CreateVariableReferenceProposalCore`
//! and `CreateNewObjectProposalCore` of jdt.core.manipulation), offered for
//! `StaticMethodRequested` / `NonStaticFieldFromStaticInvocation`.

use crate::correction::edit::Env;
use crate::correction::unresolved_elements::variables_in_scope;
use crate::correction::{kind, messages, relevance, Change, Context, CuChange, ProblemLocation, Proposal};
use crate::features::completion::naming;
use crate::rewrite::import_rewrite::{DefaultContext, ImportRewrite, TypeLocation};
use crate::rewrite::{ASTRewrite, RNode};
use crate::semantic_ast::{modifier, problem as p, BindingRef, Node, NodeKind};

fn uses_uncaught_fallback(id: i32, ids: &[i32]) -> bool {
    ids.contains(&id)
}

fn first_ancestor_or_self<'a>(node: Node<'a>, kind: NodeKind) -> Option<Node<'a>> {
    std::iter::once(node).chain(node.ancestors()).find(|n| n.is(kind))
}

fn enclosing_body<'a>(node: Node<'a>) -> Option<Node<'a>> {
    std::iter::once(node).chain(node.ancestors()).find(|n| n.kind().is_body_declaration())
}

/// `ASTNodes.getLocalVariableIdentifiers(body, true)` in source order.
fn local_variable_names<'a>(body: Node<'a>) -> Vec<Node<'a>> {
    let mut out = Vec::new();
    for n in body.descendants() {
        let declared = match n.kind() {
            NodeKind::SingleVariableDeclaration => true,
            NodeKind::VariableDeclarationFragment => n.parent().is_some_and(|p| matches!(p.kind(), NodeKind::VariableDeclarationStatement | NodeKind::VariableDeclarationExpression | NodeKind::LambdaExpression)),
            _ => false,
        };
        if declared {
            if let Some(name) = n.child("name") {
                out.push(name);
            }
        }
    }
    out
}

/// `ASTNodes.getType(VariableDeclaration)`.
fn declaration_type<'a>(declaration: Node<'a>) -> Option<Node<'a>> {
    if declaration.is(NodeKind::SingleVariableDeclaration) {
        return declaration.child("type");
    }
    declaration.parent().and_then(|p| match p.kind() {
        NodeKind::VariableDeclarationStatement | NodeKind::VariableDeclarationExpression | NodeKind::FieldDeclaration => p.child("type"),
        _ => None,
    })
}

/// `ASTNodes.getQualifiedTypeName(type)` for simple and parameterized types.
fn qualified_type_name(typ: Node<'_>) -> String {
    let text = typ.source_text();
    text.split('<').next().unwrap_or(&text).trim().to_owned()
}

/// `getVisibleLocalVariablesInScope` filtered by the callers' static check.
fn variable_of_type<'a>(selected: Node<'a>, body: Node<'a>, type_binding: BindingRef<'a>) -> Option<BindingRef<'a>> {
    let body_static = body.modifiers() & modifier::STATIC != 0;
    variables_in_scope(selected).into_iter().find(|b| (!body_static || b.modifiers() & modifier::STATIC != 0) && b.var_type().is_some_and(|t| t == type_binding))
}

/// `CreateObjectReferenceProposalCore.findReference`.
fn find_object_reference<'a>(node: Node<'a>, type_name: &str, type_binding: BindingRef<'a>) -> Option<BindingRef<'a>> {
    let body = enclosing_body(node)?;
    for name in local_variable_names(body) {
        let declaration = name.parent()?;
        let Some(type2) = declaration_type(declaration) else { return None };
        if qualified_type_name(type2) != type_name || node.start() <= name.start() {
            continue;
        }
        if !node.is(NodeKind::QualifiedName) {
            return name.binding();
        }
        if node.parent().is_some_and(|p| p.start() <= name.start()) {
            continue;
        }
        if declaration.child("initializer").is_some_and(|i| i.is(NodeKind::NullLiteral)) {
            continue;
        }
        return name.binding();
    }
    variable_of_type(node, body, type_binding)
}

/// `getObjectReferenceProposal`.
pub async fn object_reference(env: &Env<'_>, ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(mut selected) = problem.covering_node(ctx.ast()) else { return };
    let binding;
    if problem.problem_id == p::NonStaticFieldFromStaticInvocation {
        binding = if selected.is(NodeKind::QualifiedName) { selected.child("qualifier").and_then(|q| q.type_binding()) } else { None };
    } else {
        let Some(statement) = first_ancestor_or_self(selected, NodeKind::ExpressionStatement) else {
            if problem.problem_id == p::StaticMethodRequested {
                super::uncaught_exception(env, ctx, problem, proposals).await;
            }
            return;
        };
        selected = statement;
        let expression = statement.child("expression");
        binding = expression.filter(|e| e.is(NodeKind::MethodInvocation)).and_then(|e| e.child("expression")).and_then(|e| e.type_binding());
    }
    let Some(binding) = binding else { return };
    let options = env.options(&ctx.ast.uri).await;
    let mut imports = ImportRewrite::create_for_corrections(ctx.ast.clone(), &options);
    let type_name = imports.add_import_binding(binding, &DefaultContext);
    let Some(instance) = find_object_reference(selected, &type_name, binding) else { return };
    let var_name = instance.name().to_owned();
    let var_class = instance.var_type().map(|t| t.name().to_owned()).unwrap_or_default();
    let label = messages::format(messages::correction("UnresolvedElementsSubProcessor_createnew_reference_to_instance"), &[&var_name, &var_class]);

    let mut rw = ASTRewrite::new(ctx.ast.clone());
    if selected.is(NodeKind::ExpressionStatement) {
        let Some(old) = selected.child("expression").filter(|e| e.is(NodeKind::MethodInvocation)) else { return };
        let method_name = old.child("name").map(|n| n.identifier()).unwrap_or_default();
        let qualifier = rw.new_name(&var_name);
        let arguments: Vec<RNode> = old.list("arguments").iter().map(|a| rw.create_copy_target(a.id)).collect();
        let invocation = rw.new_method_invocation(Some(qualifier), &method_name, arguments);
        rw.replace(RNode::Orig(old.id), Some(invocation));
    } else if selected.is(NodeKind::QualifiedName) {
        let Some(name) = selected.child("name") else { return };
        let expression = rw.new_name(&var_name);
        let simple = rw.new_simple_name(&name.identifier());
        let access = rw.new_field_access(expression, simple);
        rw.replace(RNode::Orig(selected.id), Some(access));
    } else {
        return;
    }
    imports.add_import_binding(binding, &DefaultContext);
    proposals.push(Proposal::new(label, kind::QUICK_FIX, relevance::ADD_CONSTRUCTOR_FROM_SUPER_CLASS, Change::Cu(vec![CuChange::rewrite(rw).with_imports(imports)])));
}

/// `CreateVariableReferenceProposalCore.findReference`: the variable and the text of its owner.
fn find_variable_reference<'a>(fragment: Node<'a>, type_binding: BindingRef<'a>) -> Option<(BindingRef<'a>, String)> {
    let body = enclosing_body(fragment)?;
    let qualified = type_binding.type_declaration().unwrap_or(type_binding).qualified_name();
    let own_name = fragment.child("name").map(|n| n.identifier()).unwrap_or_default();
    for name in local_variable_names(body) {
        if name.start() > fragment.start() {
            continue;
        }
        if name.identifier() == own_name {
            continue;
        }
        let Some(binding) = name.binding() else { continue };
        let Some(var_type) = binding.var_type() else { continue };
        if var_type.type_declaration().unwrap_or(var_type).qualified_name() == qualified {
            let owner = name.ancestors().find(|a| a.is(NodeKind::TypeDeclaration)).and_then(|t| t.child("name")).map(|n| n.identifier()).unwrap_or_default();
            return Some((binding, owner));
        }
    }
    let found = variable_of_type(fragment, body, type_binding)?;
    let owner = if found.is_field() { found.declaring_class().map(|c| c.name().to_owned()).unwrap_or_default() } else { "local block".to_owned() };
    Some((found, owner))
}

/// `getVariableReferenceProposal`.
pub async fn variable_reference(env: &Env<'_>, ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(selected) = problem.covering_node(ctx.ast()) else { return };
    let Some(fragment) = first_ancestor_or_self(selected, NodeKind::VariableDeclarationFragment) else {
        if uses_uncaught_fallback(problem.problem_id, &[p::NonStaticFieldFromStaticInvocation]) {
            super::uncaught_exception(env, ctx, problem, proposals).await;
        }
        return;
    };
    let typ = fragment.parent().filter(|p| matches!(p.kind(), NodeKind::VariableDeclarationStatement | NodeKind::FieldDeclaration)).and_then(|p| p.child("type"));
    let Some(binding) = typ.and_then(|t| t.type_binding()) else { return };
    if !fragment.child("initializer").is_some_and(|i| i.is(NodeKind::QualifiedName)) {
        return;
    }
    let Some((instance, var_class)) = find_variable_reference(fragment, binding) else { return };
    let label = messages::format(messages::correction("UnresolvedElementsSubProcessor_createnew_reference_to_variable"), &[instance.name(), &var_class]);
    let mut rw = ASTRewrite::new(ctx.ast.clone());
    let name = fragment.child("name").map(|n| n.identifier()).unwrap_or_default();
    let initializer = rw.new_simple_name(instance.name());
    let replacement = rw.new_variable_declaration_fragment(&name, Some(initializer));
    rw.replace(RNode::Orig(fragment.id), Some(replacement));
    proposals.push(Proposal::new(label, kind::QUICK_FIX, relevance::ADD_CONSTRUCTOR_FROM_SUPER_CLASS, Change::Cu(vec![CuChange::rewrite(rw)])));
}

/// `ASTNodeFactory.newDefaultExpression(ast, type)`.
fn default_expression(rw: &mut ASTRewrite, typ: BindingRef<'_>) -> RNode {
    if typ.is_primitive() {
        match typ.name() {
            "boolean" => {
                let n = rw.new_node(NodeKind::BooleanLiteral);
                return rw.put_simple(n, "booleanValue", "false");
            }
            "void" => return rw.new_node(NodeKind::NullLiteral),
            _ => return rw.new_number_literal("0"),
        }
    }
    rw.new_node(NodeKind::NullLiteral)
}

/// The target of a `CreateNewObjectProposalCore`.
enum NewObjectTarget<'a> {
    Statement(Node<'a>),
    Fragment(Node<'a>),
    /// `X x = <Y>.s` where `s` is a variable declared in class `Y`.
    QualifiedInitializer(Node<'a>),
}

/// `CreateNewObjectProposalCore.getRewrite`.
fn new_object_proposal(ctx: &Context, options: &std::collections::BTreeMap<String, String>, target: NewObjectTarget<'_>, type_binding: BindingRef<'_>) -> Option<Proposal> {
    let mut imports = ImportRewrite::create_for_corrections(ctx.ast.clone(), options);
    let mut rw = ASTRewrite::new(ctx.ast.clone());
    let constructor = type_binding.declared_methods().unwrap_or_default().into_iter().find(|m| m.is_constructor()).or_else(|| type_binding.constructors().into_iter().next());
    let parameters = constructor.map(|c| c.parameter_types()).unwrap_or_default();
    let mut arguments = Vec::new();
    for parameter in &parameters {
        arguments.push(default_expression(&mut rw, *parameter));
    }
    let label = messages::format(messages::correction("UnresolvedElementsSubProcessor_createnew_instance_of_object"), &[type_binding.name()]);
    let used = |node: Node<'_>| super::assignment::used_names(node);
    let new_creation = |rw: &mut ASTRewrite, imports: &mut ImportRewrite, arguments: Vec<RNode>| {
        let creation = rw.new_node(NodeKind::ClassInstanceCreation);
        let typ = imports.add_import_type(type_binding, rw, &DefaultContext, TypeLocation::New);
        rw.put_child(creation, "type", typ);
        rw.put_list(creation, "arguments", arguments)
    };
    let suggest = |node: Node<'_>| naming::suggest_names_with_affixes(type_binding.name(), 0, &used(node), options, "local").into_iter().next();
    match target {
        NewObjectTarget::QualifiedInitializer(fragment) => {
            let variable_name = suggest(fragment)?;
            let declared_type = imports.add_import_type(type_binding, &mut rw, &DefaultContext, TypeLocation::LocalVariable);
            let creation = new_creation(&mut rw, &mut imports, arguments);
            let new_fragment = rw.new_variable_declaration_fragment(&variable_name, Some(creation));
            let statement = rw.new_node(NodeKind::VariableDeclarationStatement);
            rw.put_child(statement, "type", declared_type);
            rw.put_list(statement, "fragments", vec![new_fragment]);
            let block = fragment.ancestors().find(|n| n.is(NodeKind::Block))?;
            let old_statement = fragment.parent()?;
            rw.list_insert_before(RNode::Orig(block.id), "statements", statement, RNode::Orig(old_statement.id));
            let initializer = fragment.child("initializer")?;
            let name = initializer.child("name")?;
            let qualifier = rw.new_name(&variable_name);
            let copy = rw.create_copy_target(name.id);
            let qualified = rw.new_node(NodeKind::QualifiedName);
            rw.put_child(qualified, "qualifier", qualifier);
            rw.put_child(qualified, "name", copy);
            rw.replace(RNode::Orig(initializer.id), Some(qualified));
        }
        NewObjectTarget::Statement(statement) => {
            let variable_name = suggest(statement)?;
            let declared_type = imports.add_import_type(type_binding, &mut rw, &DefaultContext, TypeLocation::LocalVariable);
            let creation = new_creation(&mut rw, &mut imports, arguments);
            let new_fragment = rw.new_variable_declaration_fragment(&variable_name, Some(creation));
            let declaration = rw.new_node(NodeKind::VariableDeclarationStatement);
            rw.put_child(declaration, "type", declared_type);
            rw.put_list(declaration, "fragments", vec![new_fragment]);
            let block = statement.ancestors().find(|n| n.is(NodeKind::Block))?;
            rw.list_insert_before(RNode::Orig(block.id), "statements", declaration, RNode::Orig(statement.id));
            let old = statement.child("expression").filter(|e| e.is(NodeKind::MethodInvocation))?;
            let method_name = old.child("name").map(|n| n.identifier()).unwrap_or_default();
            let qualifier = rw.new_name(&variable_name);
            let call_arguments: Vec<RNode> = old.list("arguments").iter().map(|a| rw.create_copy_target(a.id)).collect();
            let invocation = rw.new_method_invocation(Some(qualifier), &method_name, call_arguments);
            rw.replace(RNode::Orig(old.id), Some(invocation));
        }
        NewObjectTarget::Fragment(fragment) => {
            let name = fragment.child("name").map(|n| n.identifier())?;
            let creation = new_creation(&mut rw, &mut imports, arguments);
            let replacement = rw.new_variable_declaration_fragment(&name, Some(creation));
            rw.replace(RNode::Orig(fragment.id), Some(replacement));
        }
    }
    Some(Proposal::new(label, kind::QUICK_FIX, relevance::ADD_CONSTRUCTOR_FROM_SUPER_CLASS, Change::Cu(vec![CuChange::rewrite(rw).with_imports(imports)])))
}

/// `getNewObjectProposal`.
pub async fn new_object(env: &Env<'_>, ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(selected) = problem.covering_node(ctx.ast()) else { return };
    let options = env.options(&ctx.ast.uri).await;
    if let Some(statement) = first_ancestor_or_self(selected, NodeKind::ExpressionStatement) {
        let expression = statement.child("expression");
        let binding = expression.filter(|e| e.is(NodeKind::MethodInvocation)).and_then(|e| e.child("expression")).and_then(|e| e.type_binding());
        let Some(binding) = binding else { return };
        if binding.is_class() {
            proposals.extend(new_object_proposal(ctx, &options, NewObjectTarget::Statement(statement), binding));
        }
        return;
    }
    if let Some(fragment) = first_ancestor_or_self(selected, NodeKind::VariableDeclarationFragment) {
        let Some(statement) = first_ancestor_or_self(selected, NodeKind::VariableDeclarationStatement) else { return };
        let Some(type_node) = statement.child("type") else { return };
        // An unresolved declared type ends the processing like a `null` binding.
        let binding = type_node.type_binding();
        if binding.is_none() && !type_node.is(NodeKind::PrimitiveType) {
            return;
        }
        if let Some(binding) = binding.filter(|b| b.is_class()) {
            proposals.extend(new_object_proposal(ctx, &options, NewObjectTarget::Fragment(fragment), binding));
        }
        // create an instance of the qualifier, e.g. `X` in `X.s`
        let Some(initializer) = fragment.child("initializer").filter(|i| i.is(NodeKind::QualifiedName)) else { return };
        let Some(variable) = initializer.child("name").and_then(|n| n.binding()).or_else(|| initializer.binding()).filter(|b| b.is_variable()) else { return };
        if let Some(declaring) = variable.declaring_class().filter(|c| c.is_class()) {
            proposals.extend(new_object_proposal(ctx, &options, NewObjectTarget::QualifiedInitializer(fragment), declaring));
        }
        return;
    }
    if uses_uncaught_fallback(problem.problem_id, &[p::StaticMethodRequested, p::NonStaticFieldFromStaticInvocation]) {
        super::uncaught_exception(env, ctx, problem, proposals).await;
    }
}
