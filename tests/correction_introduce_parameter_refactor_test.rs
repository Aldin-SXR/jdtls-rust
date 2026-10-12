//! Port of `org.eclipse.jdt.ls.core.internal.correction.IntroduceParameterRefactorTest`.

mod common;

use common::jdtls::{range, test_default_options};
use common::quickfix::QuickFixTest;
use serde_json::json;

const REFACTOR_INTRODUCE_PARAMETER: &str = "refactor.introduce.parameter";

/// `setup()` with `ClientPreferences.isAdvancedIntroduceParameterRefactoringSupported()`
/// mocked as `advanced`. The mock is switched mid-test upstream; here the two
/// phases each get their own server started with the matching capability.
fn setup(advanced: bool) -> (QuickFixTest, std::path::PathBuf) {
    let mut t = QuickFixTest::new();
    t.ws.init_options["extendedClientCapabilities"]["advancedIntroduceParameterRefactoringSupport"] = json!(advanced);
    let root = t.ws.new_empty_project(&test_default_options());
    t.set_ignored_kind(&[
        "refactor",
        "source.overrideMethods",
        "source.generate.toString",
        "source.generate.constructors",
        "refactor.extract.field",
        "refactor.extract.variable",
        "refactor.extract.constant",
        "refactor.assign.field",
        "refactor.assign.variable",
        "refactor.inline",
    ]);
    (t, root)
}

const SOURCE: &str = "package test1;\npublic class E {\n    public void foo(){\r\n        greeting();\r\n    }\r\n\r\n    private void greeting() {\r\n        System.out.println(\"Hello World\");\r\n    }\n}\n";

#[test]
fn test_introduce_parameter() {
    // testIntroduceParameterCommand: advanced introduce parameter supported
    let (mut t, root) = setup(true);
    t.set_ignored_commands(&["Assign statement to new field", "Generate Constructors...", "Generate Constructors"]);
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", SOURCE);
    let r = range(7, 30, 7, 30);
    let code_actions = t.evaluate_code_actions_range(&cu, r.clone());
    assert_eq!(2, code_actions.len(), "{code_actions:#?}");
    let action = &code_actions[0];
    assert_eq!(REFACTOR_INTRODUCE_PARAMETER, action["kind"].as_str().unwrap());
    assert_eq!("Introduce Parameter...", action["title"].as_str().unwrap());
    let c = &action["command"];
    assert_eq!("java.action.applyRefactoringCommand", c["command"].as_str().unwrap());
    assert!(c["arguments"].is_array());
    assert_eq!("introduceParameter", c["arguments"][0].as_str().unwrap());

    // when(clientPreferences.isAdvancedIntroduceParameterRefactoringSupported()).thenReturn(false);
    // testIntroduceParameterAction
    let (mut t, root) = setup(false);
    t.set_ignored_commands(&["Assign statement to new field", "Generate Constructors...", "Generate Constructors"]);
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", SOURCE);
    let code_actions = t.evaluate_code_actions_range(&cu, r);
    //assertEquals(2, codeActions.size());
    let action = &code_actions[0];
    assert_eq!(REFACTOR_INTRODUCE_PARAMETER, action["kind"].as_str().unwrap());
    assert_eq!("Introduce Parameter...", action["title"].as_str().unwrap());
    let workspace_edit = &action["edit"];
    assert!(!workspace_edit.is_null());
    let changes = workspace_edit["changes"].as_object().expect("changes");
    let text_edits = changes.values().next().unwrap().as_array().unwrap();
    assert_eq!(1, text_edits.len());
    let text_edit = &text_edits[0];
    assert_eq!(
        "\"Hello World\");\r\n    }\r\n\r\n    private void greeting(String string) {\r\n        System.out.println(string",
        text_edit["newText"].as_str().unwrap()
    );
}
