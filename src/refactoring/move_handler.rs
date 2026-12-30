//! Port of jdt.ls `MoveHandler` (`java/getMoveDestinations`, `java/move`).
//!
//! * `moveResource`: compilation units to another package (the Rust
//!   file-move refactoring of `features::file_events`, with the rename
//!   resource operations `MoveCompilationUnitChange` adds).
//! * `moveStaticMember` / `moveTypeToClass`: [`super::move_static`]
//!   (`MoveStaticMembersProcessor`).
//! * `moveTypeToNewFile`: [`super::move_inner`] (`MoveInnerToTopRefactoring`).
//! * `moveInstanceMethod`: [`super::move_instance`]
//!   (`MoveInstanceMethodProcessor`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Map, Value};
use tower_lsp::lsp_types::Url;

use crate::analysis::semantic::diagnostics::Doc16;
use crate::correction::edit::{cu_tree, tree_to_text_edits, Env};
use crate::correction::{Context, CuChange};
use crate::project::{ProjectKind, Workspace};
use crate::semantic_ast::{Ast, BindingRef, Node};

/// `MoveHandler.DEFAULT_PACKAGE_DISPLAYNAME`.
pub const DEFAULT_PACKAGE_DISPLAYNAME: &str = "(default package)";

/// A piece of the converted `WorkspaceEdit` (`ChangeUtil.convertToWorkspaceEdit`).
pub enum Op {
    /// A `TextDocumentEdit`.
    Edits { uri: String, edits: Vec<Value> },
    /// `CreateFile` with `CreateFileOptions(overwrite = false, ignoreIfExists = true)`.
    Create { uri: String },
    /// `RenameFile`.
    Rename { old_uri: String, new_uri: String },
}

/// The `RefactorWorkspaceEdit` of an operation.
/// The change of a move and the problems its condition checks found.
pub struct Moved {
    pub ops: Vec<Op>,
    pub status: super::Status,
}
pub type MoveResult = Result<Moved, String>;

/// Whether a class file on the classpath of `uri` or of a project that depends on it refers to a
/// declaration (`ReferencesInBinaryContext`). References in class files are no part of a search
/// for a declaration in source.
pub async fn has_binary_references(env: &Env<'_>, uri: &tower_lsp::lsp_types::Url, declaration: BindingRef<'_>) -> bool {
    let (owner, member) = if declaration.is_type() { (Some(declaration), None) } else { (declaration.declaring_class(), Some(declaration.name())) };
    let Some(owner) = owner.and_then(|o| o.binary_name()) else { return false };
    let query = json!({ "op": "binaryReferences", "type": owner, "member": member });
    let mut contexts = vec![env.dispatcher.context_for(Some(uri)).await];
    contexts.extend(env.dispatcher.dependent_contexts(uri).await);
    for context in contexts {
        if env.dispatcher.code_assist(&context, uri.as_str(), 0, query.clone()).await.is_ok_and(|found| found == true) {
            return true;
        }
    }
    false
}

/// `RefactorWorkspaceEdit` as JSON: `{ edit }` or `{ errorMessage }`.
fn refactor_edit(result: MoveResult) -> Value {
    match result {
        Ok(moved) => json!({ "edit": assemble(moved.ops) }),
        Err(message) => json!({ "errorMessage": message }),
    }
}

/// `ChangeUtil`: resource operations only reach clients that support them;
/// otherwise the text edits go to `WorkspaceEdit.changes`.
pub fn assemble(ops: Vec<Op>) -> Value {
    if crate::features::client_caps::resource_operations() {
        let changes: Vec<Value> = ops
            .into_iter()
            .map(|op| match op {
                Op::Edits { uri, edits } => json!({ "textDocument": { "uri": uri, "version": null }, "edits": edits }),
                Op::Create { uri } => json!({ "kind": "create", "uri": uri, "options": { "overwrite": false, "ignoreIfExists": true } }),
                Op::Rename { old_uri, new_uri } => json!({ "kind": "rename", "oldUri": old_uri, "newUri": new_uri }),
            })
            .collect();
        json!({ "changes": {}, "documentChanges": changes })
    } else {
        let mut changes = Map::new();
        for op in ops {
            if let Op::Edits { uri, edits } = op {
                match changes.get_mut(&uri) {
                    Some(Value::Array(existing)) => existing.extend(edits),
                    _ => {
                        changes.insert(uri, Value::Array(edits));
                    }
                }
            }
        }
        json!({ "changes": changes })
    }
}

/// The text edits of the changed units (`ChangeUtil.convertTextEdit`).
pub async fn cu_ops(env: &Env<'_>, mut cus: Vec<CuChange>) -> Result<Vec<Op>, String> {
    let mut ops = Vec::new();
    for cu in cus.iter_mut() {
        let tree = cu_tree(env, cu).await.map_err(|e| e.to_string())?;
        let edits = tree_to_text_edits(&cu.ast.source, &tree);
        if edits.is_empty() {
            continue;
        }
        ops.push(Op::Edits { uri: cu.ast.uri.clone(), edits: edits.into_iter().map(|e| serde_json::to_value(e).unwrap_or_default()).collect() });
    }
    Ok(ops)
}

// ─── Parameters ─────────────────────────────────────────────────────────────

/// `JSONUtility.toLsp4jModel`: a value or a JSON-encoded string of it.
fn model(v: &Value) -> Value {
    match v {
        Value::String(s) => serde_json::from_str(s).unwrap_or_else(|_| v.clone()),
        other => other.clone(),
    }
}

/// `JDTUtils.resolveCompilationUnit(uri)` for the `params` (a `CodeActionParams`):
/// the unit's AST and the selection offsets.
pub struct Selection {
    pub ast: Arc<Ast>,
    pub start: usize,
    pub end: usize,
    pub uri: String,
}

impl Selection {
    pub fn context(&self) -> Context {
        Context::new(self.ast.clone(), self.start, self.end.saturating_sub(self.start))
    }
}

async fn selection(env: &Env<'_>, params: &Value) -> Result<Selection, String> {
    let uri = params["textDocument"]["uri"].as_str().unwrap_or("").to_owned();
    let ast = match Url::parse(&uri) {
        Ok(url) if uri.ends_with(".java") => crate::semantic_ast::fetch(env.dispatcher, &url).await.ok(),
        _ => None,
    };
    let Some(ast) = ast else { return Err(uri) };
    let doc = Doc16::new(ast.text());
    let range = &params["range"];
    let offset = |p: &Value| doc.to_offset(p["line"].as_i64().unwrap_or(0) as u32, p["character"].as_i64().unwrap_or(0) as u32).max(0) as usize;
    let (start, end) = (offset(&range["start"]), offset(&range["end"]));
    Ok(Selection { ast, start, end, uri })
}

/// The selected node of `getSelectedXDeclaration`: the covered node, else the covering one.
pub fn selected_node<'a>(ctx: &'a Context) -> Option<Node<'a>> {
    ctx.covered_node().or_else(|| ctx.covering_node())
}

// ─── java/getMoveDestinations ───────────────────────────────────────────────

pub async fn get_move_destinations(env: &Env<'_>, params: Value) -> Option<Value> {
    let kind = params["moveKind"].as_str().filter(|k| !k.trim().is_empty())?;
    if kind.eq_ignore_ascii_case("moveResource") {
        let uris: Vec<String> = params["sourceUris"].as_array().map(|a| a.iter().filter_map(|u| u.as_str().map(str::to_owned)).collect()).unwrap_or_default();
        Some(package_destinations(env, &uris))
    } else if kind.eq_ignore_ascii_case("moveInstanceMethod") {
        Some(instance_method_destinations(env, &params["params"]).await)
    } else {
        None
    }
}

/// `Util.isValidFolderNameForPackage` for the Java identifiers of a package.
fn is_valid_package_segment(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_alphabetic() || c == '_' || c == '$') && chars.all(|c| c.is_alphanumeric() || c == '_' || c == '$')
}

fn package_nodes(ws: &Workspace, project: &crate::project::Project, selected: &[PathBuf], out: &mut Vec<Value>) {
    fn visit(project: &crate::project::Project, root: &Path, dir: &Path, package: &str, selected: &[PathBuf], out: &mut Vec<Value>) {
        let default = package.is_empty();
        out.push(json!({
            "displayName": if default { DEFAULT_PACKAGE_DISPLAYNAME } else { package },
            "uri": crate::project::resource_uri(dir),
            "path": project.full_path(dir),
            "project": project.name,
            "isDefaultPackage": default,
            "isParentOfSelectedFile": selected.iter().any(|s| s == dir),
        }));
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        let mut folders: Vec<(String, PathBuf)> = entries
            .filter_map(Result::ok)
            .filter(|e| e.path().is_dir())
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
            .filter(|(name, path)| is_valid_package_segment(name) && !project.is_filtered(path))
            .collect();
        folders.sort();
        for (name, path) in folders {
            let child = if default { name } else { format!("{package}.{name}") };
            visit(project, root, &path, &child, selected, out);
        }
    }
    let _ = ws;
    for folder in &project.source_folders {
        if folder.path.is_dir() {
            visit(project, &folder.path, &folder.path, "", selected, out);
        }
    }
}

/// `getPackageDestinations(documentUris)`.
pub fn package_destinations(env: &Env<'_>, uris: &[String]) -> Value {
    let ws = env.dispatcher.workspace.read().unwrap_or_else(|e| e.into_inner()).clone();
    let mut projects: Vec<String> = Vec::new();
    let mut selected: Vec<PathBuf> = Vec::new();
    for uri in uris {
        let Some(path) = Url::parse(uri).ok().and_then(|u| crate::project::uri_to_path(&u)) else { continue };
        let Some(project) = ws.project_for_path(&path) else { continue };
        if !path.extension().is_some_and(|e| e == "java") || project.source_folder_for(&path).is_none() {
            continue;
        }
        if let Some(parent) = path.parent() {
            selected.push(parent.to_path_buf());
        }
        if !projects.contains(&project.name) {
            projects.push(project.name.clone());
        }
    }
    let roots = env.dispatcher.workspace.read().map(|w| w.roots.clone()).unwrap_or_default();
    for root in &roots {
        for project in ws.visible_projects_under(root) {
            if project.is_java() && !projects.contains(&project.name) {
                projects.push(project.name.clone());
            }
        }
        for project in ws.projects.iter().filter(|p| p.kind == ProjectKind::Invisible && p.is_java() && p.root == *root) {
            if !projects.contains(&project.name) {
                projects.push(project.name.clone());
            }
        }
    }
    let mut nodes = Vec::new();
    for name in &projects {
        if let Some(project) = ws.project(name) {
            package_nodes(&ws, project, &selected, &mut nodes);
        }
    }
    json!({ "destinations": nodes })
}

/// `getInstanceMethodDestinations(params)`.
async fn instance_method_destinations(env: &Env<'_>, params: &Value) -> Value {
    let sel = match selection(env, params).await {
        Ok(s) => s,
        Err(uri) => return json!({ "errorMessage": format!("Cannot find the compilation unit associated with {uri}") }),
    };
    match super::move_instance::possible_targets(env, &sel) {
        Ok(targets) => json!({ "destinations": targets }),
        Err(message) => json!({ "errorMessage": message }),
    }
}

// ─── java/move ──────────────────────────────────────────────────────────────

pub async fn move_(env: &Env<'_>, params: Value) -> Option<Value> {
    if params.is_null() {
        return Some(json!({ "errorMessage": "moveParams should not be empty." }));
    }
    let kind = params["moveKind"].as_str().unwrap_or("");
    let update_references = params["updateReferences"].as_bool().unwrap_or(false);
    let destination = &params["destination"];
    let result = if kind.eq_ignore_ascii_case("moveResource") {
        let target = match destination {
            Value::String(s) => Some(s.clone()),
            other => model(other)["uri"].as_str().map(str::to_owned),
        };
        let Some(target) = target else {
            return Some(json!({ "errorMessage": format!("Invalid destination object: {}", destination_text(destination)) }));
        };
        let sources: Vec<String> = params["sourceUris"].as_array().map(|a| a.iter().filter_map(|u| u.as_str().map(str::to_owned)).collect()).unwrap_or_default();
        move_cus(env, &sources, &target, update_references).await
    } else if kind.eq_ignore_ascii_case("moveInstanceMethod") {
        let binding = model(destination);
        if destination.is_null() || binding["bindingKey"].is_null() && binding["name"].is_null() {
            return Some(json!({ "errorMessage": format!("Invalid destination object: {}", destination_text(destination)) }));
        }
        move_instance_method(env, &params["params"], &binding).await
    } else if kind.eq_ignore_ascii_case("moveStaticMember") {
        let type_name = match resolve_target_type_name(destination) {
            Ok(n) => n,
            Err(m) => return Some(json!({ "errorMessage": m })),
        };
        move_static_member(env, &params["params"], Some(&type_name)).await
    } else if kind.eq_ignore_ascii_case("moveTypeToNewFile") {
        move_type_to_new_file(env, &params["params"]).await
    } else if kind.eq_ignore_ascii_case("moveTypeToClass") {
        let type_name = match resolve_target_type_name(destination) {
            Ok(n) => n,
            Err(m) => return Some(json!({ "errorMessage": m })),
        };
        move_type_to_class(env, &params["params"], &type_name).await
    } else {
        Err("Unsupported move operation.".to_owned())
    };
    if let Ok(moved) = &result {
        if moved.status.has_error() && crate::features::preferences::extended_capability("moveRefactoringConfirmationSupport") {
            if let Some(answer) = confirmation(env, kind, &params, &moved.status).await {
                return Some(answer);
            }
        }
    }
    Some(refactor_edit(result))
}

/// The confirmation part of `createMoveEdit(moveKind, description, change, status, token, inputs)`.
async fn confirmation(env: &Env<'_>, kind: &str, params: &Value, status: &super::Status) -> Option<Value> {
    async fn source(env: &Env<'_>, uri: &Value) -> Value {
        let Some(url) = uri.as_str().and_then(|u| Url::parse(u).ok()) else { return Value::Null };
        crate::semantic_ast::fetch(env.dispatcher, &url).await.map_or(Value::Null, |ast| json!(ast.text()))
    }
    let (operation, description) = match kind.to_ascii_lowercase().as_str() {
        "moveresource" => ("moveResource", "move the files"),
        "moveinstancemethod" => ("moveInstanceMethod", "move instance method"),
        "movestaticmember" => ("moveStaticMember", "move static member"),
        "movetypetoclass" => ("moveTypeToClass", "move static member"),
        _ => ("moveTypeToNewFile", "move type to new file"),
    };
    let mut inputs = Vec::new();
    if operation == "moveResource" {
        inputs.extend([params["sourceUris"].clone(), params["destination"].clone(), params["updateReferences"].clone()]);
        for uri in params["sourceUris"].as_array().into_iter().flatten() {
            inputs.push(source(env, uri).await);
        }
    } else {
        let context = &params["params"];
        inputs.extend([context["textDocument"].clone(), context["range"].clone()]);
        if operation != "moveTypeToNewFile" {
            inputs.push(params["destination"].clone());
        }
        inputs.push(source(env, &context["textDocument"]["uri"]).await);
    }
    let messages = super::confirmation::messages(status, true);
    super::confirmation::check(operation, description, status, messages, &inputs, params["confirmationToken"].as_str())
}

fn destination_text(destination: &Value) -> String {
    match destination {
        Value::Null => "null".to_owned(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// `resolveTargetTypeName(destinationObj)`.
fn resolve_target_type_name(destination: &Value) -> Result<String, String> {
    if let Value::String(s) = destination {
        return Ok(s.clone());
    }
    let symbol = model(destination);
    let Some(name) = symbol["name"].as_str().filter(|_| !destination.is_null()) else {
        return Err(format!("Invalid destination object: {}", destination_text(destination)));
    };
    Ok(match symbol["containerName"].as_str().filter(|c| !c.trim().is_empty()) {
        Some(container) => format!("{container}.{name}"),
        None => name.to_owned(),
    })
}

/// `moveCU(sourceUris, targetUri, updateReferences, monitor)`.
async fn move_cus(env: &Env<'_>, sources: &[String], target_uri: &str, _update_references: bool) -> MoveResult {
    let ws = env.dispatcher.workspace.read().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(target) = Url::parse(target_uri).ok().and_then(|u| crate::project::uri_to_path(&u)) else {
        return Err(format!("Failed to move the files because of illegal uri '{target_uri}'."));
    };
    let mut moves: Vec<(PathBuf, PathBuf)> = Vec::new();
    for uri in sources {
        let Some(path) = Url::parse(uri).ok().and_then(|u| crate::project::uri_to_path(&u)) else { continue };
        if !path.extension().is_some_and(|e| e == "java") || ws.project_for_path(&path).and_then(|p| p.source_folder_for(&path)).is_none() {
            continue;
        }
        let Some(name) = path.file_name() else { continue };
        moves.push((path.clone(), target.join(name)));
    }
    if ws.project_for_path(&target).is_none() || !target.is_dir() {
        return Err(format!("Failed to move the files because cannot find the target folder '{target_uri}' in the workspace."));
    }
    if moves.is_empty() {
        return Err("Failed to move the files because cannot find any resources or Java elements associated with the files.".to_owned());
    }
    let Some(values) = crate::features::file_events::move_resource_edits(&env.dispatcher.store, &ws, &moves) else {
        return Err("Cannot enable move operation.".to_owned());
    };
    let moved_uris: Vec<String> = moves.iter().map(|(old, _)| crate::project::resource_uri(old)).collect();
    let mut ops = Vec::new();
    // `MoveCuUpdateCreator`: the import and reference updates (also in the moved units).
    let destination_package = ws
        .project_for_path(&target)
        .and_then(|p| p.source_folder_for(&target))
        .and_then(|sf| target.strip_prefix(&sf.path).ok().map(|rel| rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join(".")))
        .unwrap_or_default();
    let mut moved_asts = Vec::new();
    for (old, _) in &moves {
        if let Ok(url) = Url::from_file_path(old) {
            if let Ok(ast) = crate::semantic_ast::fetch(env.dispatcher, &url).await {
                moved_asts.push(ast);
            }
        }
    }
    let (changes, binary) = super::move_cu::reference_updates(env, &moved_asts, &destination_package, &target).await;
    let mut status = super::Status::ok();
    if binary {
        status.add_error(super::msg("ReferencesInBinaryContext_binaryRefsNotUpdated"));
    }
    ops.extend(cu_ops(env, changes).await?);
    // The package declarations of the moved units.
    let mut declarations: Vec<Value> = Vec::new();
    for value in values {
        let uri = value["textDocument"]["uri"].as_str().unwrap_or("").to_owned();
        if moved_uris.contains(&uri) {
            declarations.push(value);
        }
    }
    // `MoveCompilationUnitChange` per moved unit: the package declaration edit, then the rename.
    if crate::features::client_caps::resource_operations() {
        for (old, new) in &moves {
            let old_uri = crate::project::resource_uri(old);
            if let Some(value) = declarations.iter().find(|v| v["textDocument"]["uri"].as_str() == Some(old_uri.as_str())) {
                ops.push(Op::Edits { uri: old_uri.clone(), edits: value["edits"].as_array().cloned().unwrap_or_default() });
            }
            ops.push(Op::Rename { old_uri, new_uri: crate::project::resource_uri(new) });
        }
    }
    Ok(Moved { ops, status })
}

async fn move_instance_method(env: &Env<'_>, params: &Value, destination: &Value) -> MoveResult {
    let sel = match selection(env, params).await {
        Ok(s) => s,
        Err(uri) => return Err(format!("Failed to move instance method because cannot find the compilation unit associated with {uri}")),
    };
    super::move_instance::move_instance_method(env, &sel, destination).await
}

async fn move_static_member(env: &Env<'_>, params: &Value, destination: Option<&str>) -> MoveResult {
    let sel = match selection(env, params).await {
        Ok(s) => s,
        Err(uri) => return Err(format!("Failed to move static member because cannot find the compilation unit associated with {uri}")),
    };
    super::move_static::move_static_member(env, &sel, destination).await
}

async fn move_type_to_new_file(env: &Env<'_>, params: &Value) -> MoveResult {
    let sel = match selection(env, params).await {
        Ok(s) => s,
        Err(uri) => return Err(format!("Failed to move type to new file because cannot find the compilation unit associated with {uri}")),
    };
    super::move_inner::move_type_to_new_file(env, &sel).await
}

async fn move_type_to_class(env: &Env<'_>, params: &Value, destination: &str) -> MoveResult {
    let sel = match selection(env, params).await {
        Ok(s) => s,
        Err(uri) => return Err(format!("Failed to move type to another class because cannot find the compilation unit associated with {uri}")),
    };
    super::move_static::move_type_to_class(env, &sel, destination).await
}

/// Options of a unit, shared by the move implementations.
pub async fn unit_options(env: &Env<'_>, uri: &str) -> BTreeMap<String, String> {
    env.options(uri).await
}

/// The separator of a message and its `RefactoringStatusContext` text in a [`super::Status`]
/// entry built by the move refactorings.
pub const CONTEXT_SEPARATOR: char = '\u{0}';

/// A status message with the text of its `JavaStatusContext`.
pub fn with_context(message: &str, context: &str) -> String {
    format!("{message}{CONTEXT_SEPARATOR}{context}")
}

/// The message of an entry without its context text.
pub fn message_of(entry: &str) -> &str {
    entry.split(CONTEXT_SEPARATOR).next().unwrap_or(entry)
}
