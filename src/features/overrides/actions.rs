//! SourceAssistProcessor's override/implement prompt actions.
use crate::correction::{
    edit::Env,
    handler::{priority, ActionData, Entry, Request},
    kind, Proposal,
};
use crate::features::accessors;
use crate::semantic_ast::NodeKind;
use tower_lsp::lsp_types::{CodeAction, CodeActionOrCommand, Command};
pub(crate) async fn actions(_env: &Env<'_>, req: &Request<'_>) -> Vec<(Entry, Option<Proposal>)> {
    if !crate::features::preferences::extended_capability("overrideMethodsPromptSupport") {
        return Vec::new();
    }
    if ["module-info.java", "package-info.java"]
        .iter()
        .any(|name| req.uri.path().ends_with(name))
    {
        return Vec::new();
    }
    let covered = accessors::actions::fully_covered(req);
    let nodes = if covered.is_empty() {
        req.context.covering_node().into_iter().collect()
    } else {
        covered
    };
    // `getSelectionType(context)`: the type around the selection, else the
    // primary type of the unit. An annotation type overrides nothing.
    let is_annotation = |n: &crate::semantic_ast::Node<'_>| n.is(NodeKind::AnnotationTypeDeclaration);
    let enclosing = nodes.first().and_then(|first| {
        std::iter::once(*first).chain(first.ancestors()).find(|n| {
            n.kind().is_abstract_type_declaration() || n.is(NodeKind::AnonymousClassDeclaration)
        })
    });
    match enclosing {
        Some(selected) if is_annotation(&selected) => return Vec::new(),
        Some(_) => {}
        None => {
            let stem = req.uri.path().rsplit('/').next().unwrap_or("").trim_end_matches(".java").to_owned();
            let primary = req.context.ast.root().list("types").into_iter()
                .find(|t| t.child("name").is_some_and(|n| n.identifier() == stem));
            if primary.is_none_or(|t| is_annotation(&t)) {
                return Vec::new();
            }
        }
    }
    let quick = nodes.iter().any(|n| accessors::actions::infer_type(*n));
    let mut out = Vec::new();
    for action_kind in [kind::QUICK_ASSIST, kind::SOURCE_OVERRIDE_METHODS] {
        if action_kind == kind::QUICK_ASSIST && !quick {
            continue;
        }
        if req.params.context.only.as_ref().is_some_and(|only| {
            !only.is_empty() && !only.iter().any(|k| action_kind.starts_with(k.as_str()))
        }) {
            continue;
        }
        let title = "Override/Implement Methods...".to_owned();
        let command = Command {
            title: title.clone(),
            command: "java.action.overrideMethodsPrompt".into(),
            arguments: Some(vec![
                serde_json::to_value(req.params).expect("CodeActionParams")
            ]),
        };
        let entry = if crate::features::client_caps::supported_code_action_kind(
            kind::SOURCE_OVERRIDE_METHODS,
        ) {
            Entry {
                action: CodeActionOrCommand::CodeAction(CodeAction {
                    title,
                    kind: Some(action_kind.into()),
                    command: Some(command),
                    diagnostics: Some(Vec::new()),
                    ..Default::default()
                }),
                data: Some(ActionData {
                    proposal: None,
                    priority: priority::GENERATE_OVERRIDE_IMPLEMENT,
                }),
            }
        } else {
            if req.params.context.only.as_ref().is_some_and(|only| {
                !only.is_empty() && !only.iter().any(|k| command.command.starts_with(k.as_str()))
            }) {
                continue;
            }
            Entry::command(command)
        };
        out.push((entry, None));
    }
    out
}
