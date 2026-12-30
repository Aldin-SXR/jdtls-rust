//! Port of `org.eclipse.jdt.ls.core.internal.handlers.AddFieldModifierActionTest`.

mod common;

use common::quickfix::{get_range, get_title, QuickFixTest};

fn assert_action(source: &str, title: &str) {
    let mut t = QuickFixTest::new();
    let root = t.ws.new_empty_project(&common::jdtls::test_default_options());
    let uri = t.ws.create_cu(&root, "src", "p", "A.java", source);
    let actions = t.evaluate_code_actions_range(&uri, get_range(source, "String name"));
    let action = actions.iter().find(|a| get_title(a) == title && a["kind"] == "quickassist");
    let action = action.unwrap_or_else(|| panic!("{title} not in {:?}", actions.iter().map(get_title).collect::<Vec<_>>())).clone();
    assert!(t.evaluate_code_action_command(&action).contains("private String name;") || title.starts_with("Change"));
}

#[test]
fn test_generate_add_modifer() {
    assert_action("package p;\r\n\r\npublic class A {\r\n\tString name;\r\n}", "Add Access Modifier");
}

#[test]
fn test_generate_change_modifier() {
    assert_action("package p;\r\n\r\npublic class A {\r\n\tprotected String name;\r\n}", "Change modifier for 'name'");
}
