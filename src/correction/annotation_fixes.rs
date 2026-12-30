//! Annotation quick fixes jdt.ls 1.64 enables: `VarargsWarningsBaseSubProcessor`
//! (`@SafeVarargs`), `Java50FixCore` (`@Override` / `@Deprecated`),
//! `TypeAnnotationFixCore` and `TypeArgumentMismatchBaseSubProcessor`.

use std::sync::Arc;

use super::edit::Env;
use super::modifier_corrections::{find_declaring_node, Units};
use super::{kind, messages, relevance, Change, Context, CuChange, LazyChange, ProblemLocation, Proposal};
use crate::rewrite::import_rewrite::ImportRewrite;
use crate::rewrite::{ASTRewrite, RNode};
use crate::semantic_ast::resolve::normalized_node;
use crate::semantic_ast::{modifier as m, problem as p, Ast, Node, NodeKind};

/// `ASTResolving.findParentMethodDeclaration(node)`.
fn parent_method_declaration(node: Node<'_>) -> Option<Node<'_>> {
    let mut current = Some(node);
    while let Some(n) = current {
        if n.is(NodeKind::MethodDeclaration) {
            return Some(n);
        }
        if n.kind().is_body_declaration() || matches!(n.kind(), NodeKind::AnonymousClassDeclaration | NodeKind::LambdaExpression) {
            return None;
        }
        current = n.parent();
    }
    None
}

/// `createAddSafeVarargsProposals`.
pub fn add_safe_varargs(ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(method) = problem.covering_node(ctx.ast()).and_then(parent_method_declaration) else { return };
    let Some(binding) = method.binding() else { return };
    if binding.modifiers() & (m::STATIC | m::FINAL | m::PRIVATE) == 0 && !binding.is_constructor() {
        return;
    }
    let change = AddSafeVarargs { source: ctx.ast.clone(), target_uri: None, method: binding.key().to_owned() };
    proposals.push(Proposal::new(messages::correction("VarargsWarningsSubProcessor_add_safevarargs_label"), kind::QUICK_FIX, relevance::ADD_SAFEVARARGS, Change::Lazy(Box::new(change))));
}

/// `createAddSafeVarargsToDeclarationProposals`.
pub async fn add_safe_varargs_to_declaration(env: &Env<'_>, ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(covering) = problem.covering_node(ctx.ast()).filter(|n| matches!(n.kind(), NodeKind::MethodInvocation | NodeKind::ClassInstanceCreation)) else { return };
    let Some(binding) = covering.method_binding() else { return };
    let Some(declaring) = binding.declaring_class().filter(|d| d.is_from_source()) else { return };
    let units = Units::load(env, &ctx.ast.uri).await;
    let Some(target_uri) = units.find(ctx.ast(), declaring) else { return };
    let label = messages::format(messages::correction("VarargsWarningsSubProcessor_add_safevarargs_to_method_label"), &[binding.name()]);
    let method = binding.method_declaration().unwrap_or(binding).key().to_owned();
    let change = AddSafeVarargs { source: ctx.ast.clone(), target_uri, method };
    proposals.push(Proposal::new(label, kind::QUICK_FIX, relevance::ADD_SAFEVARARGS, Change::Lazy(Box::new(change))));
}

/// `AddSafeVarargsProposalCore`.
struct AddSafeVarargs {
    source: Arc<Ast>,
    /// The unit declaring the method when it isn't the invocation's.
    target_uri: Option<String>,
    method: String,
}

#[tower_lsp::async_trait]
impl LazyChange for AddSafeVarargs {
    async fn compute(&self, env: &Env<'_>) -> anyhow::Result<Vec<CuChange>> {
        let ast = match &self.target_uri {
            Some(uri) => crate::semantic_ast::fetch(env.dispatcher, &tower_lsp::lsp_types::Url::parse(uri)?).await?,
            None => self.source.clone(),
        };
        let Some(method) = find_declaring_node(&ast, &self.method).filter(|n| n.is(NodeKind::MethodDeclaration)) else { return Ok(Vec::new()) };
        let options = env.options(&ast.uri).await;
        let mut rw = ASTRewrite::new(ast.clone());
        let mut imports = ImportRewrite::create_for_corrections(ast.clone(), &options);
        let context = super::type_mismatch::proposals::import_context(&ast, method, &options);
        let name = imports.add_import("java.lang.SafeVarargs", &context);
        insert_marker_annotation(&mut rw, method, &name);
        Ok(vec![CuChange::rewrite(rw).with_imports(imports)])
    }
}

fn insert_marker_annotation(rw: &mut ASTRewrite, declaration: Node<'_>, name: &str) {
    let annotation = rw.new_node(NodeKind::MarkerAnnotation);
    let type_name = rw.new_name(name);
    rw.put_child(annotation, "typeName", type_name);
    rw.list_insert_first(RNode::Orig(declaration.id), "modifiers", annotation);
}

/// `createRemoveSafeVarargsProposals`.
pub fn remove_safe_varargs(ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(method) = problem.covering_node(ctx.ast()).filter(|n| n.is(NodeKind::MethodDeclaration)) else { return };
    // The last marker annotation when none resolves to SafeVarargs.
    let mut annotation = None;
    for modifier in method.list("modifiers").into_iter().filter(|n| n.is(NodeKind::MarkerAnnotation)) {
        annotation = Some(modifier);
        let resolved = ctx.ast.data(modifier.id).annotation.as_ref().map(|a| ctx.ast.binding(a.annotation_type).name().to_owned());
        if resolved.as_deref() == Some("SafeVarargs") {
            break;
        }
    }
    let Some(annotation) = annotation else { return };
    let mut rw = ASTRewrite::new(ctx.ast.clone());
    rw.remove(RNode::Orig(annotation.id));
    proposals.push(Proposal::rewrite(messages::correction("VarargsWarningsSubProcessor_remove_safevarargs_label"), kind::QUICK_FIX, relevance::REMOVE_SAFEVARARGS, rw));
}

/// `Java50FixCore.getDeclaringNode(selectedNode)`, body declarations only.
fn declaring_node(selected: Node<'_>) -> Option<Node<'_>> {
    if selected.is(NodeKind::MethodDeclaration) {
        return Some(selected);
    }
    if !selected.is(NodeKind::SimpleName) || !selected.location_is("name") {
        return None;
    }
    let parent = selected.parent()?;
    match parent.kind() {
        NodeKind::MethodDeclaration | NodeKind::TypeDeclaration | NodeKind::EnumConstantDeclaration => Some(parent),
        NodeKind::VariableDeclarationFragment => parent.parent().filter(|n| n.kind().is_body_declaration()),
        _ => None,
    }
}

/// `ModifierCorrectionSubProcessor.addOverrideAnnotationProposal`.
pub fn add_override_annotation(ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(declaration) = problem.covering_node(ctx.ast()).and_then(declaring_node) else { return };
    let mut rw = ASTRewrite::new(ctx.ast.clone());
    insert_marker_annotation(&mut rw, declaration, "Override");
    proposals.push(Proposal::rewrite(messages::fix("Java50Fix_AddOverride_description"), kind::QUICK_FIX, relevance::ADD_OVERRIDE_ANNOTATION, rw));
}

/// `ModifierCorrectionSubProcessor.addDeprecatedAnnotationProposal`.
pub fn add_deprecated_annotation(ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(declaration) = problem.covering_node(ctx.ast()).and_then(declaring_node) else { return };
    let mut rw = ASTRewrite::new(ctx.ast.clone());
    // getCopyAnnotation: a member repeats the `@Deprecated(...)` of its type.
    let copied = (problem.problem_id == p::MemberOfDeprecatedTypeNotDeprecated)
        .then(|| declaration.ancestors().find(|n| n.kind().is_abstract_type_declaration()))
        .flatten()
        .and_then(|t| {
            t.list("modifiers")
                .into_iter()
                .filter(|n| matches!(n.kind(), NodeKind::NormalAnnotation | NodeKind::SingleMemberAnnotation) && n.child("typeName").is_some_and(|n| n.source_text() == "Deprecated"))
                .last()
        });
    match copied {
        Some(annotation) => {
            let copy = rw.create_copy_target(annotation.id);
            rw.list_insert_first(RNode::Orig(declaration.id), "modifiers", copy);
        }
        None => insert_marker_annotation(&mut rw, declaration, "Deprecated"),
    }
    proposals.push(Proposal::rewrite(messages::fix("Java50Fix_AddDeprecated_description"), kind::QUICK_FIX, relevance::ADD_DEPRECATED_ANNOTATION, rw));
}

/// `TypeArgumentMismatchBaseSubProcessor.addRemoveMismatchedArgumentProposals`.
pub fn remove_mismatched_arguments(ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(selected) = problem.covered_node(ctx.ast()).filter(|n| n.is(NodeKind::SimpleName)) else { return };
    let parameterized = normalized_node(selected);
    if !parameterized.is(NodeKind::ParameterizedType) {
        return;
    }
    let Some(raw) = parameterized.child("type") else { return };
    let mut rw = ASTRewrite::new(ctx.ast.clone());
    let moved = rw.create_move_target(raw.id);
    rw.replace(RNode::Orig(parameterized.id), Some(moved));
    proposals.push(Proposal::rewrite(messages::correction("TypeArgumentMismatchSubProcessor_removeTypeArguments"), kind::QUICK_FIX, relevance::REMOVE_TYPE_ARGUMENTS, rw));
}

/// `MoveTypeAnnotationRewriteOperation.determineNewAnnotationTarget(annotation)`.
fn new_annotation_target(annotation: Node<'_>) -> Option<Node<'_>> {
    let parent = annotation.parent()?;
    let mut typ = match parent.kind() {
        NodeKind::MethodDeclaration => {
            if let Some(dimension) = parent.list("extraDimensions2").first() {
                return Some(*dimension);
            }
            parent.child("returnType2")?
        }
        NodeKind::FieldDeclaration | NodeKind::SingleVariableDeclaration | NodeKind::VariableDeclarationStatement => parent.child("type")?,
        NodeKind::SimpleType => parent.parent().filter(|n| n.is(NodeKind::QualifiedType))?,
        _ => return None,
    };
    if typ.is(NodeKind::PrimitiveType) {
        return None;
    }
    if typ.is(NodeKind::ParameterizedType) {
        typ = typ.child("type")?;
    }
    if typ.kind().is_annotatable_type() {
        return Some(typ);
    }
    if typ.is(NodeKind::ArrayType) {
        return typ.list("dimensions").first().copied();
    }
    None
}

/// `TypeAnnotationSubProcessor.addMoveTypeAnnotationToTypeProposal`.
pub fn move_type_annotation(ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(annotation) = problem.covering_node(ctx.ast()).filter(|n| n.kind().is_annotation()) else { return };
    let target = new_annotation_target(annotation);
    let mut rw = ASTRewrite::new(ctx.ast.clone());
    if let Some(target) = target {
        let moved = rw.create_move_target(annotation.id);
        match target.kind() {
            NodeKind::SimpleType => {
                // `a.b.C` -> `a.b.@A C`
                let Some(name) = target.child("name").filter(|n| n.is(NodeKind::QualifiedName)) else { return };
                let (Some(qualifier), Some(simple)) = (name.child("qualifier"), name.child("name")) else { return };
                let qualifier = rw.create_move_target(qualifier.id);
                let simple = rw.create_move_target(simple.id);
                let qualified = rw.new_node(NodeKind::NameQualifiedType);
                rw.put_child(qualified, "qualifier", qualifier);
                rw.put_list(qualified, "annotations", vec![moved]);
                rw.put_child(qualified, "name", simple);
                rw.replace(RNode::Orig(target.id), Some(qualified));
            }
            NodeKind::NameQualifiedType | NodeKind::QualifiedType | NodeKind::Dimension => rw.list_insert_last(RNode::Orig(target.id), "annotations", moved),
            _ => {}
        }
    }
    rw.remove(RNode::Orig(annotation.id));
    let label = messages::fix(if target.is_some() { "TypeAnnotationFix_move" } else { "TypeAnnotationFix_remove" });
    proposals.push(Proposal::rewrite(label, kind::QUICK_FIX, relevance::REMOVE_REDUNDANT_NULLNESS_ANNOTATION, rw));
}
