//! `AddModuleRequiresCorrectionProposalCore`,
//! `UnresolvedElementsBaseSubProcessor.collectRequiresModuleProposals` and
//! `ReorgCorrectionsBaseSubProcessor.addImportNotFoundProposals`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Value};
use tower_lsp::lsp_types::Url;

use super::edit::Env;
use super::unresolved_elements::{new_type, variables::type_kinds as tk};
use super::{kind, messages, relevance, Context, ProblemLocation, Proposal};
use crate::project::Project;
use crate::rewrite::{ASTRewrite, RNode};
use crate::semantic_ast::{Ast, Node, NodeKind};

/// `importNotFoundProposals(context, problem, proposals)`: whether the problem is in an import.
pub async fn import_not_found(env: &Env<'_>, ctx: &Context, problem: &ProblemLocation, proposals: &mut Vec<Proposal>) -> bool {
    let Some(selected) = problem.covering_node(ctx.ast()) else { return false };
    let import = if selected.is(NodeKind::ImportDeclaration) { Some(selected) } else { selected.ancestors().find(|n| n.is(NodeKind::ImportDeclaration)) };
    let Some(import) = import else { return false };
    let Some(mut name) = import.child("name") else { return true };
    let on_demand = import.flag("onDemand");
    if !on_demand && import.flag("static") {
        name = name.child("qualifier").unwrap_or(name);
    }
    requires_module(env, ctx, name, relevance::IMPORT_NOT_FOUND_ADD_REQUIRES_MODULE, proposals, on_demand).await;
    if !on_demand {
        new_type::new_type_proposals(env, ctx, name, tk::REF_TYPES, relevance::IMPORT_NOT_FOUND_NEW_TYPE, proposals).await;
    }
    true
}

/// `collectRequiresModuleProposals(cu, node, relevance, proposals, isOnDemand)`.
pub async fn requires_module(env: &Env<'_>, ctx: &Context, node: Node<'_>, relevance: i32, proposals: &mut Vec<Proposal>, on_demand: bool) {
    let Ok(uri) = Url::parse(&ctx.ast.uri) else { return };
    let options = env.options(&ctx.ast.uri).await;
    let compliance = options.get("org.eclipse.jdt.core.compiler.compliance").map_or("1.8", String::as_str);
    if crate::features::completion::version_less_than(compliance, "9") {
        return;
    }
    let name = if node.is(NodeKind::SimpleName) && !on_demand {
        // The unit's own package: its module is the current one.
        return;
    } else {
        node.identifier()
    };
    let workspace = env.dispatcher.workspace.read().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(project) = workspace.project_for_uri(&uri) else { return };
    let Some(module_info) = module_info(project) else { return };
    let Some(module_ast) = module_ast(env.dispatcher, &module_info).await else { return };
    let Some(module) = module_ast.root().child("module") else { return };
    let current = module.child("name").map(|n| n.identifier()).unwrap_or_default();
    let mut request = env.dispatcher.context_for(Some(&uri)).await;
    request.files.clear();

    // On demand: a package, else a type; otherwise a type.
    let mut names = Vec::new();
    for package in if on_demand { &[true, false][..] } else { &[false][..] } {
        for other in workspace.project_closure(project) {
            if other.name != project.name && declares(other, &name, *package) {
                names.extend(project_module(other));
            }
        }
        let query = json!({ "op": "modulesDeclaring", "name": name, "package": package });
        if let Ok(found) = env.dispatcher.code_assist(&request, uri.as_str(), 0, query).await {
            names.extend(found.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned));
        }
        if !names.is_empty() {
            break;
        }
    }
    let required: Vec<String> =
        module.list("moduleDirectives").iter().filter(|d| d.is(NodeKind::RequiresDirective)).filter_map(|d| d.child("name")).map(|n| n.identifier()).collect();
    let mut seen = std::collections::HashSet::new();
    for name in names {
        if name != current && !required.contains(&name) && seen.insert(name.clone()) {
            let label = messages::format(messages::correction("UnresolvedElementsSubProcessor_add_requires_module_info"), &[&name]);
            proposals.push(Proposal::rewrite(label, kind::QUICK_FIX, relevance, add_requires(&module_ast, module, [name.as_str()])));
        }
    }
}

/// `createAddRequiresChange()`: after the last `requires`, else at the end.
pub(crate) fn add_requires<'n>(ast: &Arc<Ast>, module: Node<'_>, names: impl IntoIterator<Item = &'n str>) -> ASTRewrite {
    let mut rw = ASTRewrite::new(ast.clone());
    let mut last = module.list("moduleDirectives").into_iter().filter(|d| d.is(NodeKind::RequiresDirective)).last().map(|d| RNode::Orig(d.id));
    for name in names {
        let directive = requires_directive(&mut rw, name);
        match last {
            Some(last) => rw.list_insert_after(RNode::Orig(module.id), "moduleDirectives", directive, last),
            None => rw.list_insert_last(RNode::Orig(module.id), "moduleDirectives", directive),
        }
        last = Some(directive);
    }
    rw
}

fn requires_directive(rw: &mut ASTRewrite, name: &str) -> RNode {
    let directive = rw.new_node(NodeKind::RequiresDirective);
    let mut full: Option<RNode> = None;
    for segment in name.split('.') {
        let simple = rw.new_simple_name(segment);
        full = Some(match full {
            Some(qualifier) => {
                let qualified = rw.new_node(NodeKind::QualifiedName);
                rw.put_child(qualified, "qualifier", qualifier);
                rw.put_child(qualified, "name", simple);
                qualified
            }
            None => simple,
        });
    }
    if let Some(name) = full {
        rw.put_child(directive, "name", name);
    }
    directive
}

pub(crate) fn module_info(project: &Project) -> Option<PathBuf> {
    project.source_folders.iter().map(|folder| folder.path.join("module-info.java")).find(|path| path.is_file())
}

pub(crate) async fn module_ast(dispatcher: &crate::analysis::dispatcher::Dispatcher, path: &Path) -> Option<Arc<Ast>> {
    let uri = Url::from_file_path(path).ok()?;
    let request = dispatcher.context_for(Some(&uri)).await;
    crate::semantic_ast::fetch_with(dispatcher, uri.as_str(), request).await.ok()
}

/// Whether a source folder of `project` declares the package or type `name`.
fn declares(project: &Project, name: &str, package: bool) -> bool {
    let relative = name.replace('.', "/");
    project.source_folders.iter().any(|folder| {
        let path = folder.path.join(&relative);
        if package {
            return std::fs::read_dir(path).is_ok_and(|mut entries| entries.any(|e| e.is_ok_and(|e| e.path().extension().is_some_and(|x| x == "java"))));
        }
        path.with_extension("java").is_file()
    })
}

/// `getModuleDescription(project)`: the declared module, else the automatic one.
pub(crate) fn project_module(project: &Project) -> Option<String> {
    if let Some(path) = module_info(project) {
        return declared_module(&std::fs::read_to_string(path).ok()?);
    }
    // AutomaticModuleNaming.determineAutomaticModuleNameFromFileName
    let name: Vec<&str> = project.name.split(|c: char| !c.is_alphanumeric()).filter(|s| !s.is_empty()).collect();
    (!name.is_empty()).then(|| name.join("."))
}

/// The name in a `module-info.java`.
fn declared_module(source: &str) -> Option<String> {
    let mut code = String::new();
    let mut rest = source;
    // Comments may mention the word "module".
    while let Some(start) = rest.find("/*").into_iter().chain(rest.find("//")).min() {
        code.push_str(&rest[..start]);
        code.push(' ');
        let (end, skip) = if rest[start..].starts_with("/*") { (rest[start + 2..].find("*/").map(|i| i + 2), 2) } else { (rest[start..].find('\n'), 0) };
        rest = end.map_or("", |i| &rest[start + i + skip..]);
    }
    code.push_str(rest);
    let mut words = code.split(|c: char| c.is_whitespace() || c == '{');
    words.find(|w| *w == "module")?;
    words.find(|w| !w.is_empty()).map(str::to_owned)
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_the_declared_module_name() {
        let source = "/* the module x */\n// module y\n@Deprecated open module a.b{\n}\n";
        assert_eq!(Some("a.b"), super::declared_module(source).as_deref());
    }
}
