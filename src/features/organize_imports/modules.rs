//! `OrganizeImportsOperation.findRequiredModules`: the modules that a unit's
//! types come from and that its `module-info.java` does not read yet.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use serde_json::json;
use tower_lsp::lsp_types::{TextEdit, Url};

use crate::analysis::dispatcher::Dispatcher;
use crate::correction::requires_module::{add_requires, module_ast, module_info, project_module};
use crate::correction::CuChange;
use crate::project::{ClasspathEntry, EntryKind, Project, Workspace};
use crate::semantic_ast::{Ast, Node, NodeKind};

/// The missing modules by module descriptor, combined across source files.
pub(crate) type RequiredModules = BTreeMap<Url, BTreeSet<String>>;

#[derive(serde::Deserialize)]
struct TypeModule {
    module: String,
    library: String,
    system: bool,
    exported: bool,
}

/// Where a type was found.
enum Root<'a> {
    Project(&'a Project),
    Library(&'a Path),
}

/// Adds the modules that `types`, referenced by the unit `uri`, need.
pub(crate) async fn collect(d: &Dispatcher, uri: &Url, types: &BTreeSet<String>, out: &mut RequiredModules) {
    if let Some((descriptor, names)) = find_required_modules(d, uri, types).await {
        if !names.is_empty() {
            out.entry(descriptor).or_default().extend(names);
        }
    }
}

async fn find_required_modules(d: &Dispatcher, uri: &Url, types: &BTreeSet<String>) -> Option<(Url, BTreeSet<String>)> {
    let workspace = d.workspace.read().unwrap_or_else(|e| e.into_inner()).clone();
    let project = workspace.project_for_uri(uri)?;
    let (options, _) = d.options_for(Some(uri)).await;
    let compliance = options.get("org.eclipse.jdt.core.compiler.compliance").map_or("1.8", String::as_str);
    if crate::features::completion::version_less_than(compliance, "9") {
        return None;
    }
    let path = module_info(project)?;
    let ast = module_ast(d, &path).await?;
    let module = ast.root().child("module")?;
    let current = module.child("name")?.identifier();

    let mut request = d.context_for(Some(uri)).await;
    request.files.clear();
    let mut names = BTreeSet::new();
    let mut in_libraries = Vec::new();
    for name in types {
        // `IJavaProject.findType`: sources before libraries.
        let Some((owner, package)) = workspace.project_closure(project).into_iter().find_map(|p| Some((p, declaring_package(p, name)?))) else {
            in_libraries.push(name.as_str());
            continue;
        };
        if owner.name == project.name || !on_module_path(&workspace, project, &Root::Project(owner), false, &mut HashSet::new()) {
            continue;
        }
        let Some(module) = project_module(owner) else { continue };
        if let Some(descriptor) = module_info(owner) {
            let Some(ast) = module_ast(d, &descriptor).await else { continue };
            if !exports(&ast, &package, &current) {
                continue;
            }
        }
        names.insert(module);
    }
    if !in_libraries.is_empty() {
        let query = json!({ "op": "typeModules", "names": in_libraries, "current": current });
        let found: BTreeMap<String, TypeModule> =
            d.code_assist(&request, uri.as_str(), 0, query).await.ok().and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
        for found in found.into_values() {
            let reachable = found.system || on_module_path(&workspace, project, &Root::Library(Path::new(&found.library)), false, &mut HashSet::new());
            if reachable && found.exported {
                names.insert(found.module);
            }
        }
    }
    names.remove(&current);
    names.remove("java.base");
    if !names.is_empty() {
        for name in readable_modules(d, &workspace, project, &request, uri, &ast).await {
            names.remove(&name);
        }
    }
    Some((Url::from_file_path(path).ok()?, names))
}

/// `collectReadableModules` over the modules the descriptor requires.
async fn readable_modules(
    d: &Dispatcher,
    workspace: &Workspace,
    project: &Project,
    request: &crate::analysis::dispatcher::RequestContext,
    uri: &Url,
    ast: &Ast,
) -> BTreeSet<String> {
    let mut readable = BTreeSet::new();
    let mut pending = requires(ast, false);
    while let Some(name) = pending.pop() {
        if !readable.insert(name.clone()) {
            continue;
        }
        let declaring = workspace.project_closure(project).into_iter().find(|p| p.name != project.name && project_module(p).as_deref() == Some(&name));
        if let Some(descriptor) = declaring.and_then(module_info) {
            if let Some(ast) = module_ast(d, &descriptor).await {
                pending.extend(requires(&ast, true));
            }
        }
    }
    let query = json!({ "op": "readableModules", "names": readable });
    if let Ok(found) = d.code_assist(request, uri.as_str(), 0, query).await {
        readable.extend(found.as_array().into_iter().flatten().filter_map(|n| n.as_str().map(str::to_owned)));
    }
    readable
}

fn directives(ast: &Ast, kind: NodeKind) -> Vec<Node<'_>> {
    ast.root().child("module").map(|m| m.list("moduleDirectives")).unwrap_or_default().into_iter().filter(|d| d.is(kind)).collect()
}

fn requires(ast: &Ast, transitive_only: bool) -> Vec<String> {
    let source = &ast.source;
    directives(ast, NodeKind::RequiresDirective)
        .into_iter()
        .filter(|d| {
            !transitive_only
                || d.list("modifiers").iter().any(|m| String::from_utf16_lossy(&source[m.start()..m.end()]) == "transitive")
        })
        .filter_map(|d| d.child("name"))
        .map(|n| n.identifier())
        .collect()
}

fn exports(ast: &Ast, package: &str, current: &str) -> bool {
    directives(ast, NodeKind::ExportsDirective).into_iter().filter(|d| d.child("name").is_some_and(|n| n.identifier() == package)).any(|d| {
        let targets = d.list("modules");
        targets.is_empty() || targets.iter().any(|t| t.identifier() == current)
    })
}

/// The package of `name` if a source folder of `project` declares it or its top-level type.
fn declaring_package(project: &Project, name: &str) -> Option<String> {
    let mut top_level = name;
    loop {
        let file = PathBuf::from(format!("{}.java", top_level.replace('.', "/")));
        if project.source_folders.iter().any(|folder| folder.path.join(&file).is_file()) {
            return Some(top_level.rsplit_once('.').map_or("", |(package, _)| package).to_owned());
        }
        top_level = top_level.rsplit_once('.')?.0;
    }
}

/// `isOnModulePath(project, root, exportedOnly, visited)`.
fn on_module_path(workspace: &Workspace, project: &Project, root: &Root<'_>, exported_only: bool, visited: &mut HashSet<String>) -> bool {
    if !visited.insert(project.name.clone()) {
        return false;
    }
    let mut entries: Vec<(&ClasspathEntry, bool, bool)> = Vec::new();
    for entry in &project.classpath {
        let modular = is_modular(entry);
        entries.push((entry, entry.exported, modular));
        entries.extend(entry.children.iter().map(|child| (child, child.exported || entry.exported, modular || is_modular(child))));
    }
    entries.into_iter().any(|(entry, exported, modular)| {
        if !modular || exported_only && !exported {
            return false;
        }
        match (entry.kind, root) {
            (EntryKind::Library | EntryKind::Variable, Root::Library(path)) => {
                entry.location.as_deref() == Some(*path) || Path::new(&entry.path) == *path
            }
            (EntryKind::Project, _) => {
                let name = entry.path.trim_start_matches('/');
                matches!(root, Root::Project(p) if p.name == name)
                    || workspace.project(name).is_some_and(|p| on_module_path(workspace, p, root, true, visited))
            }
            _ => false,
        }
    })
}

fn is_modular(entry: &ClasspathEntry) -> bool {
    entry.attribute("module").is_some_and(|v| v.eq_ignore_ascii_case("true"))
}

/// The `requires` edit of a module descriptor.
pub(crate) async fn requires_change(d: &Dispatcher, descriptor: &Url, names: &BTreeSet<String>) -> Option<CuChange> {
    let ast = module_ast(d, &crate::project::uri_to_path(descriptor)?).await?;
    requires_rewrite(&ast, names).map(CuChange::rewrite)
}

pub(crate) fn requires_rewrite(ast: &std::sync::Arc<Ast>, names: &BTreeSet<String>) -> Option<crate::rewrite::ASTRewrite> {
    let module = ast.root().child("module")?;
    let present = requires(ast, false);
    let missing: Vec<&str> = names.iter().filter(|n| !present.contains(n)).map(String::as_str).collect();
    (!missing.is_empty()).then(|| add_requires(ast, module, missing))
}

/// The text edits of a module descriptor's missing `requires`.
pub(crate) async fn requires_edits(env: &crate::features::formatting::FormatEnv<'_>, descriptor: &Url, names: &BTreeSet<String>) -> Vec<TextEdit> {
    let Some(CuChange { ast, rewrite: Some(rewrite), .. }) = requires_change(env.dispatcher, descriptor, names).await else { return Vec::new() };
    let options = env.jdt_options(Some(descriptor)).await;
    match crate::rewrite::formatter::rewrite_with_bridge(&rewrite, &options, env.dispatcher).await {
        Ok(tree) => crate::correction::edit::tree_to_text_edits(&ast.source, &tree),
        Err(error) => {
            tracing::warn!(%descriptor, %error, "Problem adding module requirements");
            Vec::new()
        }
    }
}
