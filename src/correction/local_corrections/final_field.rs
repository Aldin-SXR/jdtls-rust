//! Port of `UnInitializedFinalFieldBaseSubProcessor` and `InitializeFinalFieldProposalCore`
//! (initialize at declaration, in the constructors, or through a new constructor parameter).

use crate::correction::edit::Env;
use crate::correction::unresolved_elements::suggest_argument_name;
use crate::correction::{kind, messages, relevance, Change, Context, CuChange, ProblemLocation, Proposal};
use crate::rewrite::{ASTRewrite, RNode};
use crate::semantic_ast::{modifier, BindingRef, Node, NodeKind};

/// `UnInitializedFinalFieldBaseSubProcessor.addProposals(context, problem, proposals)`.
pub async fn initialize_final_field_proposals(env: &Env<'_>, ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(selected) = problem.covering_node(ctx.ast()) else { return };
    if selected.is(NodeKind::MethodDeclaration) {
        if !selected.flag("constructor") || selected.binding().is_none() {
            return;
        }
        let Some(name) = problem.arguments.first() else { return };
        let label = messages::format(messages::correction("InitializeFieldInConstructorCorrectionProposal_description"), &[name]);
        if let Some(rw) = init_in_constructors(ctx, selected, name) {
            proposals.push(Proposal::new(label, kind::QUICK_FIX, relevance::CREATE_CONSTRUCTOR, Change::Cu(vec![CuChange::rewrite(rw)])));
        }
        let options = env.options(&ctx.ast.uri).await;
        let label = messages::format(messages::correction("InitializeFieldWithConstructorParameterCorrectionProposal_description"), &[name]);
        if let Some(rw) = update_constructor_with_parameter(ctx, name, &options) {
            proposals.push(Proposal::new(label, kind::QUICK_FIX, relevance::CREATE_CONSTRUCTOR, Change::Cu(vec![CuChange::rewrite(rw)])));
        }
        return;
    }
    if !selected.is(NodeKind::SimpleName) {
        return;
    }
    let Some(binding) = selected.binding().filter(|b| b.is_variable()) else { return };
    let name = binding.name().to_owned();
    // `getFieldDeclaration(name)`: the declaration of the field in this unit
    let Some(field) = ctx.ast().all_nodes().filter(|n| n.is(NodeKind::FieldDeclaration)).find(|f| f.list("fragments").iter().any(|fr| fr.child("name").is_some_and(|n| n.identifier() == name))) else {
        return;
    };
    let Some(typ) = binding.var_type() else { return };
    let mut rw = ASTRewrite::new(ctx.ast.clone());

    let fragment = rw.new_node(NodeKind::VariableDeclarationFragment);
    let fragment_name = rw.new_simple_name(&name);
    rw.put_child(fragment, "name", fragment_name);
    let modifiers = rw.new_modifiers(binding.modifiers());

    let (field_type, initializer) = if typ.is_primitive() {
        (rw.new_primitive_type(typ.name()), rw.new_number_literal("0"))
    } else if typ.name() == "String" {
        let n = rw.new_name("String");
        let literal = rw.new_node(NodeKind::StringLiteral);
        let literal = rw.put_simple(literal, "escapedValue", "\"\"");
        (rw.new_simple_type(n), literal)
    } else {
        let new_type = if typ.is_parameterized_type() {
            parameterized_type(&mut rw, typ)
        } else {
            let n = rw.new_name(typ.name());
            rw.new_simple_type(n)
        };
        let initializer = if has_default_constructor(typ) {
            let creation = rw.new_node(NodeKind::ClassInstanceCreation);
            let copy = if typ.is_parameterized_type() { parameterized_type(&mut rw, typ) } else { let n = rw.new_name(typ.name()); rw.new_simple_type(n) };
            rw.put_child(creation, "type", copy)
        } else {
            rw.new_node(NodeKind::NullLiteral)
        };
        (new_type, initializer)
    };
    rw.put_child(fragment, "initializer", initializer);
    let declaration = rw.new_field_declaration(fragment, modifiers, field_type);
    rw.replace(RNode::Orig(field.id), Some(declaration));
    let label = messages::format(messages::correction("InitializeFieldAtDeclarationCorrectionProposal_description"), &[&name]);
    proposals.push(Proposal::new(label, kind::QUICK_FIX, relevance::CREATE_CONSTRUCTOR, Change::Cu(vec![CuChange::rewrite(rw)])));
}

/// `createParameterizedType(ast, typeBinding)`.
fn parameterized_type(rw: &mut ASTRewrite, typ: BindingRef<'_>) -> RNode {
    if typ.is_parameterized_type() && !typ.is_raw_type() {
        let erasure = typ.erasure().unwrap_or(typ);
        let base_name = rw.new_name(erasure.name());
        let base = rw.new_simple_type(base_name);
        let arguments: Vec<RNode> = typ.type_arguments().into_iter().map(|a| parameterized_type(rw, a)).collect();
        let parameterized = rw.new_node(NodeKind::ParameterizedType);
        rw.put_child(parameterized, "type", base);
        return rw.put_list(parameterized, "typeArguments", arguments);
    }
    if !typ.is_type_variable() {
        let erasure = typ.erasure().unwrap_or(typ);
        let n = rw.new_name(erasure.name());
        return rw.new_simple_type(n);
    }
    let n = rw.new_simple_name(typ.name());
    rw.new_simple_type(n)
}

/// `hasDefaultConstructor(type)`: a declared constructor without parameters.
fn has_default_constructor(typ: BindingRef<'_>) -> bool {
    typ.declared_methods().unwrap_or_default().into_iter().any(|m| m.is_constructor() && m.parameter_types().is_empty())
}

/// `getFieldDeclaration(name)`.
fn field_declaration<'a>(ctx: &'a Context, name: &str) -> Option<Node<'a>> {
    ctx.ast().all_nodes().filter(|n| n.is(NodeKind::FieldDeclaration)).find(|f| f.list("fragments").iter().any(|fr| fr.child("name").is_some_and(|n| n.identifier() == name)))
}

/// `ConstructorVisitor`: every method named like the type.
fn constructors_named<'a>(ctx: &'a Context, type_name: &str) -> Vec<Node<'a>> {
    ctx.ast().all_nodes().filter(|n| n.is(NodeKind::MethodDeclaration) && n.child("name").is_some_and(|m| m.identifier() == type_name)).collect()
}

/// `hasDefaultConstructor(type)`.
fn type_has_default_constructor(typ: Option<BindingRef<'_>>) -> bool {
    typ.is_some_and(has_default_constructor)
}

/// The `this.name = <default>` statement of `doInitFieldInConstructor`.
fn init_statement(rw: &mut ASTRewrite, name: &str, field_type: Node<'_>) -> RNode {
    let this = rw.new_this_expression();
    let field = rw.new_simple_name(name);
    let access = rw.new_field_access(this, field);
    let value = if field_type.is(NodeKind::PrimitiveType) {
        rw.new_number_literal("0")
    } else if field_type.source_text() == "String" {
        let literal = rw.new_node(NodeKind::StringLiteral);
        rw.put_simple(literal, "escapedValue", "\"\"")
    } else if type_has_default_constructor(field_type.type_binding()) {
        let creation = rw.new_node(NodeKind::ClassInstanceCreation);
        let type_name = rw.new_name(&field_type.source_text());
        let typ = rw.new_simple_type(type_name);
        rw.put_child(creation, "type", typ)
    } else {
        rw.new_node(NodeKind::NullLiteral)
    };
    let assignment = rw.new_assignment(access, "=", value);
    rw.new_expression_statement(assignment)
}

fn has_this_call(body: Node<'_>) -> bool {
    body.list("statements").iter().any(|s| s.is(NodeKind::ConstructorInvocation))
}

/// `hasFieldInitialization(body, variableName)`.
fn has_field_initialization(body: Node<'_>, name: &str) -> bool {
    body.descendants().any(|n| {
        if !n.is(NodeKind::SimpleName) || n.identifier() != name {
            return false;
        }
        let Some(assignment) = n.ancestors().find(|a| a.is(NodeKind::Assignment)) else { return false };
        let Some(lhs) = assignment.child("leftHandSide") else { return false };
        if !n.binding().is_some_and(|b| b.is_variable() && b.is_field()) {
            return false;
        }
        match lhs.kind() {
            NodeKind::SimpleName => lhs.identifier() == name,
            NodeKind::FieldAccess => lhs.child("name").is_some_and(|f| f.identifier() == name),
            _ => false,
        }
    })
}

/// `getFinalFieldList(fieldDeclarations)`.
fn final_field_list(declarations: &[Node<'_>]) -> Vec<String> {
    let mut list = Vec::new();
    for d in declarations {
        if d.is(NodeKind::FieldDeclaration) && d.modifiers() & modifier::FINAL != 0 {
            list.extend(d.list("fragments").iter().filter_map(|f| f.child("name")).map(|n| n.identifier()));
        }
    }
    list
}

/// The field name `visit(FieldAccess)` / `visit(SimpleName)` of the index visitors leave behind.
fn last_field_reference(node: Node<'_>, only_assigned_finals: Option<&[String]>) -> Option<String> {
    let mut result = None;
    fn visit(node: Node<'_>, finals: Option<&[String]>, result: &mut Option<String>) {
        match node.kind() {
            NodeKind::FieldAccess => {
                if let Some(name) = node.child("name") {
                    *result = Some(name.identifier());
                }
            }
            NodeKind::SimpleName => {
                let field = node.binding().is_some_and(|b| b.is_variable() && b.is_field());
                match finals {
                    Some(finals) => {
                        if field && node.ancestors().any(|a| a.is(NodeKind::Assignment)) && finals.contains(&node.identifier()) {
                            *result = Some(node.identifier());
                        }
                    }
                    None => {
                        if field {
                            *result = Some(node.identifier());
                        }
                    }
                }
            }
            _ => {
                for child in node.children() {
                    visit(child, finals, result);
                }
            }
        }
    }
    visit(node, only_assigned_finals, &mut result);
    result
}

/// `findFinalFieldAssignmentInsertIndex`.
fn final_field_insert_index(statements: &[Node<'_>], name: &str, finals: &[String]) -> usize {
    let mut index = 0;
    let mut field_index = 0;
    let declaration_index = finals.iter().position(|f| f == name);
    for statement in statements {
        let Some(field) = last_field_reference(*statement, Some(finals)) else {
            index += 1;
            continue;
        };
        field_index = index;
        if finals.iter().position(|f| *f == field) > declaration_index {
            return field_index;
        }
        field_index += 1;
        index += 1;
    }
    field_index
}

/// `findFirstFinalFieldReferenceIndex`.
fn first_field_reference_index(statements: &[Node<'_>], name: &str) -> Option<usize> {
    statements.iter().position(|s| last_field_reference(*s, None).as_deref() == Some(name))
}

/// The statement index of the new initialization in `body`.
fn insert_index(constructor: Node<'_>, body: Node<'_>, name: &str) -> usize {
    let declarations = constructor.parent().map(|p| p.list("bodyDeclarations")).unwrap_or_default();
    let finals = final_field_list(&declarations);
    if finals.len() <= 1 {
        return 0;
    }
    let statements = body.list("statements");
    let by_order = final_field_insert_index(&statements, name, &finals);
    let index = first_field_reference_index(&statements, name).unwrap_or(by_order);
    statements.len().min(by_order.min(index))
}

/// `doInitFieldInConstructor` / `doInitRecordComponentsInConstructor`.
fn init_in_constructors(ctx: &Context, node: Node<'_>, name: &str) -> Option<ASTRewrite> {
    let mut rw = ASTRewrite::new(ctx.ast.clone());
    if let Some(record) = node.parent().filter(|p| p.is(NodeKind::RecordDeclaration)) {
        let component = record.list("recordComponents").into_iter().find(|c| c.child("name").is_some_and(|n| n.identifier() == name))?;
        let field_type = component.child("type")?;
        let record_name = record.child("name").map(|n| n.identifier())?;
        for constructor in constructors_named(ctx, &record_name) {
            if !constructor.binding().is_some_and(|b| b.has(crate::semantic_ast::bflag::CANONICAL_CONSTRUCTOR)) {
                continue;
            }
            let body = constructor.child("body")?;
            let statement = init_statement(&mut rw, name, field_type);
            rw.list_insert_at(RNode::Orig(body.id), "statements", statement, 0);
            rw.set_insert_bound_to_previous(statement);
        }
        return Some(rw);
    }
    let field = field_declaration(ctx, name)?;
    let field_type = field.child("type")?;
    let type_name = field.parent()?.child("name")?.identifier();
    for constructor in constructors_named(ctx, &type_name) {
        let Some(body) = constructor.child("body") else { continue };
        if has_this_call(body) || has_field_initialization(body, name) {
            continue;
        }
        let index = insert_index(constructor, body, name);
        let statement = init_statement(&mut rw, name, field_type);
        rw.list_insert_at(RNode::Orig(body.id), "statements", statement, index as i32);
        rw.set_insert_bound_to_previous(statement);
    }
    Some(rw)
}

/// `doUpdateConstructorWithParameter`.
fn update_constructor_with_parameter(ctx: &Context, name: &str, options: &std::collections::BTreeMap<String, String>) -> Option<ASTRewrite> {
    let field = field_declaration(ctx, name)?;
    let field_type = field.child("type")?;
    if !field_type.is(NodeKind::PrimitiveType) {
        field_type.type_binding()?;
    }
    let type_name = field.parent()?.child("name")?.identifier();
    let constructors = constructors_named(ctx, &type_name);
    if constructors.len() != 1 {
        return None;
    }
    let constructor = constructors[0];
    constructor.binding()?;
    let mut rw = ASTRewrite::new(ctx.ast.clone());
    // `collectParameterNames`: parameters and every declared fragment.
    let mut excluded: Vec<String> = constructor.list("parameters").iter().filter_map(|p| p.child("name")).map(|n| n.identifier()).collect();
    excluded.extend(constructor.descendants().filter(|n| n.is(NodeKind::VariableDeclarationFragment)).filter_map(|n| n.child("name")).map(|n| n.identifier()));
    let new_name = suggest_argument_name(name, &excluded, options);
    let declaration = rw.new_node(NodeKind::SingleVariableDeclaration);
    let parameter_name = rw.new_simple_name(&new_name);
    rw.put_child(declaration, "name", parameter_name);
    let copy = rw.copy_subtree(RNode::Orig(field_type.id));
    rw.put_child(declaration, "type", copy);
    rw.list_insert_last(RNode::Orig(constructor.id), "parameters", declaration);
    let body = constructor.child("body")?;
    if !has_this_call(body) {
        let this = rw.new_this_expression();
        let field_name = rw.new_simple_name(name);
        let access = rw.new_field_access(this, field_name);
        let value = rw.new_simple_name(&new_name);
        let assignment = rw.new_assignment(access, "=", value);
        let statement = rw.new_expression_statement(assignment);
        let index = insert_index(constructor, body, name);
        rw.list_insert_at(RNode::Orig(body.id), "statements", statement, index as i32);
        rw.set_insert_bound_to_previous(statement);
    }
    Some(rw)
}
