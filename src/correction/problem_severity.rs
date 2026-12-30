//! `ConfigureProblemSeveritySubProcessor`: ignore a configurable problem in
//! the whole project.

use serde_json::json;

use super::edit::Env;
use super::{kind, messages, relevance, Context, ProblemLocation, Proposal};
use crate::semantic_ast::irritants::option_key_for_problem;

pub const COMMAND: &str = "java.project.configureProblemSeverity";

/// `addConfigureProblemSeverityProposal`. Standalone files share the default
/// project, so they don't get it.
pub fn configure_problem_severity(env: &Env<'_>, ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) {
    let Some(option) = option_key_for_problem(problem.problem_id) else { return };
    let Ok(uri) = tower_lsp::lsp_types::Url::parse(&ctx.ast.uri) else { return };
    let location = {
        let workspace = env.dispatcher.workspace.read().unwrap_or_else(|e| e.into_inner());
        workspace.project_for_uri(&uri).filter(|p| p.name != crate::project::DEFAULT_PROJECT_NAME).map(|p| p.root.clone())
    };
    let Some(location) = location.and_then(|root| tower_lsp::lsp_types::Url::from_file_path(root).ok()) else { return };
    // `IProject.getLocationURI().toString()`.
    let project = location.as_str().replacen("file:///", "file:/", 1);
    proposals.push(Proposal::command(
        messages::ls_correction("ConfigureProblemSeveritySubProcessor_ignore_project_name"),
        kind::QUICK_FIX,
        relevance::CONFIGURE_PROBLEM_SEVERITY,
        COMMAND,
        vec![json!(project), json!({ option: "ignore" }), json!(ctx.ast.uri)],
    ));
}
