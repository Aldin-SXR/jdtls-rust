//! Port of `org.eclipse.jdt.ls.core.internal.correction.DeprecatedMethodQuickFixTest`.

mod common;

use common::jdtls::test_default_options;
use common::quickfix::{get_range, Expected, QuickFixTest};
use serde_json::json;

/// `FixMessages.InlineDeprecatedMethod_msg`.
const INLINE_DEPRECATED_METHOD_MSG: &str = "Replace with inlined method";

fn setup() -> (QuickFixTest, std::path::PathBuf) {
    let mut t = QuickFixTest::new();
    let mut options = test_default_options();
    options.insert("org.eclipse.jdt.core.compiler.problem.deprecation".into(), "warning".into());
    let root = t.ws.new_empty_project(&options);
    (t, root)
}

/// `createDeprecatedMethodTestUnits`.
fn create_deprecated_method_test_units(t: &mut QuickFixTest, root: &std::path::Path) -> String {
    let str2 = "package test;\n\npublic class K {\n    public static void newMethod() {\n        System.out.println(\"Calling newMethod()\");\n    }\n}\n";
    t.ws.create_cu(root, "src", "test", "K.java", str2);

    let str1 = "package test;\n\npublic class B {\n\n    /**\n     * @deprecated use {@link K#newMethod()} instead\n     */\n    @Deprecated\n    public static void deprecatedMethod() {\n        K.newMethod();\n    }\n}\n";
    t.ws.create_cu(root, "src", "test", "B.java", str1);

    let str = "package test;\n\npublic class E {\n\n    public void test() {\n        B.deprecatedMethod();\n    }\n}\n";
    t.ws.create_cu(root, "src", "test", "E.java", str)
}

#[test]
fn test_selection_on_method() {
    let (mut t, root) = setup();
    let cu = create_deprecated_method_test_units(&mut t, &root);
    let expected = "package test;\n\npublic class E {\n\n    public void test() {\n        K.newMethod();\n    }\n}\n";
    let selection = get_range(&t.ws.read(&cu), "deprecatedMethod");
    let e = Expected::new(INLINE_DEPRECATED_METHOD_MSG, expected);
    t.assert_code_actions_range(&cu, selection, &[e]);
}

#[test]
fn test_caret_inside_method() {
    let (mut t, root) = setup();
    let cu = create_deprecated_method_test_units(&mut t, &root);
    let start = get_range(&t.ws.read(&cu), "deprecatedMethod")["start"].clone();
    let line = start["line"].as_u64().unwrap();
    let ch = start["character"].as_u64().unwrap();
    let selection = json!({
        "start": { "line": line, "character": ch + 1 },
        "end": { "line": line, "character": ch + 1 }
    });

    let expected = "package test;\n\npublic class E {\n\n    public void test() {\n        K.newMethod();\n    }\n}\n";
    let e = Expected::new(INLINE_DEPRECATED_METHOD_MSG, expected);
    t.assert_code_actions_range(&cu, selection, &[e]);
}
