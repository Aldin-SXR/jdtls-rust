//! Port of `org.eclipse.jdt.ls.core.internal.correction.RenameRefactorTest`.

mod common;

use common::quickfix::{get_range, get_title, QuickFixTest};
use serde_json::Value;

const SOURCE: &str = "package test1;\npublic class E {\n    public void foo() {\n        String text = \"\";\n    }\n}\n";

fn rename_action(name: &str) -> Option<Value> {
    let mut t = QuickFixTest::new();
    t.ws.init_options["extendedClientCapabilities"]["advancedExtractRefactoringSupport"] = Value::Bool(true);
    let root = t.ws.new_empty_project(&common::jdtls::test_default_options());
    let uri = t.ws.create_cu(&root, "src", "test1", "E.java", SOURCE);
    t.evaluate_code_actions_range(&uri, get_range(SOURCE, name)).into_iter().find(|a| get_title(a) == "Rename...")
}

fn test_rename(name: &str) {
    let action = rename_action(name).expect("Rename...");
    assert_eq!("refactor.rename", action["kind"]);
    let command = &action["command"];
    assert_eq!("java.action.rename", command["command"]);
    let position = &command["arguments"][0];
    assert_eq!(SOURCE.rfind(name).unwrap() as u64, position["offset"].as_u64().unwrap());
    assert_eq!(name.len() as u64, position["length"].as_u64().unwrap());
}

#[test]
fn test_rename_method() {
    test_rename("foo");
}

#[test]
fn test_rename_class() {
    test_rename("E");
}

#[test]
fn test_rename_variable() {
    test_rename("text");
}

#[test]
fn test_no_rename_for_binary_type() {
    assert!(rename_action("String").is_none());
}

#[test]
fn test_no_rename_for_keyword() {
    assert!(rename_action("public").is_none());
}
