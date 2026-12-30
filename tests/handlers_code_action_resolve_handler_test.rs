//! Port of `org.eclipse.jdt.ls.core.internal.handlers.CodeActionResolveHandlerTest`.

mod common;

use common::quickfix::{evaluate_workspace_edit, get_range, get_selection_range, QuickFixTest};
use serde_json::{json, Value};
use std::path::PathBuf;

// IProblem ids.
const LOCAL_VARIABLE_IS_NEVER_USED: i32 = 536870973;
const UNDEFINED_TYPE: i32 = 16777218;
const TYPE_MISMATCH: i32 = 16777233;
const UNDEFINED_CONSTRUCTOR_IN_DEFAULT_CONSTRUCTOR: i32 = 134217868;
const UNDEFINED_METHOD: i32 = 67108964;

/// The upstream mocks `isResolveCodeActionSupported()` (and, for the linked
/// proposal tests, `isWorkspaceSnippetEditSupported()` and
/// `isResourceOperationSupported()`) to true.
fn setup(snippets: bool) -> (QuickFixTest, PathBuf) {
    let mut t = QuickFixTest::new();
    t.ws.capabilities["textDocument"]["codeAction"]["resolveSupport"] = json!({ "properties": ["edit"] });
    t.ws.capabilities["textDocument"]["codeAction"]["dataSupport"] = json!(true);
    if snippets {
        t.ws.capabilities["workspace"]["workspaceEdit"] = json!({ "documentChanges": true, "resourceOperations": ["create", "rename", "delete"] });
        // `ClientPreferences.isWorkspaceSnippetEditSupported` reads the extended client capability.
        t.ws.init_options["extendedClientCapabilities"]["snippetEditSupport"] = json!(true);
    }
    let root = t.ws.new_empty_project(&common::jdtls::test_default_options());
    (t, root)
}

fn diagnostic(code: i32, range: &Value) -> Value {
    json!({ "code": code.to_string(), "range": range, "severity": 1, "message": "Test Diagnostic", "source": "Java" })
}

fn code_actions(t: &mut QuickFixTest, uri: &str, range: Value, diagnostics: Vec<Value>, only: &str) -> Vec<Value> {
    t.ws.open(uri);
    let result = t.ws.request(
        "textDocument/codeAction",
        json!({ "textDocument": { "uri": uri }, "range": range, "context": { "diagnostics": diagnostics, "only": [only] } }),
    );
    result.as_array().expect("code actions").clone()
}

fn find<'a>(actions: &'a [Value], title: &str) -> Option<&'a Value> {
    actions.iter().find(|a| a["title"] == title)
}

/// "Should defer the edit property to the resolveCodeAction request".
fn assert_deferred(actions: &[Value], data: bool) {
    for a in actions {
        assert!(a["edit"].is_null(), "Should defer the edit property to the resolveCodeAction request: {a}");
        // A quick fix that is a command needs no resolve data.
        if data && a["command"].is_null() {
            assert!(!a["data"].is_null(), "Should preserve the data property for the unresolved code action: {a}");
        }
    }
}

fn resolve(t: &mut QuickFixTest, action: &Value) -> Value {
    let resolved = t.ws.request("codeAction/resolve", action.clone());
    assert!(!resolved["edit"].is_null(), "Should resolve the edit property in the resolveCodeAction request: {resolved}");
    resolved
}

#[test]
fn test_resolve_code_action_quick_fixes() {
    let (mut t, root) = setup(false);
    let mut buf = String::new();
    buf.push_str("public class Foo {\n");
    buf.push_str("    void foo() {\n");
    buf.push_str("        String bar = \"astring\";");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    let uri = t.ws.create_cu(&root, "src", "", "Foo.java", &buf);
    let range = get_range(&buf, "bar");
    let actions = code_actions(&mut t, &uri, range.clone(), vec![diagnostic(LOCAL_VARIABLE_IS_NEVER_USED, &range)], "quickfix");
    assert!(!actions.is_empty(), "No quickfix actions were found");
    assert_deferred(&actions, true);

    let unresolved = find(&actions, "Remove 'bar' and all assignments").expect("Should return the quickfix \"Remove 'bar' and all assignments\"");
    let resolved = resolve(&mut t, unresolved);
    let actual = evaluate_workspace_edit(&t.ws, &resolved["edit"]).expect("edit");
    let mut expected = String::new();
    expected.push_str("public class Foo {\n");
    expected.push_str("    void foo() {    }\n");
    expected.push_str("}\n");
    assert_eq!(expected, actual);
}

// See https://github.com/redhat-developer/vscode-java/issues/1992
#[test]
fn test_resolve_code_action_annotation_quick_fixes() {
    let (mut t, _root) = setup(false);
    t.ws.import_projects(&["maven/salut4"]);
    let uri = tower_lsp::lsp_types::Url::from_file_path(t.ws.project_root("foo.bar-salut4").join("src/test/java/org/sample/MyTest.java")).unwrap().to_string();
    let text = t.ws.read(&uri);
    assert!(!text.contains("import org.junit.jupiter.api.Test"));
    let range = json!({ "start": { "line": 3, "character": 5 }, "end": { "line": 3, "character": 5 } });
    let actions = code_actions(&mut t, &uri, range.clone(), vec![diagnostic(UNDEFINED_TYPE, &range)], "quickfix");
    assert!(!actions.is_empty(), "No quickfix actions were found");
    let import_test = find(&actions, "Import 'Test' (org.junit.jupiter.api)").unwrap_or_else(|| panic!("import quick fix; got {:?}", actions.iter().map(|a| a["title"].clone()).collect::<Vec<_>>()));
    assert_eq!(1, import_test["diagnostics"].as_array().map_or(0, Vec::len));
    let resolved = resolve(&mut t, import_test);
    let actual = evaluate_workspace_edit(&t.ws, &resolved["edit"]).expect("edit");
    assert!(actual.contains("import org.junit.jupiter.api.Test"));
}

#[test]
fn test_resolve_code_action_refactors() {
    let (mut t, root) = setup(false);
    let mut buf = String::new();
    buf.push_str("interface I {\n");
    buf.push_str("    void method();\n");
    buf.push_str("}\n");
    buf.push_str("public class E {\n");
    buf.push_str("    public void bar(I i) {}\n");
    buf.push_str("    public void foo() {\n");
    buf.push_str("        bar(new I() {\n");
    buf.push_str("            @Override\n");
    buf.push_str("            /*[*/public void method() {\n");
    buf.push_str("                System.out.println();\n");
    buf.push_str("            }/*]*/\n");
    buf.push_str("        });\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    let uri = t.ws.create_cu(&root, "src", "", "E.java", &buf);
    let range = get_selection_range(&buf);
    let actions = code_actions(&mut t, &uri, range, vec![], "refactor");
    assert!(!actions.is_empty(), "No refactor actions were found");
    assert_deferred(&actions, true);

    let unresolved = find(&actions, "Convert to lambda expression").expect("Should return the refactor action 'Convert to lambda expression'");
    let resolved = resolve(&mut t, unresolved);
    let actual = evaluate_workspace_edit(&t.ws, &resolved["edit"]).expect("edit");
    let mut expected = String::new();
    expected.push_str("interface I {\n");
    expected.push_str("    void method();\n");
    expected.push_str("}\n");
    expected.push_str("public class E {\n");
    expected.push_str("    public void bar(I i) {}\n");
    expected.push_str("    public void foo() {\n");
    expected.push_str("        bar(() -> System.out.println());\n");
    expected.push_str("    }\n");
    expected.push_str("}\n");
    assert_eq!(expected, actual);
}

#[test]
fn test_resolve_code_action_quick_assists() {
    let (mut t, root) = setup(false);
    let mut buf = String::new();
    buf.push_str("public class E {\n");
    buf.push_str("    public  E(int count) {\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    let uri = t.ws.create_cu(&root, "src", "", "E.java", &buf);
    let range = get_range(&buf, "count");
    let actions = code_actions(&mut t, &uri, range, vec![], "quickassist");
    assert!(!actions.is_empty(), "No quickassist actions were found");
    assert_deferred(&actions, true);

    let unresolved = find(&actions, "Assign parameter to new field").expect("Should return the quick assist 'Assign parameter to new field'");
    let resolved = resolve(&mut t, unresolved);
    let actual = evaluate_workspace_edit(&t.ws, &resolved["edit"]).expect("edit");
    let mut expected = String::new();
    expected.push_str("public class E {\n");
    expected.push_str("    private int count;\n");
    expected.push_str("\n");
    expected.push_str("    public  E(int count) {\n");
    expected.push_str("        this.count = count;\n");
    expected.push_str("    }\n");
    expected.push_str("}\n");
    assert_eq!(expected, actual);
}

#[test]
fn test_assign_all_params_to_fields() {
    let (mut t, root) = setup(false);
    let mut buf = String::new();
    buf.push_str("public class App {\n");
    buf.push_str("    private String s;\n");
    buf.push_str("\n");
    buf.push_str("    public App(String s, String s3, String s2) {\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    let uri = t.ws.create_cu(&root, "src", "", "App.java", &buf);
    let range = get_range(&buf, "s3");
    let actions = code_actions(&mut t, &uri, range, vec![], "quickassist");
    assert!(!actions.is_empty(), "No quickassist actions were found");

    let unresolved = find(&actions, "Assign all parameters to new fields").expect("Should return the quick assist 'Assign all parameters to new fields'");
    let resolved = resolve(&mut t, unresolved);
    let actual = evaluate_workspace_edit(&t.ws, &resolved["edit"]).expect("edit");
    let mut expected = String::new();
    expected.push_str("public class App {\n");
    expected.push_str("    private String s;\n");
    expected.push_str("    private String s4;\n");
    expected.push_str("    private String s3;\n");
    expected.push_str("    private String s2;\n");
    expected.push_str("\n");
    expected.push_str("    public App(String s, String s3, String s2) {\n");
    expected.push_str("        s4 = s;\n");
    expected.push_str("        this.s3 = s3;\n");
    expected.push_str("        this.s2 = s2;\n");
    expected.push_str("    }\n");
    expected.push_str("}\n");
    assert_eq!(expected, actual);
}

#[test]
fn test_resolve_code_action_source_actions() {
    let (mut t, root) = setup(false);
    let mut buf = String::new();
    buf.push_str("public class E {\n");
    buf.push_str("    private void hello() {\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    let uri = t.ws.create_cu(&root, "src", "", "E.java", &buf);
    let range = get_range(&buf, "hello");
    let actions = code_actions(&mut t, &uri, range, vec![], "source");
    assert!(!actions.is_empty(), "No source actions were found");
    assert_deferred(&actions, false);

    let unresolved = find(&actions, "Generate toString()").expect("Should return the quick assist 'Generate toString()'");
    assert!(!unresolved["data"].is_null(), "Should preserve the data property for the unresolved code action");
    let resolved = resolve(&mut t, unresolved);
    let actual = evaluate_workspace_edit(&t.ws, &resolved["edit"]).expect("edit");
    let mut expected = String::new();
    expected.push_str("public class E {\n");
    expected.push_str("    private void hello() {\n");
    expected.push_str("    }\n");
    expected.push_str("\n");
    expected.push_str("    /** (non-Javadoc)\n");
    expected.push_str("     * @see java.lang.Object#toString()\n");
    expected.push_str("     */\n");
    expected.push_str("    @Override\n");
    expected.push_str("    public String toString() {\n");
    expected.push_str("        return \"E []\";\n");
    expected.push_str("    }\n");
    expected.push_str("}\n");
    assert_eq!(expected, actual);
}

/// The first edit of the first document change of a resolved action.
fn first_snippet(resolved: &Value) -> String {
    let edit = &resolved["edit"]["documentChanges"][0]["edits"][0];
    edit["snippet"]["value"].as_str().unwrap_or_else(|| panic!("expected a SnippetTextEdit: {edit}")).to_owned()
}

#[test]
fn test_resolve_code_action_linked_proposals() {
    let (mut t, root) = setup(true);
    let mut buf = String::new();
    buf.push_str("import java.util.HashMap;\n");
    buf.push_str("import java.util.List;\n");
    buf.push_str("public class E {\n");
    buf.push_str("    private void hello() {\n");
    buf.push_str("        List<String> test = new HashMap();\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    let uri = t.ws.create_cu(&root, "src", "", "E.java", &buf);
    let range = get_range(&buf, "new HashMap()");
    let actions = code_actions(&mut t, &uri, range.clone(), vec![diagnostic(TYPE_MISMATCH, &range)], "quickfix");
    assert!(!actions.is_empty(), "No quickfix actions were found");
    assert_deferred(&actions, true);

    let unresolved = find(&actions, "Change type of 'test' to 'HashMap'").expect("Should return the quickfix \"Change type of 'test' to 'HashMap'\"");
    let resolved = resolve(&mut t, unresolved);
    assert_eq!("${1|HashMap,Map,Cloneable,Serializable,AbstractMap,Object|}", first_snippet(&resolved));
}

// https://github.com/redhat-developer/vscode-java/issues/3905
#[test]
fn test_gh3905() {
    let (mut t, root) = setup(true);
    let mut buf = String::new();
    buf.push_str("public class E {\n");
    buf.push_str("    public class SuperType {\n");
    buf.push_str("        public SuperType(String name) {}\n");
    buf.push_str("    }\n");
    buf.push_str("    public class SubType extends SuperType {\n");
    buf.push_str("    }\n");
    buf.push_str("}");
    let uri = t.ws.create_cu(&root, "src", "", "E.java", &buf);
    let range = get_range(&buf, "SubType");
    let actions = code_actions(&mut t, &uri, range.clone(), vec![diagnostic(UNDEFINED_CONSTRUCTOR_IN_DEFAULT_CONSTRUCTOR, &range)], "quickfix");
    assert!(!actions.is_empty(), "No quickfix actions were found");
    assert_deferred(&actions, true);

    let unresolved = find(&actions, "Add constructor 'SubType(String)'").expect("Should return the quickfix \"Add constructor 'SubType(String)'\"");
    let resolved = resolve(&mut t, unresolved);
    assert_eq!("\n\n        public SubType(${1:String} ${2:name}) {\n            super(name);\n            //TODO Auto-generated constructor stub\n        }", first_snippet(&resolved));
}

fn create_method(validate_all_open_buffers_on_changes: bool) {
    let (mut t, root) = setup(true);
    t.ws.settings["java"]["validateAllOpenBuffersOnChanges"] = json!(validate_all_open_buffers_on_changes);
    let content = "package test1;\nimport java.util.HashMap;\nimport java.util.Map;\n\npublic class E {\n\tprivate Test test = new Test();\n\tprivate void get() {\n\t\tMap<String,String> user = new HashMap<>();\n\t\tthis.test.create(user);\n\t}\n\tclass Test {\n\n\t}\n}\n";
    let uri = t.ws.create_cu(&root, "src", "test1", "E.java", content);
    let range = get_range(content, "create");
    let actions = code_actions(&mut t, &uri, range.clone(), vec![diagnostic(UNDEFINED_METHOD, &range)], "quickfix");
    assert!(!actions.is_empty(), "No quickfix actions were found");
    assert_deferred(&actions, true);

    let unresolved = find(&actions, "Create method 'create(Map<String, String>)' in type 'Test'").expect("Should return the quickfix \"Create method 'create(Map<String, String>)' in type 'Test'\"");
    let resolved = resolve(&mut t, unresolved);
    let snippet = first_snippet(&resolved);
    assert!(snippet.contains("${1:create}(${4|Map<String\\,String>|}"), "{snippet}");
}

// https://github.com/redhat-developer/vscode-java/issues/4138
#[test]
fn test_create_method() {
    create_method(true);
}

// https://github.com/redhat-developer/vscode-java/issues/4320
#[test]
fn test_create_method_no_buffer_validation() {
    create_method(false);
}
