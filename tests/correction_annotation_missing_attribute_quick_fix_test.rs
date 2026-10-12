//! Port of `org.eclipse.jdt.ls.core.internal.correction.AnnotationMissingAttributeQuickFixTest`.

mod common;

use common::quickfix::{Expected, QuickFixTest};

fn setup() -> (QuickFixTest, std::path::PathBuf) {
    let mut t = QuickFixTest::new();
    let root = t.ws.new_empty_project(&common::jdtls::test_default_options());
    (t, root)
}

fn check(annotation_source: &str, expected_annotation: &str) {
    let (mut t, root) = setup();
    t.ws.create_cu(&root, "src", "test", "C.java", annotation_source);
    let cu = t.ws.create_cu(&root, "src", "test", "A.java", "package test;\n\npublic class A {\n  @C\n  int myInt = 0;\n}\n");
    let expected = format!("package test;\n\npublic class A {{\n  {expected_annotation}\n  int myInt = 0;\n}}\n");
    t.assert_code_actions(&cu, &[Expected::new("Add missing attributes", &expected)]);
}

#[test]
fn test_one_attribute() {
    // FIXME: https://github.com/eclipse-jdt/eclipse.jdt.ui/issues/334
    check("package test;\npublic @interface C {\n  String value();\n}\n", "@C(value = \"\")");
}

#[test]
fn test_one_required_attribute() {
    check("package test;\npublic @interface C {\n  String value();\n  String otherValue() default \"prefix\";\n}\n", "@C(value = \"\")");
}

#[test]
fn test_multiple_required_attributes() {
    check("package test;\npublic @interface C {\n  String value1();\n  String value2();\n  String otherValue() default \"prefix\";\n}\n", "@C(value1 = \"\", value2 = \"\")");
}
