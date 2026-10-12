//! Port of `org.eclipse.jdt.ls.core.internal.correction.VisibilityQuickFixTest`.

mod common;

use common::quickfix::{Expected, QuickFixTest};

fn setup() -> (QuickFixTest, std::path::PathBuf) {
    let mut t = QuickFixTest::new();
    let root = t.ws.new_empty_project(&common::jdtls::test_default_options());
    (t, root)
}

#[test]
fn test_method_reduces_visibility() {
    // Testing IProblem.MethodReducesVisibility
    let (mut t, root) = setup();
    t.ws.create_cu(&root, "src", "test1", "B.java", "package test1;\npublic class B {\n    public void foo() {\n    }\n}\n");
    let cu = t.ws.create_cu(&root, "src", "test1", "A.java", "package test1;\nimport B;\npublic class A extends B {\n    private void foo() {\n    }\n}\n");
    let expected = "package test1;\nimport B;\npublic class A extends B {\n    public void foo() {\n    }\n}\n";
    let e1 = Expected::new("Change visibility of 'A.foo' to 'public'", expected);
    t.assert_code_actions(&cu, &[e1]);
}

#[test]
fn test_inherited_method_reduces_visibility_and_overriding_non_visible_method() {
    // Testing IProblem.InheritedMethodReducesVisibility and IProblem.OverridingNonVisibleMethod;
    // The code action fixes both of these diagnostic issues
    let (mut t, root) = setup();
    t.ws.create_cu(&root, "src", "p", "X.java", "package p;\t\npublic abstract class X {\t\n\tabstract void foo();\t\n\tpublic interface I {\t\n\t\tvoid foo();\t\n\t}\t\n}");
    let expected = "package p;\t\npublic abstract class X {\t\n\tprotected abstract void foo();\t\n\tpublic interface I {\t\n\t\tvoid foo();\t\n\t}\t\n}";
    let cu = t.ws.create_cu(&root, "src", "q", "Y.java", "package q;\t\npublic abstract class Y extends p.X {\t\n\tvoid foo(){}\t\n}\t\nclass Z extends Y implements p.X.I {\t\n}");
    let e3 = Expected::new("Change visibility of 'X.foo' to 'protected'", expected);
    t.assert_code_actions(&cu, &[e3]);
}
