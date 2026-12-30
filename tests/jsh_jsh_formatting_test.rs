//! Port of `org.eclipse.jdt.ls.core.internal.jsh.JshFormattingTest`.

mod common;

use common::jdtls::*;
use common::jsh::*;
use serde_json::{json, Value};

fn assert_no_edits(method: &str, script: &str, text: &str, extra: Value) {
    let (mut ws, uri) = salut(script, text);
    let mut params = json!({ "textDocument": { "uri": uri }, "options": { "tabSize": 4, "insertSpaces": true } });
    params.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    assert_eq!(json!([]), ws.request(method, params));
}

#[test]
fn test_on_type_formatting_no_ops_for_jsh_file() {
    let text = "void myMethod() {\n";
    assert_no_edits("textDocument/onTypeFormatting", "OnTypeFormatting.jsh", text, json!({ "position": pos(0, text.len() as u32), "ch": "\n" }));
}

#[test]
fn test_document_formatting_no_ops_for_jsh_file() {
    assert_no_edits("textDocument/formatting", "DocumentFormatting.jsh", "int   x=1;\n", json!({}));
}

#[test]
fn test_range_formatting_no_ops_for_jsh_file() {
    assert_no_edits("textDocument/rangeFormatting", "RangeFormatting.jsh", "int   x=1;\n", json!({ "range": range(0, 0, 0, 11) }));
}
