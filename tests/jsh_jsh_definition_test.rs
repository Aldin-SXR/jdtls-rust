//! Port of `org.eclipse.jdt.ls.core.internal.jsh.JshDefinitionTest`.

mod common;

use common::jdtls::*;
use common::jsh::*;
use serde_json::json;

#[test]
fn test_definition_on_imported_class_resolves_to_its_own_file() {
    let (mut ws, uri) = salut("Definition.jsh", "System.out.println(\"Hello\");\nnew org.sample.Bar();");
    let locations = ws.request("textDocument/definition", at(&uri, 1, "new org.sample.B".len()));
    assert_eq!(1, locations.as_array().unwrap().len(), "{locations}");
    assert!(locations[0]["uri"].as_str().unwrap().ends_with("Bar.java"));
}

#[test]
fn test_definition_within_same_script_translates_range() {
    let (mut ws, uri) = salut("DefinitionSelf.jsh", "int answer = 42;\nSystem.out.println(answer);");
    let locations = ws.request("textDocument/definition", at(&uri, 1, "System.out.println(a".len()));
    assert_eq!(json!([{ "uri": uri, "range": range(0, 4, 0, 10) }]), locations);
}

#[test]
fn test_definition_on_split_field_translates_range() {
    let (mut ws, uri) = salut("DefinitionSplitField.jsh", "var n = 2;\nint m = n;\nSystem.out.println(m);");
    let locations = ws.request("textDocument/definition", at(&uri, 2, "System.out.println(m".len()));
    assert_eq!(json!([{ "uri": uri, "range": range(1, 4, 1, 5) }]), locations);
}

#[test]
fn test_definition_outside_content_returns_empty() {
    let (mut ws, uri) = salut("DefinitionEmpty.jsh", "int x = 1;");
    assert_eq!(json!([]), ws.request("textDocument/definition", at(&uri, 0, "int x = 1;".len())));
}
