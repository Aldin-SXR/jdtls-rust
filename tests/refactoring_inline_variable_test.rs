//! Port of `org.eclipse.jdt.ls.core.internal.refactoring.InlineVariableTest`.

mod common;

use common::inline::{assert_failure, assert_normal_edit, InlineTest};

const INLINE_LOCAL_VARIABLE: &str = "Inline local variable";

const OPERATION: &str = "inlineLocalVariable";

fn setup_with(confirmation: bool) -> InlineTest {
    InlineTest::with(INLINE_LOCAL_VARIABLE, OPERATION, confirmation, false)
}

fn setup() -> InlineTest {
    setup_with(true)
}

#[test]
fn test_inline_local_variable() {
    let mut t = setup();

    let mut buf = String::new();
    buf.push_str("package test;\n");
    buf.push_str("public class E {\n");
    buf.push_str("    public void foo(String[] parameters, int j) {\n");
    buf.push_str("        int /*]*/temp/*[*/ = parameters.length + j;\n");
    buf.push_str("        int temp1 = temp;\n");
    buf.push_str("        System.out.println(temp);\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");

    let cu = t.t.ws.create_cu(&t.root.clone(), "src", "test", "E.java", &buf);

    let mut buf = String::new();
    buf.push_str("package test;\n");
    buf.push_str("public class E {\n");
    buf.push_str("    public void foo(String[] parameters, int j) {\n");
    buf.push_str("        int temp1 = parameters.length + j;\n");
    buf.push_str("        System.out.println(parameters.length + j);\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");

    t.assert_inlined(&cu, &buf);
}

#[test]
fn test_inline_local_variable_with_no_references() {
    let mut t = setup();

    let mut buf = String::new();
    buf.push_str("package test;\n");
    buf.push_str("public class E {\n");
    buf.push_str("    public void foo(String[] parameters, int j) {\n");
    buf.push_str("        int temp = parameters.length + j;\n");
    buf.push_str("        int /*]*/temp1/*[*/ = temp;\n");
    buf.push_str("        System.out.println(temp);\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");

    let cu = t.t.ws.create_cu(&t.root.clone(), "src", "test", "E.java", &buf);
    t.assert_not_offered(&cu);
    let result = t.request(&cu);
    assert_failure(&result);
    assert!(result["errorMessage"].as_str().unwrap().contains("no references"), "{result:#}");
}

const DECLARATION: &str = "class E { int m() { int /*]*/value/*[*/ = 7; return value + value; } }";
const REFERENCE: &str = "class E { int m() { int value = 7; return /*]*/value/*[*/ + value; } }";

fn assert_inline_local_variable(source: &str) {
    let mut t = setup();
    let unit = t.unit(source);
    t.assert_command(&unit);
    let result = t.request(&unit);
    assert_normal_edit(&result);
    let inlined = t.evaluate(&result["edit"]);
    assert!(!inlined.contains("value"), "{inlined}");
    assert!(inlined.contains('7'), "{inlined}");
}

#[test]
fn test_inline_local_variable_declaration() {
    assert_inline_local_variable(DECLARATION);
}

#[test]
fn test_inline_local_variable_reference() {
    assert_inline_local_variable(REFERENCE);
}

#[test]
fn test_inline_local_variable_compile_problem_is_not_offered_but_direct_request_requires_confirmation() {
    let mut t = setup();
    let unit = t.unit("class E { String m() { Integer /*]*/value/*[*/ = null; return value.toString(); } }");
    t.assert_not_offered(&unit);
    t.assert_confirmation(&unit);
}

#[test]
fn test_fatal_inline_local_variable_failure() {
    for confirmation in [true, false] {
        let mut t = setup_with(confirmation);
        let unit = t.unit("class E { int m() { int /*]*/value/*[*/ = 1; value = 2; return value; } }");
        t.assert_not_offered(&unit);
        assert_failure(&t.request(&unit));
    }
}

#[test]
fn test_non_fatal_inline_local_variable_direct_request_without_confirmation_support() {
    let mut t = setup_with(false);
    let unit = t.unit("class E { String m() { Integer /*]*/value/*[*/ = null; return value.toString(); } }");
    t.assert_not_offered(&unit);
    let result = t.request(&unit);
    assert_normal_edit(&result);
    assert!(!t.evaluate(&result["edit"]).contains("value"));
}

#[test]
fn test_uninitialized_inline_local_variable_failure() {
    for confirmation in [true, false] {
        let mut t = setup_with(confirmation);
        let unit = t.unit("class E { void m() { int /*]*/value/*[*/; } }");
        t.assert_not_offered(&unit);
        let result = t.request(&unit);
        assert_failure(&result);
        assert!(result["errorMessage"].as_str().unwrap().contains("not initialized"), "{result:#}");
    }
}

#[test]
fn test_inline_local_variable_preserves_legacy_edit() {
    for source in [DECLARATION, REFERENCE] {
        let mut old = setup_with(false);
        let unit = old.unit(source);
        let edit = old.legacy_edit(&unit);
        let legacy = old.evaluate(&edit);
        let mut t = setup();
        let unit = t.unit(source);
        t.assert_inlined(&unit, &legacy);
    }
}

#[test]
fn test_legacy_inline_local_variable_code_action() {
    for (resolve, source) in [(false, DECLARATION), (false, REFERENCE), (true, DECLARATION), (true, REFERENCE)] {
        let mut t = InlineTest::with(INLINE_LOCAL_VARIABLE, OPERATION, false, resolve);
        let unit = t.unit(source);
        let edit = t.legacy_edit(&unit);
        let inlined = t.evaluate(&edit);
        assert!(!inlined.contains("value"), "{inlined}");
        assert!(inlined.contains('7'), "{inlined}");
    }
}

#[test]
fn test_unused_local_variable_is_not_offered_to_legacy_client() {
    let mut t = setup_with(false);
    let unit = t.unit("class E { void m() { int /*]*/value/*[*/ = 7; } }");
    t.assert_not_offered(&unit);
}
