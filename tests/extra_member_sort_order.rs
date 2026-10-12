//! Extra scenarios beyond the upstream suite: `java.memberSortOrder` changes the category order
//! the "Sort Members" source action uses (`MembersOrderPreferenceCacheCommon`). Run with
//! `JDTLS_ORACLE=1` to compare against the real jdt.ls.
mod common;

use common::quickfix::{get_range, get_title, QuickFixTest};
use serde_json::{json, Value};

const SOURCE: &str = "package p;\n\npublic class A {\n\tvoid m() {}\n\tstatic int sf;\n\tint f;\n\tA() {}\n\tstatic void sm() {}\n\tclass T {}\n}\n";

fn sorted(order: Option<&str>) -> String {
    let mut t = QuickFixTest::new();
    t.set_ignored_kind(&[]);
    if let Some(order) = order {
        t.ws.settings["java"]["memberSortOrder"] = json!(order);
    }
    let root = t.ws.new_empty_project(&common::jdtls::test_default_options());
    let uri = t.ws.create_cu(&root, "src", "p", "A.java", SOURCE);
    let range = get_range(&t.ws.read(&uri), "int f");
    let actions = t.evaluate_code_actions_range(&uri, range);
    let action: Value = actions
        .iter()
        .find(|a| a["kind"] == "source.sortMembers" && get_title(a) == "Sort Members for 'A.java'")
        .expect("sort members action")
        .clone();
    t.evaluate_code_action_command(&action)
}

#[test]
fn default_order_is_types_statics_fields_constructors_methods() {
    let result = sorted(None);
    let positions: Vec<usize> = ["class T", "static int sf", "static void sm", "int f;", "A()", "void m()"]
        .iter()
        .map(|needle| result.find(needle).unwrap_or_else(|| panic!("{needle} in {result}")))
        .collect();
    assert!(positions.windows(2).all(|w| w[0] < w[1]), "{result}");
}

#[test]
fn member_sort_order_preference_reorders_the_categories() {
    let result = sorted(Some("M,F,C,I,SM,SI,SF,T"));
    let positions: Vec<usize> = ["void m()", "int f;", "A()", "static void sm", "static int sf", "class T"]
        .iter()
        .map(|needle| result.find(needle).unwrap_or_else(|| panic!("{needle} in {result}")))
        .collect();
    assert!(positions.windows(2).all(|w| w[0] < w[1]), "{result}");
}

#[test]
fn incomplete_member_sort_order_falls_back_to_the_default() {
    assert_eq!(sorted(Some("M,F")), sorted(None));
}
