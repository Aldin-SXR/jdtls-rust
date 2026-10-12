//! Port of `org.eclipse.jdt.ls.core.internal.handlers.SortMembersActionTest`.

mod common;

use common::quickfix::{get_range, get_title, QuickFixTest};
use serde_json::{json, Value};

const SOURCE_SORT_MEMBERS: &str = "source.sortMembers";
const QUICK_ASSIST: &str = "quickassist";

fn setup() -> (QuickFixTest, String) {
    let mut t = QuickFixTest::new();
    // The upstream test installs no ignored kinds: `source.*` actions are requested.
    t.set_ignored_kind(&[]);
    let root = t.ws.new_empty_project(&common::jdtls::test_default_options());
    (t, root.to_string_lossy().into_owned())
}

fn create_unit(t: &mut QuickFixTest, root: &str, source: &str) -> String {
    t.ws.create_cu(std::path::Path::new(root), "src", "p", "A.java", source)
}

/// `CodeActionHandlerTest.findAction(codeActions, kind, title)`.
fn find_action<'a>(actions: &'a [Value], kind: &str, title: &str) -> Option<&'a Value> {
    actions.iter().find(|a| a["kind"].as_str() == Some(kind) && get_title(a) == title)
}

/// `CodeActionHandlerTest.getEdit(action)`: resolves the action when needed and
/// returns the workspace edit text.
fn assert_has_edit(t: &mut QuickFixTest, action: &Value) {
    let edit = t.evaluate_code_action_command(action);
    assert!(!edit.is_empty(), "expected a non-empty workspace edit for {}", get_title(action));
}

const CLASS_WITH_PRIVATE_METHOD: &str = "package p;\r\n\r\npublic class A {\r\n\tprivate String name;\r\n\tprivate String getPrivateStr() { return \"private\"; }\r\n\tpublic String publicName;\r\n}";
const CLASS_SORTED: &str = "package p;\r\n\r\npublic class A {\r\n\tprivate String name;\r\n\tpublic String publicName;\r\n}";

#[test]
fn test_sort_member_action_exists() {
    let (mut t, root) = setup();
    let uri = create_unit(&mut t, &root, CLASS_WITH_PRIVATE_METHOD);
    let range = get_range(&t.ws.read(&uri), "String name");
    let actions = t.evaluate_code_actions_range(&uri, range);
    let action = find_action(&actions, SOURCE_SORT_MEMBERS, "Sort Members for 'A.java'").expect("sort members action").clone();
    assert_has_edit(&mut t, &action);
}

#[test]
fn test_sort_member_action_not_exists() {
    let (mut t, root) = setup();
    let uri = create_unit(&mut t, &root, CLASS_SORTED);
    let range = get_range(&t.ws.read(&uri), "String name");
    let actions = t.evaluate_code_actions_range(&uri, range);
    assert!(find_action(&actions, SOURCE_SORT_MEMBERS, "Sort Members for 'A.java'").is_none());
}

#[test]
fn test_sort_member_action_exists_with_volatile_changes() {
    let (mut t, root) = setup();
    t.ws.settings["java"]["codeAction"]["sortMembers"]["avoidVolatileChanges"] = json!(false);
    let uri = create_unit(&mut t, &root, CLASS_SORTED);
    let range = get_range(&t.ws.read(&uri), "String name");
    let actions = t.evaluate_code_actions_range(&uri, range);
    let action = find_action(&actions, SOURCE_SORT_MEMBERS, "Sort Members for 'A.java'").expect("sort members action").clone();
    assert_has_edit(&mut t, &action);
}

#[test]
fn test_sort_member_quick_assist_exists_for_type_declaration() {
    let (mut t, root) = setup();
    let uri = create_unit(&mut t, &root, CLASS_WITH_PRIVATE_METHOD);
    let range = get_range(&t.ws.read(&uri), "A");
    let actions = t.evaluate_code_actions_range(&uri, range);
    let action = find_action(&actions, QUICK_ASSIST, "Sort Members for 'A.java'").expect("sort members quick assist").clone();
    assert_has_edit(&mut t, &action);
}

#[test]
fn test_sort_member_quick_assist_exists_for_selection() {
    let (mut t, root) = setup();
    let uri = create_unit(&mut t, &root, CLASS_WITH_PRIVATE_METHOD);
    let range = get_range(&t.ws.read(&uri), "private String getPrivateStr() { return \"private\"; }\r\n\tpublic String publicName;");
    let actions = t.evaluate_code_actions_range(&uri, range);
    let action = find_action(&actions, QUICK_ASSIST, "Sort Selected Members").expect("sort selected members quick assist").clone();
    assert_has_edit(&mut t, &action);
}
