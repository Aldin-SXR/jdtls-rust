//! `LocalCorrectionsSubProcessor.addMissingHashCodeProposals`.

use std::collections::HashSet;
use std::sync::Arc;

use super::edit::Env;
use super::{kind, messages, relevance, Change, Context, CuChange, LazyChange, ProblemLocation, Proposal};
use crate::features::{hashcode, overrides::operation};
use crate::semantic_ast::{Ast, BindingRef, Node, NodeId, NodeKind};

/// The fields the type's own `equals(Object)` refers to.
fn fields_of_equals(declaration: Node<'_>) -> HashSet<String> {
    let equals = declaration
        .list("bodyDeclarations")
        .into_iter()
        .find(|n| n.is(NodeKind::MethodDeclaration) && n.binding().is_some_and(|m| hashcode::signature(m, "equals")));
    let Some(equals) = equals else { return HashSet::new() };
    equals
        .descendants()
        .filter(|n| n.is(NodeKind::SimpleName))
        .filter_map(|n| n.binding())
        .filter(|b| b.is_variable() && b.is_field())
        .map(|b| b.key().to_owned())
        .collect()
}

/// `Bindings.findMethodInHierarchy(type, "hashCode", [])`.
fn hash_code_in_hierarchy(typ: BindingRef<'_>) -> Option<BindingRef<'_>> {
    let mut current = Some(typ);
    let mut seen = HashSet::new();
    while let Some(t) = current.filter(|t| seen.insert(t.id)) {
        if let Some(method) = t.declared_methods().unwrap_or_default().into_iter().find(|m| hashcode::signature(*m, "hashCode")) {
            return Some(method);
        }
        current = t.superclass();
    }
    None
}

pub fn proposals(ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(name) = problem.covering_node(ctx.ast()).filter(|n| n.kind().is_name() && n.location_is("name")) else { return };
    let Some(declaration) = name.parent().filter(|n| matches!(n.kind(), NodeKind::TypeDeclaration | NodeKind::EnumDeclaration)) else { return };
    let Some(binding) = declaration.binding().filter(|b| b.superclass().is_some()) else { return };
    if binding.declared_fields().unwrap_or_default().iter().any(|f| !f.is_static()) {
        let fields = fields_of_equals(declaration);
        if hashcode::regenerated_fields(ctx, &fields) {
            let change = Regenerate { ast: ctx.ast.clone(), fields };
            proposals.push(Proposal::new(
                messages::ls_correction("LocalCorrectionsSubProcessor_regenerate_hashCode_equals_description"),
                kind::QUICK_FIX,
                relevance::GENERATE_HASHCODE_AND_EQUALS,
                Change::Lazy(Box::new(change)),
            ));
        }
    }
    if hash_code_in_hierarchy(binding).is_none() {
        return;
    }
    let change = OverrideHashCode { ast: ctx.ast.clone(), declaration: declaration.id };
    proposals.push(Proposal::new(
        messages::ls_correction("LocalCorrectionsSubProcessor_override_hashCode_description"),
        kind::QUICK_FIX,
        relevance::OVERRIDE_HASHCODE,
        Change::Lazy(Box::new(change)),
    ));
}

struct Regenerate {
    ast: Arc<Ast>,
    fields: HashSet<String>,
}

#[tower_lsp::async_trait]
impl LazyChange for Regenerate {
    async fn compute(&self, env: &Env<'_>) -> anyhow::Result<Vec<CuChange>> {
        Ok(hashcode::regenerate(env, &self.ast, &self.fields).await?.into_iter().collect())
    }
}

struct OverrideHashCode {
    ast: Arc<Ast>,
    declaration: NodeId,
}

#[tower_lsp::async_trait]
impl LazyChange for OverrideHashCode {
    async fn compute(&self, env: &Env<'_>) -> anyhow::Result<Vec<CuChange>> {
        let Some(method) = self.ast.node(self.declaration).binding().and_then(hash_code_in_hierarchy) else { return Ok(Vec::new()) };
        Ok(vec![operation::create_unimplemented(env, self.ast.clone(), self.declaration, &[method]).await?])
    }
}
