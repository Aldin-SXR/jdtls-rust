//! Port of `org.eclipse.jdt.ls.core.internal.refactoring.InlineConstantTest`.

mod common;

use common::inline::{assert_failure, assert_normal_edit, InlineTest};

const INLINE_CONSTANT: &str = "Inline Constant";

const OPERATION: &str = "inlineConstant";

fn setup_with(confirmation: bool) -> InlineTest {
    InlineTest::with(INLINE_CONSTANT, OPERATION, confirmation, false)
}

fn setup() -> InlineTest {
    setup_with(true)
}

#[test]
fn test_inline_constant_declaration_selected() {
    let mut t = setup();

    let mut buf = String::new();
    buf.push_str("package test;\n");
    buf.push_str("public class E {\n");
    buf.push_str("    private static final String /*]*/LOGGER_NAME/*[*/ = \"TEST.E\";\n");
    buf.push_str("    public void foo() {\n");
    buf.push_str("        System.out.println(LOGGER_NAME);\n");
    buf.push_str("    }\n");
    buf.push_str("    public void bar() {\n");
    buf.push_str("        String value = LOGGER_NAME;\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");

    let cu = t.t.ws.create_cu(&t.root.clone(), "src", "test", "E.java", &buf);

    let mut buf = String::new();
    buf.push_str("package test;\n");
    buf.push_str("public class E {\n");
    buf.push_str("    public void foo() {\n");
    buf.push_str("        System.out.println(\"TEST.E\");\n");
    buf.push_str("    }\n");
    buf.push_str("    public void bar() {\n");
    buf.push_str("        String value = \"TEST.E\";\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");

    t.assert_inlined(&cu, &buf);
}

#[test]
fn test_inline_constant_invocation_selected() {
    let mut t = setup();

    let mut buf = String::new();
    buf.push_str("package test;\n");
    buf.push_str("public class E {\n");
    buf.push_str("    private static final String LOGGER_NAME = \"TEST.E\";\n");
    buf.push_str("    public void foo() {\n");
    buf.push_str("        System.out.println(/*]*/LOGGER_NAME/*[*/);\n");
    buf.push_str("    }\n");
    buf.push_str("    public void bar() {\n");
    buf.push_str("        String value = LOGGER_NAME;\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");

    let cu = t.t.ws.create_cu(&t.root.clone(), "src", "test", "E.java", &buf);

    let mut buf = String::new();
    buf.push_str("package test;\n");
    buf.push_str("public class E {\n");
    buf.push_str("    private static final String LOGGER_NAME = \"TEST.E\";\n");
    buf.push_str("    public void foo() {\n");
    buf.push_str("        System.out.println(/*]*/\"TEST.E\"/*[*/);\n");
    buf.push_str("    }\n");
    buf.push_str("    public void bar() {\n");
    buf.push_str("        String value = LOGGER_NAME;\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");

    t.assert_inlined(&cu, &buf);
}

#[test]
fn test_inline_constant_no_reference() {
    let mut t = setup();

    let mut buf = String::new();
    buf.push_str("package test;\n");
    buf.push_str("public class E {\n");
    buf.push_str("    private static final String /*]*/LOGGER_NAME/*[*/ = \"TEST.E\";\n");
    buf.push_str("}\n");

    let cu = t.t.ws.create_cu(&t.root.clone(), "src", "test", "E.java", &buf);
    t.assert_not_offered(&cu);
}

#[test]
fn test_inline_constant_no_references_with_imports() {
    let mut t = setup();

    let mut buf = String::new();
    buf.push_str("package test;\n");
    buf.push_str("import java.util.HashMap;\n");
    buf.push_str("import java.util.Map;\n");
    buf.push_str("public class E {\n");
    buf.push_str("    public static final Map /*]*/map/*[*/ = new HashMap<>();\n");
    buf.push_str("}\n");

    let cu = t.t.ws.create_cu(&t.root.clone(), "src", "test", "E.java", &buf);
    t.assert_not_offered(&cu);
}

#[test]
fn test_inline_constant_declaration() {
    let mut t = setup();
    let unit = t.unit("class E { static final int /*]*/VALUE/*[*/ = 7; int a() { return VALUE; } int b() { return VALUE; } }");
    t.assert_command(&unit);
    let result = t.request(&unit);
    assert_normal_edit(&result);
    let source = t.evaluate(&result["edit"]);
    assert!(!source.contains("VALUE"), "{source}");
    assert_eq!(2, source.matches("return 7").count(), "{source}");
}

#[test]
fn test_inline_constant_reference() {
    let mut t = setup();
    let unit = t.unit("class E { static final int VALUE = 7; int a() { return /*]*/VALUE/*[*/; } int b() { return VALUE; } }");
    t.assert_command(&unit);
    let result = t.request(&unit);
    assert_normal_edit(&result);
    let source = t.evaluate(&result["edit"]);
    assert!(source.contains("static final int VALUE = 7"), "{source}");
    assert!(source.contains("/*]*/7/*[*/"), "{source}");
    assert!(source.contains("int b() { return VALUE; }"), "{source}");
}

#[test]
fn test_inline_constant_references_in_another_file() {
    let mut t = setup();
    t.t.ws.create_cu(&t.root.clone(), "src", "test", "Consumer.java", "package test; class Consumer { int m() { return E.VALUE; } }");
    let unit = t.unit("public class E { public static final int /*]*/VALUE/*[*/ = 7; }");
    t.assert_command(&unit);
    let result = t.request(&unit);
    assert_normal_edit(&result);
    let changes = result["edit"]["changes"].as_object().unwrap();
    assert_eq!(2, changes.len(), "{result:#}");
    for (uri, edits) in changes {
        let inlined = t.evaluate(&serde_json::json!({ "changes": { uri: edits } }));
        assert!(!inlined.contains("VALUE"), "{inlined}");
    }
}

#[test]
fn test_fatal_inline_constant_failure() {
    for confirmation in [true, false] {
        let mut t = setup_with(confirmation);
        let unit = t.unit("class E { static final int /*]*/VALUE/*[*/; static { VALUE = 1; } int m() { return VALUE; } }");
        t.assert_not_offered(&unit);
        assert_failure(&t.request(&unit));
    }
}

#[test]
fn test_normal_inline_constant_returns_edit_without_confirmation_support() {
    let mut t = setup_with(false);
    let unit = t.unit("class E { static final int /*]*/VALUE/*[*/ = 7; int m() { return VALUE; } }");
    let edit = t.legacy_edit(&unit);
    assert!(!t.evaluate(&edit).contains("VALUE"));
    let result = t.request(&unit);
    assert_normal_edit(&result);
    assert!(!t.evaluate(&result["edit"]).contains("VALUE"));
}

#[test]
fn test_unused_constant_is_not_offered() {
    for confirmation in [true, false] {
        let mut t = setup_with(confirmation);
        let unit = t.unit("class E { static final int /*]*/VALUE/*[*/ = 7; }");
        t.assert_not_offered(&unit);
        let result = t.request(&unit);
        assert_failure(&result);
        assert_eq!("Failed to inline constant because no references were found.", result["errorMessage"]);
    }
}

#[test]
fn test_inline_constant_preserves_legacy_edit() {
    for source in [
        "class E { static final int /*]*/VALUE/*[*/ = 7; int m() { return VALUE + VALUE; } }",
        "class E { static final int VALUE = 7; int m() { return /*]*/VALUE/*[*/ + VALUE; } }",
    ] {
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
fn test_legacy_inline_constant_code_action() {
    for (resolve, declaration) in [(false, true), (false, false), (true, true), (true, false)] {
        let mut t = InlineTest::with(INLINE_CONSTANT, OPERATION, false, resolve);
        let unit = t.unit(if declaration {
            "class E { static final int /*]*/VALUE/*[*/ = 7; int m() { return VALUE; } }"
        } else {
            "class E { static final int VALUE = 7; int m() { return /*]*/VALUE/*[*/; } }"
        });
        let edit = t.legacy_edit(&unit);
        let inlined = t.evaluate(&edit);
        assert_eq!(!declaration, inlined.contains("static final int VALUE"), "{inlined}");
        assert!(inlined.contains('7'), "{inlined}");
    }
}
