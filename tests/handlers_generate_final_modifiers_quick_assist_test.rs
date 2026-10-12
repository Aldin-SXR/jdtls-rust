//! Port of `org.eclipse.jdt.ls.core.internal.handlers.GenerateFinalModifiersQuickAssistTest`.

mod common;

use common::quickfix::{get_range, get_title, QuickFixTest};
use serde_json::Value;

fn setup(source: &str) -> (QuickFixTest, String) {
    let mut t = QuickFixTest::new();
    let root = t.ws.new_empty_project(&common::jdtls::test_default_options());
    let uri = t.ws.create_cu(&root, "src", "p", "A.java", source);
    (t, uri)
}

/// `CodeActionHandlerTest.titleExists`.
fn title_exists(actions: &[Value], title: &str) -> bool {
    actions.iter().any(|a| get_title(a) == title)
}

/// `server.codeAction(CodeActionUtil.constructCodeActionParams(unit, selection))`.
fn code_actions(t: &mut QuickFixTest, uri: &str, selection: &str) -> Vec<Value> {
    let range = get_range(&t.ws.read(uri), selection);
    t.evaluate_code_actions_range(uri, range)
}

#[test]
fn test_insert_final_modifier_for_field_declaration_quick_assist() {
    let (mut t, uri) = setup("package p;\r\n\r\npublic class A {\r\n\tprivate String name = \"a\";\r\n\tprivate String test;\r\n}");
    let actions = code_actions(&mut t, &uri, "String name");
    assert!(title_exists(&actions, "Add final modifier for 'name'"));
    let actions = code_actions(&mut t, &uri, "a\";");
    assert!(title_exists(&actions, "Add final modifier for 'name'"));
    let actions = code_actions(&mut t, &uri, "test;");
    assert!(title_exists(&actions, "Add final modifier for 'test'"));
}

#[test]
fn test_insert_final_modifier_for_field_declarations_quick_assist() {
    let (mut t, uri) = setup("package p;\r\n\r\npublic class A {\r\n\tprivate String name;\r\n\tprivate String name1 = \"b\";\r\n}");
    let actions = code_actions(&mut t, &uri, "private String name;\r\n\tprivate String name1 = \"b\";");
    assert!(title_exists(&actions, "Change modifiers to final"));
}

#[test]
fn test_insert_final_modifier_for_parameter_quick_assist() {
    let (mut t, uri) = setup("package p;\r\n\r\npublic class A {\r\n\tpublic String getName(String a, String b) {}\r\n}");
    let actions = code_actions(&mut t, &uri, "b");
    assert!(title_exists(&actions, "Add final modifier for 'b'"));
    let actions = code_actions(&mut t, &uri, "String a, String b");
    assert!(title_exists(&actions, "Change modifiers to final"));
}

#[test]
fn test_insert_final_modifier_for_local_variable_selection_quick_assist() {
    let (mut t, uri) = setup("package p;\r\n\r\npublic class A {\r\n\tpublic String getName(String a, String b) {\r\n\t\tString c = a;\r\n\t\tString d = b;\r\n\t}\r\n}");
    let actions = code_actions(&mut t, &uri, "c");
    assert!(title_exists(&actions, "Add final modifier for 'c'"));
    let actions = code_actions(&mut t, &uri, "String c = a;\r\n\t\tString d = b;");
    assert!(title_exists(&actions, "Change modifiers to final"));
    let actions = code_actions(&mut t, &uri, "c = a;\r\n\t\tString d = b;");
    assert!(title_exists(&actions, "Change modifiers to final"));
}

#[test]
fn test_insert_final_modifier_for_local_variable_quick_assist() {
    let (mut t, uri) = setup("package p;\r\n\r\npublic class A {\r\n\tpublic String getName() {\r\n\t\tString c;\r\n\t\tString d, e;\r\n\t}\r\n}");
    let actions = code_actions(&mut t, &uri, "c;");
    assert!(title_exists(&actions, "Add final modifier for 'c'"));
    let actions = code_actions(&mut t, &uri, "String d, e;");
    assert!(title_exists(&actions, "Change modifiers to final"));
    let actions = code_actions(&mut t, &uri, "d");
    assert!(title_exists(&actions, "Add final modifier for 'd'"));
}
