//! Port of `org.eclipse.jdt.ls.core.internal.handlers.GenerateFinalModifiersActionTest`.

mod common;

use common::quickfix::{Expected, QuickFixTest};

#[test]
fn test_insert_final_modifier_where_possible() {
    let mut t = QuickFixTest::new();
    let root = t.ws.new_empty_project(&common::jdtls::test_default_options());
    t.set_ignored_kind(&[""]);

    let mut buf = String::new();
    buf.push_str("package test;\n");
    buf.push_str("public class A {\n");
    buf.push_str("  public static void abc(int x){\n");
    buf.push_str("    int b = 3;\n");
    buf.push_str("  }\n");
    buf.push_str("}");
    let cu = t.ws.create_cu(&root, "src", "test", "A.java", &buf);

    let mut buf = String::new();
    buf.push_str("package test;\n");
    buf.push_str("public class A {\n");
    buf.push_str("  public static void abc(final int x){\n");
    buf.push_str("    final int b = 3;\n");
    buf.push_str("  }\n");
    buf.push_str("}");
    let e1 = Expected::new("Change modifiers to final where possible", &buf);

    t.assert_code_actions(&cu, &[e1]);
}
