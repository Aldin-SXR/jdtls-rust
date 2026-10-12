//! Port of `org.eclipse.jdt.ls.core.internal.correction.ShowAllQuickFixTest`.

mod common;

use common::jdtls::{range, test_default_options};
use common::quickfix::{get_title, QuickFixTest};
use serde_json::{json, Value};

fn setup() -> (QuickFixTest, std::path::PathBuf) {
    let mut t = QuickFixTest::new();
    let mut options = test_default_options();
    options.insert("org.eclipse.jdt.core.compiler.problem.unusedPrivateMember".into(), "error".into());
    options.insert("org.eclipse.jdt.core.compiler.problem.deadCode".into(), "warning".into());
    let root = t.ws.new_empty_project(&options);
    // preferenceManager.getPreferences().setJavaQuickFixShowAt("problem")
    t.ws.settings = json!({ "java": { "codeGeneration": { "generateComments": true }, "quickfix": { "showAt": "problem" } } });
    (t, root)
}

/// `preferenceManager.getPreferences().setJavaQuickFixShowAt(value)`.
fn set_show_at(t: &mut QuickFixTest, value: &str) {
    t.ws.settings["java"]["quickfix"]["showAt"] = json!(value);
    if t.ws.client_started() {
        let settings = t.ws.settings.clone();
        t.ws.update_settings(settings);
    }
}

/// `getDiagnostics(cu, astRoot, line)`: the unit's diagnostics that start on
/// the 1-based source `line`.
fn get_diagnostics(t: &mut QuickFixTest, uri: &str, line: u64) -> Vec<Value> {
    t.diagnostics(uri).into_iter().filter(|d| d["range"]["start"]["line"].as_u64() == Some(line - 1)).collect()
}

/// `new CodeActionHandler(preferenceManager).getCodeActionCommands(params, monitor)`
/// with `context.setOnly(QuickFix)`.
fn code_actions(t: &mut QuickFixTest, uri: &str, range: Value, diagnostics: &[Value]) -> Vec<Value> {
    let params = json!({
        "textDocument": { "uri": uri },
        "range": range,
        "context": { "diagnostics": diagnostics, "only": ["quickfix"] }
    });
    t.ws.request("textDocument/codeAction", params).as_array().cloned().unwrap_or_default()
}

#[test]
fn test_handled_problems() {
    let (mut t, root) = setup();
    set_show_at(&mut t, "line");
    let buf = "package test1;\nimport java.util.List;\npublic class F implements List {\n}\n";
    let cu = t.ws.create_cu(&root, "src", "test1", "F.java", buf);
    let diagnostics = get_diagnostics(&mut t, &cu, 3);
    let code_actions = code_actions(&mut t, &cu, range(2, 13, 2, 16), &diagnostics);
    assert_eq!(1, code_actions.len(), "{:?}", code_actions.iter().map(get_title).collect::<Vec<_>>());
}

#[test]
fn test_show_at() {
    let (mut t, root) = setup();
    let buf = "package test1;\nimport java.math.BigDecimal;\npublic class F {\n    private int i; private BigDecimal b;private void test() {}\n    public static void main(String[] args) {\n        System.out.println(greeting());\n    }\n}\n";
    let cu = t.ws.create_cu(&root, "src", "test1", "F.java", buf);
    // cu.becomeWorkingCopy(null)
    t.diagnostics(&cu);

    let mut code_actions_list = code_actions(&mut t, &cu, range(3, 9, 3, 9), &[]);
    assert_eq!(0, code_actions_list.len());
    code_actions_list = code_actions(&mut t, &cu, range(3, 4, 3, 40), &[]);
    assert_eq!(0, code_actions_list.len());
    code_actions_list = code_actions(&mut t, &cu, range(5, 1, 5, 1), &[]);
    assert_eq!(0, code_actions_list.len());

    set_show_at(&mut t, "line");
    let diagnostics = get_diagnostics(&mut t, &cu, 4);
    code_actions_list = code_actions(&mut t, &cu, range(3, 9, 3, 9), &diagnostics);
    assert_eq!(2, code_actions_list.len(), "{:?}", code_actions_list.iter().map(get_title).collect::<Vec<_>>());
    code_actions_list = code_actions(&mut t, &cu, range(3, 4, 3, 40), &diagnostics);
    assert_eq!(2, code_actions_list.len(), "{:?}", code_actions_list.iter().map(get_title).collect::<Vec<_>>());
    let diagnostics = get_diagnostics(&mut t, &cu, 6);
    code_actions_list = code_actions(&mut t, &cu, range(5, 1, 5, 1), &diagnostics);
    assert_eq!(1, code_actions_list.len(), "{:?}", code_actions_list.iter().map(get_title).collect::<Vec<_>>());
    let greeting = &code_actions_list[0];
    assert!(greeting.is_object());
    assert_eq!("Create method 'greeting()'", greeting["title"].as_str().unwrap());
}

// https://github.com/redhat-developer/vscode-java/issues/2236
#[test]
fn test_duplicate_quick_fix() {
    let (mut t, root) = setup();
    t.ws.use_upstream_test_jdk("TestProject");
    let buf = "package test1;\npublic class F {\n    List list = List.of();\n}\n";
    let cu = t.ws.create_cu(&root, "src", "test1", "F.java", buf);
    // cu.becomeWorkingCopy(null)
    set_show_at(&mut t, "line");
    let diagnostics = get_diagnostics(&mut t, &cu, 3);
    let code_actions_list = code_actions(&mut t, &cu, range(2, 6, 2, 6), &diagnostics);
    let titles: Vec<String> = code_actions_list.iter().map(get_title).collect();
    assert_eq!(6, code_actions_list.len(), "{titles:?}");
    assert_eq!("Import 'List' (java.util)", titles[0]);
    assert_ne!("Import 'List' (java.util)", titles[1]);
}

// https://github.com/redhat-developer/vscode-java/issues/2339
#[test]
fn test_duplicate_quick_fix2() {
    let (mut t, root) = setup();
    let buf = "package test1;\nimport java.util.List;\npublic class Foo {\n    public void foo(List<Integer> list) {\n        for (element: list) {        }\n    }\n}\n";
    let cu = t.ws.create_cu(&root, "src", "test1", "Foo.java", buf);
    // cu.becomeWorkingCopy(null)
    set_show_at(&mut t, "line");
    let diagnostics = get_diagnostics(&mut t, &cu, 5);
    let code_actions_list = code_actions(&mut t, &cu, range(4, 13, 4, 20), &diagnostics);
    let target = "Create loop variable 'element'";
    let count = code_actions_list.iter().filter(|a| get_title(a) == target).count();
    assert_eq!(1, count, "{:?}", code_actions_list.iter().map(get_title).collect::<Vec<_>>());
}
