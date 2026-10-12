//! Port of `LocalCorrectionsBaseSubProcessor.getConstructorFromSuperclassProposal` and
//! `ConstructorFromSuperclassProposalCore`: add a constructor that calls a visible
//! constructor of the superclass.

use std::sync::Arc;

use super::names;
use crate::correction::edit::Env;
use crate::correction::{kind, messages, snippet_edits, relevance, Change, Context, CuChange, LazyChange, ProblemLocation, Proposal};
use crate::features::constructors::ConstructorImportContext;
use crate::rewrite::import_rewrite::{ImportRewrite, TypeLocation};
use crate::rewrite::{ASTRewrite, RNode};
use crate::semantic_ast::{modifier, Ast, NodeId, NodeKind};

/// `getConstructorFromSuperclassProposal(context, problem, proposals)`.
pub async fn constructor_from_superclass_proposals(env: &Env<'_>, ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let ast = ctx.ast();
    let Some(selected) = problem.covering_node(ast) else { return };
    if !selected.location_is("name") {
        // `UnhandledExceptionInDefaultConstructor` in an initializer: the uncaught exception fixes.
        if problem.problem_id == crate::semantic_ast::problem::UnhandledExceptionInDefaultConstructor
            && crate::semantic_ast::resolve::find_parent_body_declaration(selected).is_some_and(|d| d.is(NodeKind::Initializer))
        {
            crate::correction::local_corrections::uncaught_exception(env, ctx, problem, proposals).await;
        }
        return;
    }
    let Some(type_decl) = selected.parent().filter(|p| p.is(NodeKind::TypeDeclaration)) else { return };
    let Some(binding) = type_decl.binding() else { return };
    let Some(superclass) = binding.superclass() else { return };
    let type_name = type_decl.child("name").map(|n| n.identifier()).unwrap_or_default();
    for constructor in superclass.declared_methods().unwrap_or_default() {
        if !constructor.is_constructor() || constructor.modifiers() & modifier::PRIVATE != 0 {
            continue;
        }
        let types: Vec<&str> = constructor.parameter_types().iter().map(|t| t.name()).collect();
        let signature = format!("{type_name}({})", types.join(","));
        let label = messages::format(messages::correction("ConstructorFromSuperclassProposal_description"), &[&signature]);
        let change = ConstructorFromSuperclass { ast: ctx.ast.clone(), type_declaration: type_decl.id, constructor: constructor.key().to_owned() };
        proposals.push(Proposal::new(label, kind::QUICK_FIX, relevance::ADD_CONSTRUCTOR_FROM_SUPER_CLASS, Change::Lazy(Box::new(change))));
    }
}

struct ConstructorFromSuperclass {
    ast: Arc<Ast>,
    type_declaration: NodeId,
    /// Key of the superclass constructor binding.
    constructor: String,
}

#[tower_lsp::async_trait]
impl LazyChange for ConstructorFromSuperclass {
    async fn compute(&self, env: &Env<'_>) -> anyhow::Result<Vec<CuChange>> {
        let ast = &self.ast;
        let options = env.options(&ast.uri).await;
        let profile = crate::features::accessors::profile(env.dispatcher, &tower_lsp::lsp_types::Url::parse(&ast.uri)?).await;
        let type_decl = ast.node(self.type_declaration);
        let super_constructor = ast.binding_by_key(&self.constructor).ok_or_else(|| anyhow::anyhow!("no super constructor binding"))?;
        let type_name = type_decl.child("name").map(|n| n.identifier()).unwrap_or_default();

        let mut imports = ImportRewrite::create_for_corrections(ast.clone(), &options);
        let context = ConstructorImportContext {
            ast: ast.clone(),
            declaration: Some(type_decl.id),
            nullness: crate::rewrite::import_rewrite::nullness::Filter::create(ast, Some(type_decl.id), &options),
        };
        let mut rw = ASTRewrite::new(ast.clone());

        let decl = rw.new_node(NodeKind::MethodDeclaration);
        rw.put_simple(decl, "constructor", "true");
        let modifiers = rw.new_modifiers(super_constructor.modifiers());
        rw.put_list(decl, "modifiers", modifiers);
        rw.put_list(decl, "typeParameters", Vec::new());
        let name = rw.new_simple_name(&type_name);
        rw.put_child(decl, "name", name);

        // `StubUtility.suggestArgumentNames(project, binding)`: the declared names, else suggestions by type.
        let parameter_types = super_constructor.parameter_types();
        let declared = &super_constructor.data().parameter_names;
        let mut taken: Vec<String> = Vec::new();
        let mut parameter_names: Vec<String> = Vec::new();
        for (i, parameter_type) in parameter_types.iter().enumerate() {
            let name = match declared.get(i).filter(|n| !n.is_empty() && declared.len() == parameter_types.len()) {
                Some(n) => n.clone(),
                None => names::argument_name_suggestions(*parameter_type, &taken, &options).into_iter().next().unwrap_or_else(|| format!("arg{i}")),
            };
            taken.push(name.clone());
            parameter_names.push(name);
        }

        let mut parameters = Vec::new();
        for (parameter_type, parameter_name) in parameter_types.iter().zip(&parameter_names) {
            let parameter = rw.new_node(NodeKind::SingleVariableDeclaration);
            let type_node = imports.add_import_type(*parameter_type, &mut rw, &context, TypeLocation::LocalVariable);
            rw.put_child(parameter, "type", type_node);
            let name = rw.new_simple_name(parameter_name);
            rw.put_child(parameter, "name", name);
            rw.put_simple(parameter, "varargs", "false");
            parameters.push(parameter);
            // `addLinkedRanges`; the argument of the `super(..)` call is part of a string placeholder and has no position.
            snippet_edits::add_linked_position(&mut rw, &format!("arg_type_{parameter_name}"), type_node, false);
            snippet_edits::add_linked_position(&mut rw, &format!("arg_name_{parameter_name}"), name, false);
        }
        rw.put_list(decl, "parameters", parameters);

        let mut thrown = Vec::new();
        for exception in super_constructor.exception_types() {
            thrown.push(imports.add_import_type(exception, &mut rw, &context, TypeLocation::Exception));
        }
        rw.put_list(decl, "thrownExceptionTypes", thrown);

        let invocation = format!("super({});", parameter_names.join(", "));
        let placeholder = crate::correction::unresolved_elements::new_method::method_body_content(&profile, &options, true, &type_name, &type_name, &invocation)?;
        let statements = match placeholder {
            Some(p) => vec![rw.create_string_placeholder(&p, NodeKind::ReturnStatement)],
            None => Vec::new(),
        };
        let block = rw.new_block(statements);
        rw.put_child(decl, "body", block);

        // `rewrite.getListRewrite(fTypeNode, BODY_DECLARATIONS_PROPERTY).insertFirst(newMethodDecl, null)`
        rw.list_insert_at(RNode::Orig(type_decl.id), "bodyDeclarations", decl, 0);
        Ok(vec![CuChange::rewrite(rw).with_imports(imports)])
    }
}
