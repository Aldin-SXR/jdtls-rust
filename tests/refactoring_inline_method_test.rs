//! Port of `org.eclipse.jdt.ls.core.internal.refactoring.InlineMethodTest`.

mod common;

use common::inline::{assert_failure, assert_normal_edit, InlineTest};

/// `ActionMessages.InlineMethodRefactoringAction_label`.
const INLINE_METHOD: &str = "Inline Method";

const OPERATION: &str = "inlineMethod";

fn setup_with(confirmation: bool) -> InlineTest {
    InlineTest::with(INLINE_METHOD, OPERATION, confirmation, false)
}

fn setup() -> InlineTest {
    setup_with(true)
}

#[test]
fn test_inline_method_declaration_selected() {
    let mut t = setup();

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

    let cu = t.t.ws.create_cu(&t.root.clone(), "src", "test", "E.java", &buf);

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

    t.assert_inlined(&cu, &buf);
}

#[test]
fn test_inline_method_invocation_selected() {
    let mut t = setup();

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

    let cu = t.t.ws.create_cu(&t.root.clone(), "src", "test", "E.java", &buf);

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

    t.assert_inlined(&cu, &buf);
}

#[test]
fn test_inline_method_overridden_method_declaration_with_no_edit_is_not_offered() {
    for confirmation in [true, false] {
        let mut t = setup_with(confirmation);
        let source = "package test;\n\npublic class Main {\n    public static void main(String[] args) {\n        A a1 = new A();\n        A a2 = new B();\n\n        a1.test();\n        a2.test();\n    }\n}\n\nclass A {\n    int /*]*/f/*[*/() {\n        return 1;\n    }\n\n    void test() {\n        int x = f();\n        System.out.println(x);\n    }\n}\n\nclass B extends A {\n    @Override\n    int f() {\n        return 2;\n    }\n}\n";
        let cu = t.t.ws.create_cu(&t.root.clone(), "src", "test", "Main.java", source);
        t.assert_not_offered(&cu);
        assert_failure(&t.request(&cu));
    }
}

#[test]
fn test_inline_method_overridden_method_invocation_requires_confirmation() {
    let mut t = setup();
    let source = "package test;\n\nclass A {\n    int f() {\n        return 1;\n    }\n\n    void test() {\n        int x = /*]*/f/*[*/();\n        System.out.println(x);\n    }\n}\n\nclass B extends A {\n    @Override\n    int f() {\n        return 2;\n    }\n}\n";
    let cu = t.t.ws.create_cu(&t.root.clone(), "src", "test", "A.java", source);
    t.assert_command(&cu);
    let edit = t.assert_confirmation(&cu);
    let inlined = t.evaluate(&edit);
    assert!(inlined.contains("int x = /*]*/1;"), "{inlined}");
    assert!(inlined.contains("int f()"), "{inlined}");
    assert!(inlined.contains("class B extends A"), "{inlined}");
}

#[test]
fn test_inline_method_normal_response() {
    let mut t = setup();
    let unit = t.unit("class E { int /*]*/answer/*[*/() { return 7; } int m() { return answer(); } }");
    t.assert_command(&unit);
    let result = t.request(&unit);
    assert_normal_edit(&result);
    assert!(!t.evaluate(&result["edit"]).contains("answer"));
}

#[test]
fn test_unused_method_can_be_inlined() {
    for confirmation in [true, false] {
        let mut t = setup_with(confirmation);
        let unit = t.unit("class E { int /*]*/answer/*[*/() { return 7; } }");
        if confirmation {
            t.assert_command(&unit);
        } else {
            let edit = t.legacy_edit(&unit);
            assert!(!t.evaluate(&edit).contains("answer"));
        }
        let result = t.request(&unit);
        assert_normal_edit(&result);
        assert!(!t.evaluate(&result["edit"]).contains("answer"));
    }
}

#[test]
fn test_inline_method_reference_is_not_offered() {
    let mut t = setup();
    let unit = t.unit("class E { int answer() { return 7; } java.util.function.IntSupplier supplier = this::/*]*/answer/*[*/; }");
    t.assert_not_offered(&unit);
    let result = t.request(&unit);
    assert_failure(&result);
    assert!(result["errorMessage"].as_str().unwrap().contains("selection"), "{result:#}");
}

#[test]
fn test_inline_method_references_in_another_file() {
    let mut t = setup();
    t.t.ws.create_cu(&t.root.clone(), "src", "test", "Consumer.java", "package test; class Consumer { int m() { return new E().answer(); } }");
    let unit = t.unit("public class E { public int /*]*/answer/*[*/() { return 7; } }");
    t.assert_command(&unit);
    assert_normal_edit(&t.request(&unit));
}

#[test]
fn test_unused_native_method_with_fatal_error_is_not_offered() {
    for confirmation in [true, false] {
        let mut t = setup_with(confirmation);
        let unit = t.unit("class E { static native int /*]*/answer/*[*/(); }");
        t.assert_not_offered(&unit);
        let result = t.request(&unit);
        assert_failure(&result);
        assert!(result["errorMessage"].as_str().unwrap().to_lowercase().contains("native"), "{result:#}");
    }
}

#[test]
fn test_fatal_inline_method_failure() {
    for confirmation in [true, false] {
        let mut t = setup_with(confirmation);
        let unit = t.unit("class E { int /*]*/answer/*[*/() { return answer(); } int m() { return answer(); } }");
        t.assert_not_offered(&unit);
        let result = t.request(&unit);
        assert_failure(&result);
        assert!(result["errorMessage"].as_str().unwrap().to_lowercase().contains("recurs"), "{result:#}");
    }
}

#[test]
fn test_non_fatal_inline_method_returns_edit_without_confirmation_support() {
    let mut t = setup_with(false);
    let unit = t.unit("class E { int answer() { return 7; } int m() { int result = /*]*/answer/*[*/(); return result; } } class Child extends E { @Override int answer() { return 8; } }");
    let legacy = t.legacy_edit(&unit);
    let result = t.request(&unit);
    assert_normal_edit(&result);
    let inlined = t.evaluate(&result["edit"]);
    assert!(inlined.contains("int result = /*]*/7;"), "{inlined}");
    assert_eq!(inlined, t.evaluate(&legacy));
}

fn declaration_or_reference(declaration: bool) -> &'static str {
    if declaration {
        "class E { int /*]*/answer/*[*/() { return 7; } int m() { return answer() + answer(); } }"
    } else {
        "class E { int answer() { return 7; } int m() { return /*]*/answer/*[*/() + answer(); } }"
    }
}

#[test]
fn test_inline_method_preserves_legacy_edit() {
    for declaration in [true, false] {
        let mut old = setup_with(false);
        let unit = old.unit(declaration_or_reference(declaration));
        let edit = old.legacy_edit(&unit);
        let legacy = old.evaluate(&edit);
        let mut t = setup();
        let unit = t.unit(declaration_or_reference(declaration));
        t.assert_inlined(&unit, &legacy);
    }
}

#[test]
fn test_legacy_inline_method_code_action() {
    for (resolve, declaration) in [(false, true), (false, false), (true, true), (true, false)] {
        let mut t = InlineTest::with(INLINE_METHOD, OPERATION, false, resolve);
        let unit = t.unit(if declaration {
            "class E { int /*]*/answer/*[*/() { return 7; } int m() { return answer(); } }"
        } else {
            "class E { int answer() { return 7; } int m() { return /*]*/answer/*[*/(); } }"
        });
        let edit = t.legacy_edit(&unit);
        let inlined = t.evaluate(&edit);
        assert!(!inlined.contains("answer();"), "{inlined}");
        assert_eq!(!declaration, inlined.contains("int answer()"), "{inlined}");
    }
}
