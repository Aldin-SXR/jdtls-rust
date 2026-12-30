//! JShell scripts (`org.eclipse.jdt.ls.core.internal.jsh`).
//!
//! An open `.jsh` file is backed by a hidden Java document in the enclosing
//! project (see [`documents`]). [`JshellService`] sends the requests on the
//! script to that document and translates positions in both directions, so the
//! request handlers only ever see Java.

mod documents;
mod snippets;
#[cfg(test)]
mod tests;

use documents::{Document, Manager};
use futures::future::BoxFuture;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::task::{Context, Poll};
use tower_lsp::jsonrpc::{Id, Request, Response};
use tower_lsp::lsp_types::{Diagnostic, Position, Url};
use tower_service::Service;

static MANAGER: LazyLock<Mutex<Manager>> = LazyLock::new(Mutex::default);

/// Language of the hidden documents in the document store: not `java`, so that
/// they are only visible to requests about themselves.
pub const LANGUAGE_ID: &str = "jsh-synthetic";

fn manager() -> MutexGuard<'static, Manager> {
    MANAGER.lock().unwrap_or_else(|e| e.into_inner())
}

/// `JDTUtils.isJshFile`.
pub fn is_jsh_file(uri_or_file_name: &str) -> bool {
    uri_or_file_name.ends_with(".jsh")
}

/// `Preferences.isJshellEnabled` (default `true`).
fn is_enabled() -> bool {
    crate::features::preferences::get_bool("java.jshell.enabled").unwrap_or(true)
}

/// `JDTUtils.useJshHandling`: whether a script that is being opened gets JShell support.
fn use_jsh_handling(uri: &str, enabled: bool) -> bool {
    is_jsh_file(uri) && enabled
}

/// Whether `uri` is the hidden document of a script.
pub fn is_synthetic(uri: &Url) -> bool {
    uri.path().rsplit('/').next().is_some_and(|name| name.starts_with(snippets::SCRATCHPAD_CLASS_NAME))
}

/// The diagnostics of a hidden document as those of its script; `None` once it is closed.
/// Problems in generated text are dropped.
pub fn original_diagnostics(uri: &Url, diagnostics: Vec<Diagnostic>) -> Option<(Url, Vec<Diagnostic>)> {
    let manager = manager();
    let (script, document) = manager.find_uri(uri)?;
    let diagnostics = diagnostics
        .into_iter()
        .filter_map(|mut diagnostic| {
            diagnostic.range = document.to_original_range(diagnostic.range)?;
            Some(diagnostic)
        })
        .collect();
    Some((Url::parse(script).ok()?, diagnostics))
}

/// `resolveProject` and `findScratchpadPackage`: the first source folder of the
/// innermost project around the script, else that of the default project.
fn source_folder(uri: &str) -> Option<PathBuf> {
    let env = crate::features::completion::env()?;
    let workspace = env.dispatcher.workspace.read().unwrap_or_else(|e| e.into_inner());
    match Url::parse(uri).ok().and_then(|uri| workspace.project_for_uri(&uri).map(|p| p.source_folders.first().map(|f| f.path.clone()))) {
        Some(folder) => folder,
        None => {
            let default = workspace.default_project.clone();
            Some(default.unwrap_or_else(|| crate::server::data_dir().join(crate::project::DEFAULT_PROJECT_NAME)).join("src"))
        }
    }
}

pub struct JshellService<S> {
    inner: Arc<Mutex<S>>,
    /// Script of the completion responses that are still resolvable, by request id.
    completions: Arc<Mutex<HashMap<String, String>>>,
}

impl<S> JshellService<S> {
    pub fn new(inner: S) -> Self {
        Self { inner: Arc::new(Mutex::new(inner)), completions: Arc::default() }
    }
}

impl<S> Clone for JshellService<S> {
    fn clone(&self) -> Self {
        Self { inner: Arc::clone(&self.inner), completions: Arc::clone(&self.completions) }
    }
}

fn document_uri(params: &Value) -> Option<&str> {
    params.pointer("/textDocument/uri").and_then(Value::as_str)
}

impl<S> Service<Request> for JshellService<S>
where
    S: Service<Request, Response = Option<Response>> + Send + 'static,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
{
    type Response = Option<Response>;
    type Error = S::Error;
    type Future = BoxFuture<'static, Result<Self::Response, Self::Error>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).poll_ready(cx)
    }

    fn call(&mut self, req: Request) -> Self::Future {
        let params = req.params().unwrap_or(&Value::Null);
        if document_uri(params).is_some_and(is_jsh_file) {
            // Earlier notifications may not have been handled yet: look at the
            // state of the script when the future runs.
            let service = self.clone();
            return Box::pin(async move { service.handle(req).await });
        }
        if req.method() == "completionItem/resolve" {
            let script = params.pointer("/data/rid").and_then(Value::as_str).and_then(|rid| {
                self.completions.lock().unwrap_or_else(|e| e.into_inner()).get(rid).cloned()
            });
            if let Some(script) = script {
                let service = self.clone();
                return Box::pin(async move { service.resolve(req, &script).await });
            }
        }
        Box::pin(self.forward(req))
    }
}

impl<S> JshellService<S>
where
    S: Service<Request, Response = Option<Response>> + Send + 'static,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
{
    fn forward(&self, req: Request) -> S::Future {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).call(req)
    }

    async fn notify(&self, method: &'static str, params: Value) -> Result<(), S::Error> {
        self.forward(Request::build(method).params(params).finish()).await.map(drop)
    }

    async fn open_synthetic(&self, uri: &str) -> Result<(), S::Error> {
        let Some((synthetic, text)) = manager().get(uri).map(|d| (d.synthetic.clone(), d.wrapped.source.clone())) else { return Ok(()) };
        self.notify("textDocument/didOpen", json!({ "textDocument": { "uri": synthetic, "languageId": LANGUAGE_ID, "version": 1, "text": text } })).await
    }

    async fn close_synthetic(&self, document: Option<Document>) -> Result<(), S::Error> {
        let Some(document) = document else { return Ok(()) };
        self.notify("textDocument/didClose", json!({ "textDocument": { "uri": document.synthetic } })).await
    }

    /// A message about a `.jsh` file.
    async fn handle(&self, req: Request) -> Result<Option<Response>, S::Error> {
        let (method, id, params) = req.clone().into_parts();
        let mut params = params.unwrap_or(Value::Null);
        let uri = document_uri(&params).unwrap_or_default().to_owned();
        if method == "textDocument/didOpen" {
            if !use_jsh_handling(&uri, is_enabled()) {
                return self.forward(req).await;
            }
            let text = params.pointer("/textDocument/text").and_then(Value::as_str).unwrap_or_default().to_owned();
            let replaced = manager().did_open(&uri, text, source_folder(&uri).as_deref());
            self.close_synthetic(replaced).await?;
            self.open_synthetic(&uri).await?;
            return Ok(None);
        }
        // Not `is_enabled`: a script keeps its support until it is closed.
        if !manager().is_known(&uri) {
            return self.forward(req).await;
        }
        match method.as_ref() {
            "textDocument/didChange" => {
                let changes = params.get("contentChanges").cloned().and_then(|c| serde_json::from_value(c).ok()).unwrap_or_default();
                let changes: Vec<tower_lsp::lsp_types::TextDocumentContentChangeEvent> = changes;
                let version = params.pointer("/textDocument/version").cloned().unwrap_or(json!(0));
                let opened = self.rehost(&uri).await?;
                let (was_open, change) = {
                    let mut manager = manager();
                    let was_open = manager.get(&uri).is_some();
                    manager.did_change(&uri, &changes, source_folder(&uri).as_deref());
                    let change = manager.get(&uri).map(|d| {
                        json!({ "textDocument": { "uri": d.synthetic, "version": version }, "contentChanges": [{ "text": d.wrapped.source }] })
                    });
                    (was_open, change)
                };
                if !was_open && !opened {
                    self.open_synthetic(&uri).await?;
                } else if let Some(change) = change {
                    self.notify("textDocument/didChange", change).await?;
                }
                return Ok(None);
            }
            "textDocument/didClose" => {
                // The hidden document is closed first: its diagnostics are cleared through the script.
                let synthetic = manager().get(&uri).map(|d| d.synthetic.clone());
                if let Some(synthetic) = synthetic {
                    self.notify("textDocument/didClose", json!({ "textDocument": { "uri": synthetic } })).await?;
                }
                manager().did_close(&uri);
                self.completions.lock().unwrap_or_else(|e| e.into_inner()).retain(|_, script| *script != uri);
                return Ok(None);
            }
            _ => {}
        }
        // `didSave`, `willSave`: the hidden document is already up to date.
        let Some(id) = id else { return Ok(None) };
        let answer = |result: Value| Ok(Some(Response::from_ok(id.clone(), result)));
        let empty = match method.as_ref() {
            "textDocument/hover" => json!({ "contents": "" }),
            "textDocument/completion" => json!({ "isIncomplete": false, "items": [] }),
            "textDocument/semanticTokens/full" => json!({ "data": [] }),
            "textDocument/definition"
            | "textDocument/declaration"
            | "textDocument/typeDefinition"
            | "textDocument/implementation"
            | "textDocument/documentHighlight" => json!([]),
            "textDocument/signatureHelp" => Value::Null,
            // Edits of the wrapped source must not reach the script.
            "textDocument/formatting" | "textDocument/rangeFormatting" | "textDocument/onTypeFormatting" | "textDocument/willSaveWaitUntil" => return answer(json!([])),
            _ => return answer(Value::Null),
        };
        if method == "textDocument/completion" && params.pointer("/context/triggerCharacter").and_then(Value::as_str) == Some(" ") {
            return answer(empty);
        }
        self.rehost(&uri).await?;
        {
            let manager = manager();
            let Some(document) = manager.get(&uri) else { return answer(empty) };
            params["textDocument"]["uri"] = json!(document.synthetic);
            if let Some(position) = params.get("position").cloned() {
                let position = serde_json::from_value::<Position>(position).ok().and_then(|p| document.to_synthetic(p));
                let Some(position) = position else { return answer(empty) };
                params["position"] = json!(position);
            }
        }
        let response = self.forward(Request::build(method.clone()).id(id.clone()).params(params).finish()).await?;
        let Some(response) = response else { return Ok(None) };
        let (response_id, result) = response.into_parts();
        let mut result = match result {
            Ok(result) => result,
            Err(error) => return Ok(Some(Response::from_error(response_id, error))),
        };
        {
            let manager = manager();
            let Some(document) = manager.get(&uri) else { return answer(empty) };
            match method.as_ref() {
                "textDocument/hover" => translate_hover(&mut result, &uri, document),
                "textDocument/completion" => translate_completion(&mut result, document),
                "textDocument/semanticTokens/full" => translate_tokens(&mut result, document),
                "textDocument/signatureHelp" => {}
                _ => translate_locations(&mut result, &uri, document),
            }
        }
        if method == "textDocument/completion" {
            let mut completions = self.completions.lock().unwrap_or_else(|e| e.into_inner());
            completions.clear();
            for rid in completion_items(&mut result).filter_map(|i| i.pointer("/data/rid").and_then(Value::as_str)) {
                if !completions.contains_key(rid) {
                    completions.insert(rid.to_owned(), uri.clone());
                }
            }
        }
        Ok(Some(Response::from_ok(response_id, result)))
    }

    /// Moves the script when its project is known now; whether it was moved.
    async fn rehost(&self, uri: &str) -> Result<bool, S::Error> {
        let Some(folder) = source_folder(uri) else { return Ok(false) };
        let replaced = manager().rehost(uri, &folder);
        let moved = replaced.is_some();
        if moved {
            self.close_synthetic(replaced).await?;
            self.open_synthetic(uri).await?;
        }
        Ok(moved)
    }

    /// `CompletionResolveHandler.resolve`: only edits that resolving computed anew
    /// are in the coordinates of the wrapped source.
    async fn resolve(&self, req: Request, script: &str) -> Result<Option<Response>, S::Error> {
        let item = req.params().cloned().unwrap_or(Value::Null);
        let Some(response) = self.forward(req).await? else { return Ok(None) };
        let (id, result): (Id, _) = response.into_parts();
        Ok(Some(match result {
            Ok(mut resolved) => {
                if let Some(document) = manager().get(script) {
                    translate_item(&mut resolved, document, Some(&item));
                }
                Response::from_ok(id, resolved)
            }
            Err(error) => Response::from_error(id, error),
        }))
    }
}

/// `stripScratchpadClassQualifier`: the signature does not show the generated class, and a link
/// to the declaration leads to the script.
fn translate_hover(hover: &mut Value, script: &str, document: &Document) {
    let qualifier = format!("{}.", document.class_name);
    let target = format!("{}#", document.synthetic);
    let translate = |content: &mut Value| {
        let signature = content.get("language").is_some();
        let text = if content.is_string() { Some(content) } else { content.get_mut("value") };
        let Some(Value::String(text)) = text else { return };
        if signature {
            *text = text.replace(&qualifier, "");
        }
        while let Some(start) = text.find(&target) {
            let digits = start + target.len();
            let end = text[digits..].find(|c: char| !c.is_ascii_digit()).map_or(text.len(), |n| digits + n);
            let line = text[digits..end].parse::<u32>().unwrap_or(1).saturating_sub(1);
            let line = document.to_original(Position::new(line, 0)).map_or(0, |p| p.line);
            text.replace_range(start..end, &format!("{script}#{}", line + 1));
        }
    };
    match hover.get_mut("contents") {
        Some(Value::Array(contents)) => contents.iter_mut().for_each(translate),
        Some(content) => translate(content),
        None => {}
    }
}

fn completion_items(result: &mut Value) -> impl Iterator<Item = &mut Value> {
    let items = if result.is_array() { Some(result) } else { result.get_mut("items") };
    items.and_then(Value::as_array_mut).into_iter().flatten()
}

fn translate_completion(result: &mut Value, document: &Document) {
    // `computeJshContentAssist` has no snippet proposals.
    const SNIPPET: i64 = 15;
    let items = if result.is_array() { Some(&mut *result) } else { result.get_mut("items") };
    if let Some(items) = items.and_then(Value::as_array_mut) {
        items.retain(|item| item.get("kind").and_then(Value::as_i64) != Some(SNIPPET));
    }
    completion_items(result).for_each(|item| translate_item(item, document, None));
    if let Some(defaults) = result.get_mut("itemDefaults").and_then(Value::as_object_mut) {
        if let Some(range) = defaults.remove("editRange") {
            if let Some(range) = translate_edit_range(&range, document) {
                defaults.insert("editRange".into(), range);
            }
        }
    }
}

/// A `Range`, or an object with the ranges `insert` and `replace`.
fn translate_edit_range(range: &Value, document: &Document) -> Option<Value> {
    if range.get("insert").is_none() {
        return document.json_range(range);
    }
    let mut range = range.clone();
    for key in ["insert", "replace"] {
        range[key] = document.json_range(&range[key])?;
    }
    Some(range)
}

/// `translateJshRanges`: edits outside the script are dropped, and those `sent` already has are kept.
fn translate_item(item: &mut Value, document: &Document, sent: Option<&Value>) {
    let Some(item) = item.as_object_mut() else { return };
    let unchanged = |key: &str, value: &Value| sent.and_then(|s| s.get(key)) == Some(value);
    if let Some(mut edit) = item.remove("textEdit") {
        let translated = if unchanged("textEdit", &edit) {
            true
        } else if edit.get("range").is_some() {
            document.json_range(&edit["range"]).map(|range| edit["range"] = range).is_some()
        } else {
            translate_edit_range(&edit, document).map(|range| edit = range).is_some()
        };
        if translated {
            item.insert("textEdit".into(), edit);
        }
    }
    if let Some(mut edits) = item.remove("additionalTextEdits") {
        if !unchanged("additionalTextEdits", &edits) {
            if let Some(edits) = edits.as_array_mut() {
                edits.retain_mut(|edit| document.json_range(&edit["range"]).map(|range| edit["range"] = range).is_some());
            }
        }
        item.insert("additionalTextEdits".into(), edits);
    }
}

/// Locations, location links or highlights; those in generated text are dropped.
fn translate_locations(result: &mut Value, script: &str, document: &Document) {
    // `ResourceUtils.toClientUri`.
    let script = Url::parse(script).map_or_else(|_| script.to_owned(), String::from);
    let translate = |location: &mut Value| -> bool {
        let synthetic = document.synthetic.as_str();
        let in_script = |uri: &Value| uri.as_str() == Some(synthetic);
        let ranges: &[&str] = if location.get("uri").is_some_and(in_script) {
            location["uri"] = json!(script);
            &["range"]
        } else if location.get("targetUri").is_some_and(in_script) {
            location["targetUri"] = json!(script);
            &["targetRange", "targetSelectionRange", "originSelectionRange"]
        } else if location.get("targetUri").is_some() {
            &["originSelectionRange"]
        } else if location.get("uri").is_none() {
            &["range"]
        } else {
            &[]
        };
        ranges.iter().all(|key| match location.get(*key) {
            Some(range) if !range.is_null() => document.json_range(range).map(|range| location[*key] = range).is_some(),
            _ => true,
        })
    };
    match result {
        Value::Array(locations) => locations.retain_mut(translate),
        Value::Object(_) => {
            if !translate(result) {
                *result = json!([]);
            }
        }
        _ => {}
    }
}

/// `translateJshTokens`.
fn translate_tokens(result: &mut Value, document: &Document) {
    let Some(data) = result.get("data").and_then(Value::as_array) else { return };
    let data: Vec<u32> = data.iter().map(|n| n.as_u64().unwrap_or(0) as u32).collect();
    let (mut line, mut character) = (0, 0);
    let mut tokens = Vec::new();
    for token in data.chunks_exact(5) {
        character = if token[0] == 0 { character + token[1] } else { token[1] };
        line += token[0];
        // The whole token must be in the script: generated text may start where the script ends.
        let start = document.to_original(Position::new(line, character));
        let end = document.to_original(Position::new(line, character + token[2]));
        if let (Some(start), Some(end)) = (start, end) {
            if end.line == start.line && end.character == start.character + token[2] {
                tokens.push([start.line, start.character, token[2], token[3], token[4]]);
            }
        }
    }
    tokens.sort_by_key(|t| (t[0], t[1]));
    let (mut line, mut character) = (0, 0);
    let mut encoded = Vec::with_capacity(tokens.len() * 5);
    for token in tokens {
        let delta = token[0] - line;
        encoded.extend([delta, if delta == 0 { token[1] - character } else { token[1] }, token[2], token[3], token[4]]);
        (line, character) = (token[0], token[1]);
    }
    result["data"] = json!(encoded);
}
