//! Port of `org.eclipse.jdt.ls.core.internal.refactoring.InlineMethodTest`.

mod common;

use common::jdtls::test_default_options;
use common::quickfix::{Expected, QuickFixTest};

/// `ActionMessages.InlineMethodRefactoringAction_label`.
const INLINE_METHOD: &str = "Inline Method";
const REFACTOR_INLINE: &str = "refactor.inline";

fn setup() -> (QuickFixTest, std::path::PathBuf) {
    let mut t = QuickFixTest::new();
    t.set_selection_test();
    let root = t.ws.new_empty_project(&test_default_options());
    (t, root)
}

#[test]
fn test_inline_method_declaration_selected() {
    let (mut t, root) = setup();

    let mut buf = String::new();
    buf.push_str("package test;\n");
    buf.push_str("public class E {\n");
    buf.push_str("    public String /*]*/foo/*[*/() {\n");
    buf.push_str("        String temp = \"method declaration\";\n");
    buf.push_str("        return temp;\n");
    buf.push_str("    }\n");
    buf.push_str("    public void bar() {\n");
    buf.push_str("        String value = foo();\n");
    buf.push_str("    }\n");
    buf.push_str("    public void bar2() {\n");
    buf.push_str("        String value = foo();\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");

    let cu = t.ws.create_cu(&root, "src", "test", "E.java", &buf);

    let mut buf = String::new();
    buf.push_str("package test;\n");
    buf.push_str("public class E {\n");
    buf.push_str("    public void bar() {\n");
    buf.push_str("        String temp = \"method declaration\";\n");
    buf.push_str("        String value = temp;\n");
    buf.push_str("    }\n");
    buf.push_str("    public void bar2() {\n");
    buf.push_str("        String temp = \"method declaration\";\n");
    buf.push_str("        String value = temp;\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");

    let expected = Expected::with_kind(INLINE_METHOD, &buf, REFACTOR_INLINE);
    t.assert_code_actions(&cu, &[expected]);
}

#[test]
fn test_inline_method_invocation_selected() {
    let (mut t, root) = setup();

    let mut buf = String::new();
    buf.push_str("package test;\n");
    buf.push_str("public class E {\n");
    buf.push_str("    public String foo() {\n");
    buf.push_str("        String temp = \"method declaration\";\n");
    buf.push_str("        return temp;\n");
    buf.push_str("    }\n");
    buf.push_str("    public void bar() {\n");
    buf.push_str("        String value = /*]*/foo/*[*/();\n");
    buf.push_str("    }\n");
    buf.push_str("    public void bar2() {\n");
    buf.push_str("        String value = foo();\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");

    let cu = t.ws.create_cu(&root, "src", "test", "E.java", &buf);

    let mut buf = String::new();
    buf.push_str("package test;\n");
    buf.push_str("public class E {\n");
    buf.push_str("    public String foo() {\n");
    buf.push_str("        String temp = \"method declaration\";\n");
    buf.push_str("        return temp;\n");
    buf.push_str("    }\n");
    buf.push_str("    public void bar() {\n");
    buf.push_str("        String temp = \"method declaration\";\n");
    buf.push_str("        String value = /*]*/temp;\n");
    buf.push_str("    }\n");
    buf.push_str("    public void bar2() {\n");
    buf.push_str("        String value = foo();\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");

    let expected = Expected::with_kind(INLINE_METHOD, &buf, REFACTOR_INLINE);
    t.assert_code_actions(&cu, &[expected]);
}
