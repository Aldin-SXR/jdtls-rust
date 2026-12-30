//! Helpers of the ports of `org.eclipse.jdt.ls.core.internal.jsh`.

use super::jdtls::*;
use serde_json::{json, Value};

pub fn script_uri(ws: &Workspace, project: &str, script: &str) -> String {
    super::projects::file_uri(&ws.project_root(&format!("foo.bar-{project}")).join(script))
}

/// A server with one Maven project, and the URI of a script in it.
pub fn jsh_workspace(project: &str, script: &str) -> (Workspace, String) {
    let mut ws = Workspace::new();
    ws.import_projects(&[&format!("maven/{project}")]);
    let uri = script_uri(&ws, project, script);
    (ws, uri)
}

pub fn salut(script: &str, text: &str) -> (Workspace, String) {
    let (mut ws, uri) = jsh_workspace("salut", script);
    open(&mut ws, &uri, text);
    (ws, uri)
}

pub fn open(ws: &mut Workspace, uri: &str, text: &str) {
    ws.client().notify("textDocument/didOpen", json!({ "textDocument": { "uri": uri, "languageId": "jshell", "version": 1, "text": text } }));
}

/// `params` for a request at a position of the script.
pub fn at(uri: &str, line: u32, character: usize) -> Value {
    json!({ "textDocument": { "uri": uri }, "position": pos(line, character as u32) })
}

/// What was last published for the script. `java.project.refreshDiagnostics` is for Java files only.
pub fn published(ws: &mut Workspace, uri: &str) -> Vec<Value> {
    let is_report = |m: &Value| m["method"] == "textDocument/publishDiagnostics" && m["params"]["uri"] == uri;
    let client = ws.client();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !client.notifications.iter().any(is_report) && std::time::Instant::now() < deadline {
        client.settle(std::time::Duration::from_millis(200), std::time::Duration::from_millis(200));
    }
    client.settle(std::time::Duration::from_millis(3000), std::time::Duration::from_secs(60));
    let report = client.notifications.iter().rfind(|m| is_report(m)).unwrap_or_else(|| panic!("nothing published for {uri}"));
    let diagnostics = report["params"]["diagnostics"].as_array().unwrap().clone();
    client.notifications.retain(|m| !is_report(m));
    diagnostics
}
