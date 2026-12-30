//! Port of `org.eclipse.jdt.ls.core.internal.jsh.JshGuardrailsTest`.

mod common;

use common::jdtls::*;
use common::jsh::*;
use serde_json::json;

#[test]
fn test_did_save_does_not_corrupt_the_working_copy() {
    let (mut ws, uri) = salut("Save.jsh", "int x = 1;");
    ws.client().notify("textDocument/didSave", json!({ "textDocument": { "uri": uri } }));
    let hover = ws.request("textDocument/hover", at(&uri, 0, 4));
    assert!(hover.to_string().contains("int x"), "{hover}");
}

#[test]
fn test_will_save_wait_until_returns_no_edits_for_jsh_files() {
    let (mut ws, uri) = salut("WillSave.jsh", "int x = 1;");
    let edits = ws.request("textDocument/willSaveWaitUntil", json!({ "textDocument": { "uri": uri }, "reason": 1 }));
    assert_eq!(json!([]), edits);
}

#[test]
fn test_organize_imports_returns_null_for_jsh_files() {
    let (mut ws, uri) = salut("OrganizeImports.jsh", "int x = 1;");
    let edit = ws.request("java/organizeImports", json!({ "textDocument": { "uri": uri }, "range": range(0, 0, 0, 0), "context": { "diagnostics": [] } }));
    assert!(edit.is_null(), "{edit}");
}
