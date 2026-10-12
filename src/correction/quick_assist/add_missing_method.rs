//! Port of `QuickAssistProcessor.getAddMissingMethodDeclarationProposal` over
//! `AddMissingMethodDeclarationFixCore`: declare the method that an unresolved
//! method reference (`App::notEmpty`) names.

use std::collections::BTreeMap;

use super::method_ref::is_type_reference_to_instance_method;
use crate::correction::{kind, messages, relevance, Change, Context, CuChange, Proposal};
use crate::rewrite::import_rewrite::{DefaultContext, ImportRewrite, TypeLocation};
use crate::rewrite::{ASTRewrite, RNode};
use crate::semantic_ast::{modifier, BindingRef, Node, NodeKind};

/// `AddMissingMethodDeclarationFixCore.createAddMissingMethodDeclaration` for the covering node.
pub(super) fn add_missing_method_declaration(ctx: &Context, options: &BTreeMap<String, String>, covering: Node<'_>, proposals: &mut Vec<Proposal>) {
    let reference = if covering.is(NodeKind::ExpressionMethodReference) {
        covering
    } else {
        match covering.ancestors().find(|a| a.is(NodeKind::ExpressionMethodReference)) {
            Some(r) => r,
            None => return,
        }
    };
    if reference.method_binding().is_some() {
        return;
    }
    let Some(expression) = reference.child("expression") else { return };
    let Some(expression_binding) = expression.type_binding() else { return };
    // The fix modifies the declaration of the expression's type; only one in this unit is handled.
    let Some(type_declaration) = expression_binding.declaring_node().filter(|n| n.is(NodeKind::TypeDeclaration)) else { return };

    let type_reference = is_type_reference_to_instance_method(reference);
    if type_reference {
        let qualified = expression.source_text();
        let package = ctx.root().child("package").and_then(|p| p.child("name")).map(|n| format!("{}.", n.source_text())).unwrap_or_default();
        let type_name = type_declaration.child("name").map(|n| n.identifier()).unwrap_or_default();
        if qualified != format!("{package}{type_name}") && qualified != type_name {
            // only propose for references in the same class
            return;
        }
    }

    let variable_declaration = reference.ancestors().find(|a| a.is(NodeKind::VariableDeclarationStatement));
    let invocation = reference.ancestors().find(|a| a.is(NodeKind::MethodInvocation));
    let assignment = reference.ancestors().find(|a| a.is(NodeKind::Assignment));
    let method_name = reference.child("name").map(|n| n.identifier()).unwrap_or_default();
    let label = messages::format(messages::correction("AddUnimplementedMethodReferenceOperation_AddMissingMethod_group"), &[&method_name, expression_binding.name()]);

    let mut rw = ASTRewrite::new(ctx.ast.clone());
    let mut imports = ImportRewrite::create_for_corrections(ctx.ast.clone(), options);

    let built = if (assignment.is_some() || variable_declaration.is_some()) && invocation.is_none() {
        // variable declaration / assignment
        let return_binding = match variable_declaration {
            Some(declaration) => declaration.child("type").and_then(return_type),
            None => assignment.and_then(|a| a.child("leftHandSide")).and_then(|l| l.type_binding()),
        };
        let Some(return_binding) = return_binding else { return };
        let target_type = match variable_declaration {
            Some(declaration) => declaration.child("type").and_then(|t| t.binding()),
            None => Some(return_binding),
        };
        declare_for_variable(&mut rw, &mut imports, &method_name, return_binding, target_type, type_reference)
    } else {
        let Some(invocation) = invocation else { return };
        let Some(method_binding) = invocation.method_binding() else { return };
        let arguments = invocation.list("arguments");
        let Some(index) = arguments.iter().position(|a| *a == reference) else { return };
        let parameter_types = method_binding.parameter_types();
        if index >= parameter_types.len() {
            return;
        }
        declare_for_argument(&mut rw, &mut imports, &method_name, parameter_types[index], method_binding, type_declaration, type_reference)
    };
    let Some(declaration) = built else { return };
    rw.list_insert_at(RNode::Orig(type_declaration.id), "bodyDeclarations", declaration, i32::MAX);
    proposals.push(Proposal::new(label, kind::QUICK_ASSIST, relevance::ADD_INFERRED_LAMBDA_PARAMETER_TYPES, Change::Cu(vec![CuChange::rewrite(rw).with_imports(imports)])));
}

/// `getReturnType(variableType)`: the first type argument of a parameterized type.
fn return_type(variable_type: Node<'_>) -> Option<BindingRef<'_>> {
    if !variable_type.is(NodeKind::ParameterizedType) {
        return None;
    }
    let argument = variable_type.list("typeArguments").into_iter().next()?;
    let binding = argument.binding()?;
    Some(if binding.is_capture() {
        binding.erasure().unwrap_or(binding)
    } else if binding.is_wildcard_type() {
        binding.bound()?
    } else {
        binding
    })
}

fn lower_case_name(binding: BindingRef<'_>, index: usize) -> String {
    format!("{}{}", binding.name().to_lowercase(), index + 1)
}

fn new_method(rw: &mut ASTRewrite, name: &str, private: bool, is_static: bool) -> RNode {
    let declaration = rw.new_node(NodeKind::MethodDeclaration);
    rw.put_simple(declaration, "constructor", "false");
    let mut flags = if private { modifier::PRIVATE } else { modifier::PUBLIC };
    if is_static {
        flags |= modifier::STATIC;
    }
    let modifiers = rw.new_modifiers(flags);
    rw.put_list(declaration, "modifiers", modifiers);
    let name_node = rw.new_simple_name(name);
    rw.put_child(declaration, "name", name_node);
    declaration
}

fn new_parameter(rw: &mut ASTRewrite, name: &str, typ: RNode) -> RNode {
    let parameter = rw.new_node(NodeKind::SingleVariableDeclaration);
    rw.put_child(parameter, "type", typ);
    let name_node = rw.new_simple_name(name);
    rw.put_child(parameter, "name", name_node);
    rw.put_simple(parameter, "varargs", "false");
    parameter
}

/// `getNewReturnBlock(ast, returnTypeBinding)`.
fn new_return_block(rw: &mut ASTRewrite, return_type: BindingRef<'_>) -> RNode {
    if return_type.name() == "void" {
        return rw.new_block(Vec::new());
    }
    let expression = if return_type.is_primitive() && return_type.name() == "boolean" {
        let literal = rw.new_node(NodeKind::BooleanLiteral);
        rw.put_simple(literal, "booleanValue", "false")
    } else if return_type.is_primitive() {
        rw.new_number_literal("0")
    } else if return_type.qualified_name() == "java.lang.String" {
        let literal = rw.new_node(NodeKind::StringLiteral);
        rw.put_simple(literal, "escapedValue", "\"\"")
    } else {
        rw.new_node(NodeKind::NullLiteral)
    };
    let statement = rw.new_return_statement(Some(expression));
    rw.new_block(vec![statement])
}

/// The variable declaration / assignment case of `AddMissingMethodDeclarationProposalOperation`.
fn declare_for_variable<'a>(rw: &mut ASTRewrite, imports: &mut ImportRewrite, name: &str, mut return_binding: BindingRef<'a>, target_type: Option<BindingRef<'a>>, is_static: bool) -> Option<RNode> {
    let mut declaration = new_method(rw, name, true, is_static);
    let mut return_node = imports.add_import_type(return_binding, rw, &DefaultContext, TypeLocation::Unknown);
    let functional = target_type.or(Some(return_binding)).and_then(|t| t.data().functional_method.map(|id| t.ast.binding(id)));
    let mut parameters = Vec::new();
    if let Some(functional) = functional {
        let functional_return = functional.return_type()?;
        return_node = imports.add_import_type(functional_return, rw, &DefaultContext, TypeLocation::Unknown);
        return_binding = functional_return;
        for (i, parameter_type) in functional.parameter_types().into_iter().enumerate() {
            let erasure = parameter_type.erasure().unwrap_or(parameter_type);
            let typ = imports.add_import_type(erasure, rw, &DefaultContext, TypeLocation::Unknown);
            parameters.push(new_parameter(rw, &lower_case_name(erasure, i), typ));
        }
    }
    rw.put_list(declaration, "typeParameters", Vec::new());
    rw.put_list(declaration, "parameters", parameters);
    rw.put_list(declaration, "thrownExceptionTypes", Vec::new());
    rw.put_child(declaration, "returnType2", return_node);
    let body = new_return_block(rw, return_binding);
    declaration = rw.put_child(declaration, "body", body);
    Some(declaration)
}

/// The method invocation argument case of `AddMissingMethodDeclarationProposalOperation`.
fn declare_for_argument(
    rw: &mut ASTRewrite,
    imports: &mut ImportRewrite,
    name: &str,
    parameter_type: BindingRef<'_>,
    method_binding: BindingRef<'_>,
    type_declaration: Node<'_>,
    is_static: bool,
) -> Option<RNode> {
    let functional = parameter_type.data().functional_method.map(|id| parameter_type.ast.binding(id))?;
    let functional_parameters = functional.parameter_types();
    let functional_return = functional.return_type()?;
    // A method added to the unit that contains the reference is private.
    let declaration = new_method(rw, name, true, is_static);
    let class_type_parameters = type_declaration.binding().map(|b| b.type_parameters()).unwrap_or_default();
    let mut type_parameters: Vec<(String, Vec<RNode>)> = Vec::new();

    let return_node = if functional_return.is_primitive() {
        rw.new_primitive_type(functional_return.name())
    } else {
        let node = imports.add_import_type(functional_return, rw, &DefaultContext, TypeLocation::Unknown);
        if functional_return.is_type_variable() && !class_type_parameters.iter().any(|p| p.key() == functional_return.key()) {
            add_if_missing(&mut type_parameters, functional_return.name().to_owned(), Vec::new());
        }
        node
    };
    rw.put_child(declaration, "returnType2", return_node);

    let mut parameters = Vec::new();
    for (i, parameter) in functional_parameters.iter().enumerate() {
        let base = if parameter.is_capture() { parameter.erasure().unwrap_or(*parameter) } else { *parameter };
        let typ = imports.add_import_type(base, rw, &DefaultContext, TypeLocation::Unknown);
        parameters.push(new_parameter(rw, &lower_case_name(base, i), typ));
        if parameter.is_type_variable() && !class_type_parameters.iter().any(|p| p.key() == parameter.key()) {
            let bounds: Vec<RNode> = parameter.type_bounds().into_iter().map(|b| imports.add_import_type(b, rw, &DefaultContext, TypeLocation::Unknown)).collect();
            add_if_missing(&mut type_parameters, parameter.name().to_owned(), bounds);
        }
    }
    for (i, argument) in method_binding.type_arguments().into_iter().enumerate() {
        let typ = imports.add_import_type(argument, rw, &DefaultContext, TypeLocation::Unknown);
        parameters.push(new_parameter(rw, &lower_case_name(argument, i), typ));
        if argument.is_type_variable() {
            type_parameters.push((argument.name().to_owned(), Vec::new()));
        }
    }
    let type_parameter_nodes: Vec<RNode> = type_parameters
        .into_iter()
        .map(|(name, bounds)| {
            let parameter = rw.new_node(NodeKind::TypeParameter);
            let name_node = rw.new_simple_name(&name);
            rw.put_child(parameter, "name", name_node);
            rw.put_list(parameter, "typeBounds", bounds)
        })
        .collect();
    rw.put_list(declaration, "typeParameters", type_parameter_nodes);
    rw.put_list(declaration, "parameters", parameters);
    rw.put_list(declaration, "thrownExceptionTypes", Vec::new());
    let body = new_return_block(rw, functional_return);
    Some(rw.put_child(declaration, "body", body))
}

/// `addIfMissing(methodDeclaration, newTypeParameter)`.
fn add_if_missing(type_parameters: &mut Vec<(String, Vec<RNode>)>, name: String, bounds: Vec<RNode>) {
    if !type_parameters.iter().any(|(existing, _)| *existing == name) {
        type_parameters.push((name, bounds));
    }
}
