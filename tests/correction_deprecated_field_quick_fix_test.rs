//! Port of `org.eclipse.jdt.ls.core.internal.correction.DeprecatedFieldQuickFixTest`.

mod common;

use common::jdtls::test_default_options;
use common::quickfix::{get_range, Expected, QuickFixTest};
use serde_json::json;

/// `FixMessages.ReplaceDeprecatedField_msg`.
const REPLACE_DEPRECATED_FIELD_MSG: &str = "Replace deprecated field";

fn setup() -> (QuickFixTest, std::path::PathBuf) {
    let mut t = QuickFixTest::new();
    let mut options = test_default_options();
    options.insert("org.eclipse.jdt.core.compiler.problem.deprecation".into(), "warning".into());
    let root = t.ws.new_empty_project(&options);
    (t, root)
}

const STR2: &str = "package test2;\n\npublic interface K {\n    String field1 = \"abc\";\n    String field2 = \"def\";\n}\n";

const STR1: &str = "package test1;\n\nimport test2.K;\n\npublic interface B {\n    /**\n     * @deprecated use {@link K#field2} instead\n     */\n    @Deprecated\n    String field = \"blah\";\n}\n";

#[test]
fn test_replace_deprecated_field_external_interface_static_access() {
    let (mut t, root) = setup();
    t.ws.create_cu(&root, "src", "test2", "K.java", STR2);
    t.ws.create_cu(&root, "src", "test1", "B.java", STR1);

    let str = "package test1;\n\nclass E {\n    public void foo() {\n        String x = B.field;\n        System.out.println(x);\n    }\n}\n";
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", str);

    let expected = "package test1;\n\nimport test2.K;\n\nclass E {\n    public void foo() {\n        String x = K.field2;\n        System.out.println(x);\n    }\n}\n";

    let selection = get_range(&t.ws.read(&cu), "B.field");
    let e = Expected::new(REPLACE_DEPRECATED_FIELD_MSG, expected);
    t.assert_code_actions_range(&cu, selection, &[e]);
}

#[test]
fn test_replace_deprecated_field_external_interface_inner_class_access() {
    let (mut t, root) = setup();
    t.ws.create_cu(&root, "src", "test2", "K.java", STR2);
    t.ws.create_cu(&root, "src", "test1", "B.java", STR1);

    let str = "package test1;\n\nclass E {\n    private class Z implements B {\n    }\n\n    public void foo() {\n        String x = new Z().field;\n        System.out.println(x);\n    }\n}\n";
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", str);

    let expected = "package test1;\n\nimport test2.K;\n\nclass E {\n    private class Z implements B {\n    }\n\n    public void foo() {\n        String x = K.field2;\n        System.out.println(x);\n    }\n}\n";

    let selection = get_range(&t.ws.read(&cu), "new Z().field");
    let e = Expected::new(REPLACE_DEPRECATED_FIELD_MSG, expected);
    t.assert_code_actions_range(&cu, selection, &[e]);
}

#[test]
fn test_replace_deprecated_field_selection_length_one() {
    let (mut t, root) = setup();
    t.ws.create_cu(&root, "src", "test2", "K.java", STR2);
    t.ws.create_cu(&root, "src", "test1", "B.java", STR1);

    let str = "package test1;\n\nclass E {\n    public void foo() {\n        String x = B.field;\n        System.out.println(x);\n    }\n}\n";
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", str);

    let start = get_range(&t.ws.read(&cu), "field")["start"].clone();
    let line = start["line"].as_u64().unwrap();
    let ch = start["character"].as_u64().unwrap();
    let selection = json!({
        "start": { "line": line, "character": ch + 1 },
        "end": { "line": line, "character": ch + 2 }
    });

    let expected = "package test1;\n\nimport test2.K;\n\nclass E {\n    public void foo() {\n        String x = K.field2;\n        System.out.println(x);\n    }\n}\n";
    let e = Expected::new(REPLACE_DEPRECATED_FIELD_MSG, expected);
    t.assert_code_actions_range(&cu, selection, &[e]);
}
