//! Port of `org.eclipse.jdt.ls.core.internal.handlers.ChangeSignatureHandlerTest`.
//!
//! Upstream calls `server.codeAction`, `server.getChangeSignatureInfo` and
//! `ChangeSignatureHandler.getChangeSignatureRefactoring(...)` +
//! `change.perform(...)` directly. Here the same code runs behind
//! `textDocument/codeAction`, `java/getChangeSignatureInfo` and
//! `java/getRefactorEdit` (`changeSignature`); the returned `WorkspaceEdit` is
//! applied to the file, which is what `Change.perform` does to the buffer.

mod common;
use common::jdtls::{apply_edits, test_default_options, Workspace};
use serde_json::{json, Value};
use std::path::PathBuf;

struct Fixture {
    ws: Workspace,
    project: PathBuf,
}

/// `setup()`: an empty project with the source package `p`.
fn setup() -> Fixture {
    let mut ws = Workspace::new();
    let project = ws.new_empty_project(&test_default_options());
    std::fs::create_dir_all(project.join("src").join("p")).unwrap();
    Fixture { ws, project }
}

/// `JDTUtils.toRange(unit, start, length)`.
fn to_range(source: &str, start: usize, length: usize) -> Value {
    let position = |offset: usize| {
        let before = &source[..offset];
        let line = before.matches('\n').count();
        let line_start = before.rfind('\n').map_or(0, |i| i + 1);
        let character: usize = before[line_start..].chars().map(char::len_utf16).sum();
        json!({ "line": line, "character": character })
    };
    json!({ "start": position(start), "end": position(start + length) })
}

/// `CodeActionUtil.constructCodeActionParams(unit, search)`.
fn construct_code_action_params(ws: &Workspace, uri: &str, search: &str) -> Value {
    let source = ws.read(uri);
    let start = source.rfind(search).unwrap();
    json!({
        "textDocument": { "uri": uri },
        "range": to_range(&source, start, search.len()),
        "context": { "diagnostics": [] }
    })
}

/// `server.codeAction(params)` and `CodeActionHandlerTest.findAction(.., REFACTOR_CHANGE_SIGNATURE)`:
/// returns the `applyRefactoringCommand` command of the change signature action.
fn change_signature_command(ws: &mut Workspace, params: &Value) -> Value {
    let code_actions = ws.request("textDocument/codeAction", params.clone());
    let code_actions = code_actions.as_array().expect("code actions");
    let action = code_actions
        .iter()
        .find(|a| a["kind"] == "refactor.change.signature")
        .unwrap_or_else(|| panic!("no change signature action in {code_actions:#?}"));
    let command = if action.get("command").map_or(false, |c| c.is_object()) { &action["command"] } else { action };
    assert_eq!("java.action.applyRefactoringCommand", command["command"]);
    command.clone()
}

/// `ChangeSignatureHandler.getChangeSignatureRefactoring(..)` + `createChange` +
/// `perform`: the file text after applying the `java/getRefactorEdit` result.
#[allow(clippy::too_many_arguments)]
fn change_signature(
    ws: &mut Workspace,
    uri: &str,
    context: &Value,
    method_identifier: &Value,
    method_name: &str,
    modifier: &str,
    return_type: &str,
    parameters: Vec<Value>,
    exceptions: Vec<Value>,
) -> String {
    let edit = ws.request(
        "java/getRefactorEdit",
        json!({
            "command": "changeSignature",
            "commandArguments": [method_identifier, false, method_name, modifier, return_type, parameters, exceptions, false],
            "context": context
        }),
    );
    let edit = &edit["edit"];
    assert!(!edit.is_null(), "no change signature edit");
    let source = ws.read(uri);
    let mut edits = Vec::new();
    for change in edit["documentChanges"].as_array().expect("documentChanges") {
        if change["textDocument"]["uri"] == uri {
            edits.extend(change["edits"].as_array().unwrap().iter().cloned());
        }
    }
    apply_edits(&source, &edits)
}

#[test]
fn test_change_signature_refactoring_exists() {
    let Fixture { mut ws, project } = setup();
    let unit = ws.create_cu(
        &project,
        "src",
        "p",
        "A.java",
        "package p;\r\n\r\npublic class A {\r\n\tpublic void getName(String input) {\r\n\t}\r\n}",
    );
    let params = construct_code_action_params(&ws, &unit, "getName");
    let command = change_signature_command(&mut ws, &params);
    let arguments = command["arguments"].as_array().unwrap();
    assert_eq!(2, arguments.len());
    assert!(arguments[0].is_string());
    assert_eq!("changeSignature", arguments[0]);
    assert!(arguments[1].is_object());
    let info = ws.request("java/getChangeSignatureInfo", arguments[1].clone());
    assert_eq!("public", info["modifier"]);
    assert_eq!(0, info["exceptions"].as_array().map_or(0, |e| e.len()));
    assert_eq!("=TestProject/src<p{A.java[A~getName~QString;", info["methodIdentifier"]);
    assert_eq!("getName", info["methodName"]);
    let parameters = info["parameters"].as_array().unwrap();
    assert_eq!(1, parameters.len());
    assert_eq!("", parameters[0]["defaultValue"]);
    assert_eq!("input", parameters[0]["name"]);
    assert_eq!(0, parameters[0]["originalIndex"]);
    assert_eq!("String", parameters[0]["type"]);
    assert_eq!("void", info["returnType"]);
}

#[test]
fn test_change_signature_refactoring() {
    let Fixture { mut ws, project } = setup();
    let unit = ws.create_cu(
        &project,
        "src",
        "p",
        "A.java",
        "package p;\r\n\r\npublic class A {\r\n\tpublic void getName(String input) {\r\n\t}\r\n}",
    );
    let params = construct_code_action_params(&ws, &unit, "getName");
    let command = change_signature_command(&mut ws, &params);
    let arguments = command["arguments"].as_array().unwrap();
    assert_eq!(2, arguments.len());
    let arg1 = arguments[1].clone();
    assert!(arg1.is_object());
    let info = ws.request("java/getChangeSignatureInfo", arg1.clone());
    // JavaCore.create(info.methodIdentifier) must be an IMethod: the handle identifier of a method.
    assert!(info["methodIdentifier"].as_str().unwrap().contains('~'));
    // ParameterInfo.INDEX_FOR_ADDED
    let parameters = vec![
        info["parameters"][0].clone(),
        json!({ "type": "String", "name": "input1", "defaultValue": "null", "originalIndex": -1 }),
    ];
    let exceptions = vec![json!({ "type": "IOException", "typeHandleIdentifier": null })];
    let source = change_signature(
        &mut ws,
        &unit,
        &arg1,
        &info["methodIdentifier"],
        "getName1",
        "private",
        "String",
        parameters,
        exceptions,
    );
    let expected = "package p;\r\n\r\nimport java.io.IOException;\r\n\r\npublic class A {\r\n\tprivate String getName1(String input, String input1) throws IOException {\r\n\t}\r\n}";
    assert_eq!(expected, source);
}

#[test]
fn test_change_signature_refactoring_javadoc_add_delete() {
    let Fixture { mut ws, project } = setup();
    let unit = ws.create_cu(
        &project,
        "src",
        "p",
        "A.java",
        "package p;\r\n\r\nimport java.io.IOException;\r\n\r\npublic class A {\r\n\t/**\r\n\t * @param input TODO\r\n\t * @throws IOException TODO\r\n\t *\r\n\t */\r\n\tpublic void getName(String input) throws IOException {\r\n\t}\r\n}",
    );
    let params = construct_code_action_params(&ws, &unit, "getName");
    let command = change_signature_command(&mut ws, &params);
    let arguments = command["arguments"].as_array().unwrap();
    assert_eq!(2, arguments.len());
    let arg1 = arguments[1].clone();
    assert!(arg1.is_object());
    let info = ws.request("java/getChangeSignatureInfo", arg1.clone());
    let parameters = vec![
        info["parameters"][0].clone(),
        json!({ "type": "String", "name": "input1", "defaultValue": "null", "originalIndex": -1 }),
    ];
    let exceptions = vec![info["exceptions"][0].clone(), json!({ "type": "Exception", "typeHandleIdentifier": null })];
    let source = change_signature(
        &mut ws,
        &unit,
        &arg1,
        &info["methodIdentifier"],
        "getName1",
        "private",
        "String",
        parameters,
        exceptions,
    );
    let expected = "package p;\r\n\r\nimport java.io.IOException;\r\n\r\npublic class A {\r\n\t/**\r\n\t * @param input TODO\r\n\t * @param input1 TODO\r\n\t * @return TODO\r\n\t * @throws IOException TODO\r\n\t * @throws Exception TODO\r\n\t *\r\n\t */\r\n\tprivate String getName1(String input, String input1) throws IOException, Exception {\r\n\t}\r\n}";
    assert_eq!(expected, source);

    // `fPackageP.createCompilationUnit("A.java", expected, true, null)`: the change is
    // performed upstream, so the unit now holds `expected`.
    let unit_two = ws.create_cu(&project, "src", "p", "A.java", expected);
    assert_eq!(unit, unit_two);
    let params = construct_code_action_params(&ws, &unit, "getName");
    let command = change_signature_command(&mut ws, &params);
    let arguments = command["arguments"].as_array().unwrap();
    assert_eq!(2, arguments.len());
    let arg1 = arguments[1].clone();
    assert!(arg1.is_object());
    let info = ws.request("java/getChangeSignatureInfo", arg1.clone());
    let parameters = vec![info["parameters"][1].clone()];
    let exceptions = vec![info["exceptions"][1].clone()];
    let source = change_signature(
        &mut ws,
        &unit,
        &arg1,
        &info["methodIdentifier"],
        "getName1",
        "private",
        "String",
        parameters,
        exceptions,
    );
    let expected_two = "package p;\r\n\r\npublic class A {\r\n\t/**\r\n\t * @param input1 TODO\r\n\t * @return TODO\r\n\t * @throws Exception TODO\r\n\t *\r\n\t */\r\n\tprivate String getName1(String input1) throws Exception {\r\n\t}\r\n}";
    assert_eq!(expected_two, source);
}
