//! Port of `org.eclipse.jdt.ls.core.internal.jsh.JshCompletionTest`, and of `JshSpikeTest`,
//! whose completion on a generated class in a real project is what every test here does.

mod common;

use common::jdtls::*;
use common::jsh::*;
use serde_json::{json, Value};

fn complete(ws: &mut Workspace, uri: &str, line: u32, character: usize) -> Vec<Value> {
    let list = ws.request("textDocument/completion", at(uri, line, character));
    list["items"].as_array().unwrap_or_else(|| panic!("{list}")).clone()
}

fn item(items: &[Value], prefix: &str) -> Value {
    let found = items.iter().find(|i| i["label"].as_str().unwrap().starts_with(prefix));
    found.unwrap_or_else(|| panic!("no {prefix} in {:?}", items.iter().map(|i| &i["label"]).collect::<Vec<_>>())).clone()
}

const IS_BLA: &str = "org.apache.commons.lang3.StringUtils.isBla";
const SECOND_LINE: &str = "int x = 1;\norg.apache.commons.lang3.StringUtils.isBla";

/// Edits are resolved lazily when the client supports it.
fn lazy_workspace(script: &str, text: &str) -> (Workspace, String) {
    let mut ws = Workspace::new();
    ws.init_options = json!({ "extendedClientCapabilities": { "resolveAdditionalTextEditsSupport": true } });
    ws.import_projects(&["maven/salut"]);
    let uri = script_uri(&ws, "salut", script);
    open(&mut ws, &uri, text);
    (ws, uri)
}

#[test]
fn test_completion_resolves_to_original_jsh_coordinates() {
    let (mut ws, uri) = lazy_workspace("Completion.jsh", IS_BLA);
    let items = complete(&mut ws, &uri, 0, IS_BLA.len());
    let item = ws.request("completionItem/resolve", item(&items, "isBlank"));
    assert_eq!(range(0, 37, 0, 42), item["textEdit"]["range"], "{item}");
}

#[test]
fn test_completion_on_synthetic_working_copy_uses_real_project_classpath() {
    let (mut ws, uri) = salut("Spike.jsh", IS_BLA);
    item(&complete(&mut ws, &uri, 0, IS_BLA.len()), "isBlank");
}

#[test]
fn test_space_triggered_completion_returns_no_proposals() {
    let text = "org.apache.commons.lang3.StringUtils.isBlank(\"x\"); ";
    let (mut ws, uri) = salut("SpaceTrigger.jsh", text);
    let mut params = at(&uri, 0, text.len());
    params["context"] = json!({ "triggerKind": 2, "triggerCharacter": " " });
    let list = ws.request("textDocument/completion", params);
    assert_eq!(json!([]), list["items"]);
    assert!(list["itemDefaults"].is_null());
}

#[test]
fn test_completion_on_second_line_resolves_to_original_line() {
    let (mut ws, uri) = lazy_workspace("CompletionSecondLine.jsh", SECOND_LINE);
    let items = complete(&mut ws, &uri, 1, IS_BLA.len());
    let item = ws.request("completionItem/resolve", item(&items, "isBlank"));
    assert_eq!(range(1, 37, 1, 42), item["textEdit"]["range"], "{item}");
}

/// A cancelled monitor has no counterpart in a request: resolving twice shows
/// the same, that an edit which already is in the script is left alone.
#[test]
fn test_resolve_with_cancelled_monitor_does_not_double_translate_an_already_correct_edit() {
    let (mut ws, uri) = lazy_workspace("CancelledResolve.jsh", SECOND_LINE);
    let items = complete(&mut ws, &uri, 1, IS_BLA.len());
    let mut item = item(&items, "isBlank");
    for _ in 0..2 {
        item = ws.request("completionItem/resolve", item);
        assert_eq!(range(1, 37, 1, 42), item["textEdit"]["range"], "{item}");
    }
}

#[test]
fn test_initial_completion_response_item_defaults_are_translated() {
    let mut ws = Workspace::new();
    ws.capabilities["textDocument"]["completion"]["completionList"] = json!({ "itemDefaults": ["editRange", "insertTextFormat", "insertTextMode", "data"] });
    ws.import_projects(&["maven/salut"]);
    let uri = script_uri(&ws, "salut", "ItemDefaults.jsh");
    open(&mut ws, &uri, SECOND_LINE);
    let list = ws.request("textDocument/completion", at(&uri, 1, IS_BLA.len()));
    let edit_range = &list["itemDefaults"]["editRange"];
    let replace = edit_range.get("replace").unwrap_or(edit_range);
    assert_eq!(range(1, 37, 1, 42), *replace, "{}", list["itemDefaults"]);
}

#[test]
fn test_additional_text_edit_for_import_is_dropped_not_left_in_synthetic_coordinates() {
    let (mut ws, uri) = lazy_workspace("ImportCompletion.jsh", "int x = 1;\nStringUti");
    let items = complete(&mut ws, &uri, 1, "StringUti".len());
    let item = ws.request("completionItem/resolve", item(&items, "StringUtils"));
    assert_eq!(0, item["additionalTextEdits"].as_array().map_or(0, Vec::len), "{item}");
}

#[test]
fn test_completion_on_incomplete_trailing_statement() {
    let (mut ws, uri) = salut("Incomplete.jsh", "int x = 1;\nSystem.out.");
    item(&complete(&mut ws, &uri, 1, "System.out.".len()), "println");
}

/// The generated class is not proposed elsewhere.
#[test]
fn generated_classes_are_hidden_from_other_files() {
    let (mut ws, _) = salut("Hidden.jsh", "int x = 1;");
    let other = script_uri(&ws, "salut", "src/main/java/Other.java");
    let text = "class Other { __Jdt }";
    ws.open_with(&other, text);
    let list = ws.request("textDocument/completion", at(&other, 0, text.len() - 2));
    assert!(!list.to_string().contains("Scratchpad"), "{list}");
}
