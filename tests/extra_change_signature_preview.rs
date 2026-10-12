//! Extra scenarios beyond the upstream suite: `java/getRefactorEdit` `changeSignature` with the
//! `preview` argument. A client that supports change annotations receives the edit with every
//! text edit annotated, and the annotation asks for confirmation
//! (`GetRefactorEditHandler`, `ChangeSignatureHandler.CHANGE_SIGNATURE_ANNOTATION_ID`).
//! Run with `JDTLS_ORACLE=1` to compare against the real jdt.ls.
mod common;
use common::jdtls::{test_default_options, Workspace};
use serde_json::{json, Value};

fn edit_for(preview: bool, change_annotations: bool) -> Value {
    let mut ws = Workspace::new();
    if change_annotations {
        ws.capabilities["workspace"]["workspaceEdit"]["changeAnnotationSupport"] = json!({ "groupsOnLabel": true });
    }
    let project = ws.new_empty_project(&test_default_options());
    let source = "package p;\n\npublic class A {\n\tpublic void getName(String input) {\n\t}\n}\n";
    let uri = ws.create_cu(&project, "src", "p", "A.java", source);
    let start = source.find("getName").unwrap();
    let line = source[..start].matches('\n').count();
    let column = start - source[..start].rfind('\n').map_or(0, |i| i + 1);
    let context = json!({
        "textDocument": { "uri": uri },
        "range": {
            "start": { "line": line, "character": column },
            "end": { "line": line, "character": column + "getName".len() }
        },
        "context": { "diagnostics": [] }
    });
    let actions = ws.request("textDocument/codeAction", context.clone());
    let action = actions.as_array().unwrap().iter().find(|a| a["kind"] == "refactor.change.signature").expect("change signature").clone();
    let command = if action["command"].is_object() { action["command"].clone() } else { action };
    let info = ws.request("java/getChangeSignatureInfo", command["arguments"][1].clone());
    let parameters = vec![info["parameters"][0].clone(), json!({ "type": "String", "name": "second", "defaultValue": "null", "originalIndex": -1 })];
    let result = ws.request(
        "java/getRefactorEdit",
        json!({
            "command": "changeSignature",
            "commandArguments": [info["methodIdentifier"], false, "getName", "public", "void", parameters, [], preview],
            "context": context
        }),
    );
    result["edit"].clone()
}

#[test]
fn preview_edit_carries_a_confirmation_annotation() {
    let edit = edit_for(true, true);
    let annotations = &edit["changeAnnotations"];
    assert_eq!(annotations["java.refactor.ChangeSignature"]["needsConfirmation"], json!(true), "{edit}");
    let changes = edit["documentChanges"].as_array().unwrap();
    let edits: Vec<&Value> = changes.iter().flat_map(|c| c["edits"].as_array().unwrap()).collect();
    assert!(!edits.is_empty());
    assert!(edits.iter().all(|e| e["annotationId"] == "java.refactor.ChangeSignature"), "{edit}");
}

#[test]
fn edit_is_not_annotated_without_preview_or_client_support() {
    for (preview, supported) in [(false, true), (true, false)] {
        let edit = edit_for(preview, supported);
        assert!(edit["changeAnnotations"].is_null(), "{edit}");
        let changes = edit["documentChanges"].as_array().unwrap();
        assert!(changes.iter().flat_map(|c| c["edits"].as_array().unwrap()).all(|e| e["annotationId"].is_null()), "{edit}");
    }
}
