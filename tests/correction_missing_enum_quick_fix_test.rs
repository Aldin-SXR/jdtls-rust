//! Port of `org.eclipse.jdt.ls.core.internal.correction.MissingEnumQuickFixTest`.

mod common;

use common::quickfix::{get_title, QuickFixTest};
use serde_json::Value;

fn setup() -> (QuickFixTest, std::path::PathBuf) {
    let mut t = QuickFixTest::new();
    let root = t.ws.new_empty_project(&common::jdtls::test_default_options());
    t.set_ignored_kind(&["refactor.*", "source.overrideMethods", "source.generate.toString", "source.generate.constructors", "source.generate.finalModifiers", "refactor.extract.field", "refactor.extract.variable", "refactor.introduce.parameter", "refactor.extract.function", "refactor.inline"]);
    (t, root)
}

/// The first edit of the first changed document (`getTextEdit(codeAction)`).
fn text_edit(action: &Value) -> Value {
    let changes = action["edit"]["changes"].as_object().expect("changes");
    let (_, edits) = changes.iter().next().expect("one document");
    edits[0].clone()
}

fn range() -> Value {
    serde_json::json!({ "start": { "line": 5, "character": 16 }, "end": { "line": 5, "character": 17 } })
}

#[test]
fn test_missing_enum_constant() {
    let (mut t, root) = setup();
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("public class E {\n");
    buf.push_str("   public enum Numbers { One, Two};\n");
    buf.push_str("    public void testing() {\n");
    buf.push_str("        Numbers n = Numbers.One;\n");
    buf.push_str("        switch (n) {\n");
    buf.push_str("        case Two:\n");
    buf.push_str("            return;\n");
    buf.push_str("        }\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", &buf);
    t.set_ignored_commands(&["Generate Constructors...", "Generate Constructors"]);
    let actions = t.evaluate_code_actions_range(&cu, range());
    assert_eq!(4, actions.len(), "{:?}", actions.iter().map(get_title).collect::<Vec<_>>());
    assert_eq!("quickfix", actions[0]["kind"]);
    assert_eq!("Add 'default' case", get_title(&actions[0]));
    assert_eq!("\n        default:\n            break;", text_edit(&actions[0])["newText"]);
    assert_eq!("quickfix", actions[1]["kind"]);
    assert_eq!("Add missing case statements", get_title(&actions[1]));
    assert_eq!("\n        case One:\n            break;\n        default:\n            break;", text_edit(&actions[1])["newText"]);
    assert_eq!("quickfix", actions[2]["kind"]);
    assert_eq!("Add @SuppressWarnings 'incomplete-switch' to 'testing()'", get_title(&actions[2]));
}

#[test]
fn test_missing_enum_constant_despite_default() {
    let (mut t, root) = setup();
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("public class E {\n");
    buf.push_str("   public enum Numbers { One, Two};\n");
    buf.push_str("    public void testing() {\n");
    buf.push_str("        Numbers n = Numbers.One;\n");
    buf.push_str("        switch (n) {\n");
    buf.push_str("        case Two:\n");
    buf.push_str("            return;\n");
    buf.push_str("        default:\n");
    buf.push_str("            break;\n");
    buf.push_str("        }\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", &buf);
    t.set_ignored_commands(&["Generate Constructors...", "Generate Constructors"]);
    let actions = t.evaluate_code_actions_range(&cu, range());
    assert_eq!(1, actions.len(), "{:?}", actions.iter().map(get_title).collect::<Vec<_>>());
    t.ws.set_project_option(&root, "org.eclipse.jdt.core.compiler.problem.missingEnumCaseDespiteDefault", "enabled");
    let actions = t.evaluate_code_actions_range(&cu, range());
    assert_eq!(4, actions.len(), "{:?}", actions.iter().map(get_title).collect::<Vec<_>>());
    assert_eq!("quickfix", actions[0]["kind"]);
    assert_eq!("Add missing case statements", get_title(&actions[0]));
    assert_eq!("\n        case One:", text_edit(&actions[0])["newText"]);
    assert_eq!("quickfix", actions[1]["kind"]);
    assert_eq!("Insert '//$CASES-OMITTED$'", get_title(&actions[1]));
    assert_eq!("            //$CASES-OMITTED$\n        ", text_edit(&actions[1])["newText"]);
    assert_eq!("quickfix", actions[2]["kind"]);
    assert_eq!("Add @SuppressWarnings 'incomplete-switch' to 'testing()'", get_title(&actions[2]));
}
