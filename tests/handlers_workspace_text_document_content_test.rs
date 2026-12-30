//! Port of `org.eclipse.jdt.ls.core.internal.handlers.WorkspaceTextDocumentContentTest`.

mod common;

use common::jdtls::*;
use serde_json::{json, Value};

fn workspace() -> Workspace {
    let mut ws = Workspace::new();
    ws.init_options = json!({ "extendedClientCapabilities": { "classFileContentsSupport": true } });
    ws.import_projects(&["maven/salut"]);
    ws
}

fn content(ws: &mut Workspace, uri: &str) -> Value {
    ws.request("workspace/textDocumentContent", json!({ "uri": uri }))["text"].clone()
}

#[test]
fn test_text_document_content() {
    let mut ws = workspace();
    let uri = ws.class_file_uri("foo.bar-salut", "org.apache.commons.lang3.text.WordUtils");
    let text = content(&mut ws, &uri);
    assert!(text.as_str().unwrap().contains("Operations on Strings that contain words."), "{text}");
}

#[test]
fn test_text_document_content_decompile() {
    let mut ws = workspace();
    // A JDK without its sources.
    if let Some(home) = std::env::var_os("JDK25_NOSRC") {
        ws.settings["java"]["configuration"] = json!({ "runtimes": [{ "name": "JavaSE-25", "path": home.to_string_lossy(), "default": true }] });
    } else {
        eprintln!("JDK25_NOSRC is not set: skipped");
        return;
    }
    let uri = ws.class_file_uri("foo.bar-salut", "java.math.BigDecimal");
    let text = content(&mut ws, &uri);
    let text = text.as_str().unwrap();
    assert!(text.starts_with("// Source code is decompiled from a .class file"), "{}", &text[..200.min(text.len())]);
    assert!(text.contains("class BigDecimal"));
}

#[test]
fn test_text_document_content_missing_file() {
    let mut ws = workspace();
    let uri = ws.class_file_uri("foo.bar-salut", "org.apache.commons.lang3.text.WordUtils").replace("WordUtils", "Missing");
    let text = content(&mut ws, &uri);
    assert!(text.is_null() || text == "", "{text}");
}
