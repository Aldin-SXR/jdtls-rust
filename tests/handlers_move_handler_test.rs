//! Port of `org.eclipse.jdt.ls.core.internal.handlers.MoveHandlerTest`.
//!
//! Upstream calls `MoveHandler.getMoveDestinations` / `MoveHandler.move`
//! directly; here they go through the `java/getMoveDestinations` and
//! `java/move` requests (`JDTLanguageServer`), which run the same handler.

mod common;
use common::jdtls::{apply_edits, test_default_options, Workspace};
use serde_json::{json, Value};
use std::path::PathBuf;
use tower_lsp::lsp_types::Url;

struct Fixture {
    ws: Workspace,
    project: PathBuf,
}

/// `setup()`: an empty project with a resource-operation capable client.
///
/// Upstream `newEmptyProject()` sets no project options, so the code
/// generation settings keep the JavaCore default of tabs (and the mocked
/// `PreferenceManager` never pushes the `java.format.insertSpaces` default).
fn setup() -> Fixture {
    let mut ws = Workspace::new();
    ws.settings["java"]["format"] = json!({ "insertSpaces": false });
    let mut options = test_default_options();
    options.insert("org.eclipse.jdt.core.formatter.tabulation.char".into(), "tab".into());
    let project = ws.new_empty_project(&options);
    Fixture { ws, project }
}

/// `sourceFolder.createPackageFragment(name, false, null)` (the directory only).
fn create_package(project: &PathBuf, name: &str) -> String {
    let mut dir = project.join("src");
    for seg in name.split('.').filter(|s| !s.is_empty()) {
        dir.push(seg);
    }
    std::fs::create_dir_all(&dir).unwrap();
    Url::from_file_path(&dir).unwrap().to_string()
}

/// `JDTUtils.toRange(unit, start, length)`.
fn to_range(source: &str, start: usize, length: usize) -> Value {
    let position = |offset: usize| {
        let before = &source[..offset];
        let line = before.matches('\n').count();
        let line_start = before.rfind('\n').map_or(0, |i| i + 1);
        let character: usize = before[line_start..].chars().map(char::len_utf16).sum();
        json!({ "line": line, "character": character })
    };
    json!({ "start": position(start), "end": position(start + length) })
}

/// `CodeActionUtil.constructCodeActionParams(unit, search)`.
fn construct_code_action_params(ws: &Workspace, uri: &str, search: &str) -> Value {
    let source = ws.read(uri);
    let start = source.rfind(search).unwrap();
    json!({
        "textDocument": { "uri": uri },
        "range": to_range(&source, start, search.len()),
        "context": { "diagnostics": [] }
    })
}

fn get_move_destinations(ws: &mut Workspace, params: Value) -> Value {
    ws.request("java/getMoveDestinations", params)
}

fn mv(ws: &mut Workspace, params: Value) -> Value {
    ws.request("java/move", params)
}

fn document_changes(refactor_edit: &Value) -> &Vec<Value> {
    assert!(!refactor_edit.is_null());
    assert!(!refactor_edit["edit"].is_null(), "{refactor_edit:#}");
    refactor_edit["edit"]["documentChanges"].as_array().unwrap()
}

/// `chg.getLeft()`: the `TextDocumentEdit`.
fn left(change: &Value) -> &Value {
    assert!(change.get("textDocument").is_some(), "expected a TextDocumentEdit, got {change:#}");
    change
}

/// `chg.getRight()`: the `ResourceOperation`.
fn right(change: &Value) -> &Value {
    assert!(change.get("kind").is_some(), "expected a ResourceOperation, got {change:#}");
    change
}

fn edits_of(change: &Value) -> Vec<Value> {
    left(change)["edits"].as_array().unwrap().clone()
}

#[test]
fn test_get_package_destinations() {
    let Fixture { mut ws, project } = setup();
    create_package(&project, "jdtls.test1");
    let unit = ws.create_cu(
        &project,
        "src",
        "jdtls.test1",
        "A.java",
        "package jdtls.test1;\r\n\r\npublic class A {\r\n}",
    );
    let response = get_move_destinations(
        &mut ws,
        json!({ "moveKind": "moveResource", "sourceUris": [unit], "updateReferences": true }),
    );
    assert!(!response.is_null());
    let destinations = response["destinations"].as_array().expect("destinations");
    assert_eq!(3, destinations.len(), "{response:#}");
    assert_eq!(json!(true), destinations[0]["isDefaultPackage"]);
    assert_eq!("jdtls", destinations[1]["displayName"]);
    assert_eq!("jdtls.test1", destinations[2]["displayName"]);
    assert_eq!(json!(true), destinations[2]["isParentOfSelectedFile"]);
}

#[test]
fn test_get_instance_method_destinations() {
    let Fixture { mut ws, project } = setup();
    ws.create_cu(
        &project,
        "src",
        "test1",
        "Second.java",
        "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n}",
    );
    ws.create_cu(
        &project,
        "src",
        "test1",
        "Third.java",
        "package test1;\n\npublic class Third {\n    public void bar() {\n    }\n}",
    );
    let cu = ws.create_cu(
        &project,
        "src",
        "test1",
        "E.java",
        "package test1;\n\npublic class E {\n    Second s;\n    String name;\n    int id;\n    public void print(Third t) {\n        s.foo();\n        t.bar();\n    }\n}",
    );
    // isMoveRefactoringSupported
    ws.init_options["extendedClientCapabilities"]["moveRefactoringSupport"] = json!(true);

    let params = construct_code_action_params(&ws, &cu, "s.foo");
    let response = get_move_destinations(
        &mut ws,
        json!({ "moveKind": "moveInstanceMethod", "sourceUris": [cu], "params": params, "updateReferences": true }),
    );
    assert!(!response.is_null());
    assert!(response["errorMessage"].is_null(), "{response:#}");
    let destinations = response["destinations"].as_array().expect("destinations");
    assert_eq!(2, destinations.len());
    assert_eq!("t", destinations[0]["name"]);
    assert_eq!(json!(false), destinations[0]["isField"]);
    assert_eq!("Third", destinations[0]["type"]);
    assert_eq!("s", destinations[1]["name"]);
    assert_eq!(json!(true), destinations[1]["isField"]);
    assert_eq!("Second", destinations[1]["type"]);
}

#[test]
fn test_move_file() {
    let Fixture { mut ws, project } = setup();
    create_package(&project, "jdtls.test1");
    let source_a = "package jdtls.test1;\r\nimport jdtls.test2.B;\r\n\r\npublic class A {\r\n\tprivate B b = new B();\r\n}";
    let unit_a = ws.create_cu(&project, "src", "jdtls.test1", "A.java", source_a);
    create_package(&project, "jdtls.test2");
    let source_b = "package jdtls.test2;\r\n\r\npublic class B {\r\n}";
    let unit_b = ws.create_cu(&project, "src", "jdtls.test2", "B.java", source_b);
    let package_uri = create_package(&project, "jdtls.test3");

    let refactor_edit = mv(
        &mut ws,
        json!({ "moveKind": "moveResource", "sourceUris": [unit_b], "destination": package_uri, "updateReferences": true }),
    );
    let changes = document_changes(&refactor_edit);
    assert_eq!(3, changes.len(), "{refactor_edit:#}");

    let expected = "package jdtls.test1;\r\nimport jdtls.test3.B;\r\n\r\npublic class A {\r\n\tprivate B b = new B();\r\n}";
    assert_eq!(expected, apply_edits(source_a, &edits_of(&changes[0])));
    assert_eq!(unit_a, left(&changes[0])["textDocument"]["uri"]);

    let expected = "package jdtls.test3;\r\n\r\npublic class B {\r\n}";
    assert_eq!(expected, apply_edits(source_b, &edits_of(&changes[1])));

    let rename_file = right(&changes[2]);
    assert_eq!("rename", rename_file["kind"]);
    assert_eq!(unit_b, rename_file["oldUri"]);
    assert_eq!(unit_b.replace("test2", "test3"), rename_file["newUri"].as_str().unwrap());
}

#[test]
fn test_move_multi_files() {
    let Fixture { mut ws, project } = setup();
    create_package(&project, "jdtls.test1");
    let source_a = "package jdtls.test1;\r\n\r\npublic class A {\r\n\tprivate B b = new B();\r\n}";
    let unit_a = ws.create_cu(&project, "src", "jdtls.test1", "A.java", source_a);
    let source_b = "package jdtls.test1;\r\n\r\npublic class B {\r\n}";
    let unit_b = ws.create_cu(&project, "src", "jdtls.test1", "B.java", source_b);
    create_package(&project, "jdtls.test2");
    let package_uri = create_package(&project, "jdtls.test2");

    let refactor_edit = mv(
        &mut ws,
        json!({ "moveKind": "moveResource", "sourceUris": [unit_a, unit_b], "destination": package_uri, "updateReferences": true }),
    );
    let changes = document_changes(&refactor_edit);
    assert_eq!(4, changes.len(), "{refactor_edit:#}");

    let text_edit = |name: &str| -> Value {
        changes
            .iter()
            .find(|chg| {
                chg.get("textDocument").is_some() && chg["textDocument"]["uri"].as_str().unwrap().ends_with(name)
            })
            .cloned()
            .unwrap()
    };
    let rename = |name: &str| -> Value {
        changes
            .iter()
            .find(|chg| chg.get("kind").is_some() && chg["oldUri"].as_str().unwrap().ends_with(name))
            .cloned()
            .unwrap()
    };

    let expected = "package jdtls.test2;\r\n\r\npublic class B {\r\n}";
    assert_eq!(expected, apply_edits(source_b, &edits_of(&text_edit("B.java"))));
    let rename_file_b = rename("B.java");
    assert_eq!(unit_b, rename_file_b["oldUri"]);
    assert_eq!(unit_b.replace("test1", "test2"), rename_file_b["newUri"].as_str().unwrap());

    let expected = "package jdtls.test2;\r\n\r\npublic class A {\r\n\tprivate B b = new B();\r\n}";
    assert_eq!(expected, apply_edits(source_a, &edits_of(&text_edit("A.java"))));
    let rename_file_a = rename("A.java");
    assert_eq!(unit_a, rename_file_a["oldUri"]);
    assert_eq!(unit_a.replace("test1", "test2"), rename_file_a["newUri"].as_str().unwrap());
}

#[test]
fn test_move_instance_method() {
    let Fixture { mut ws, project } = setup();
    let source_second = "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n}";
    ws.create_cu(&project, "src", "test1", "Second.java", source_second);
    ws.create_cu(
        &project,
        "src",
        "test1",
        "Third.java",
        "package test1;\n\npublic class Third {\n    public void bar() {\n    }\n}",
    );
    let source_e = "package test1;\n\npublic class E {\n    Second s;\n    String name;\n    int id;\n    public void print(Third t) {\n        System.out.println(name);\n        s.foo();\n        t.bar();\n    }\n\n    public void log(Third t) {\n        print(t);\n    }\n}";
    let cu = ws.create_cu(&project, "src", "test1", "E.java", source_e);

    let params = construct_code_action_params(&ws, &cu, "s.foo");
    let response = get_move_destinations(
        &mut ws,
        json!({ "moveKind": "moveInstanceMethod", "sourceUris": [cu], "params": params, "updateReferences": true }),
    );
    assert!(!response.is_null());
    assert!(response["errorMessage"].is_null(), "{response:#}");
    let destinations = response["destinations"].as_array().expect("destinations");
    assert_eq!(2, destinations.len());

    let refactor_edit = mv(
        &mut ws,
        json!({ "moveKind": "moveInstanceMethod", "params": params, "destination": destinations[1], "updateReferences": true }),
    );
    let changes = document_changes(&refactor_edit);
    assert_eq!(2, changes.len(), "{refactor_edit:#}");

    let expected = "package test1;\n\npublic class E {\n    Second s;\n    String name;\n    int id;\n    public void log(Third t) {\n        s.print(this, t);\n    }\n}";
    assert_eq!(expected, apply_edits(source_e, &edits_of(&changes[0])));

    let expected = "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n\n\tpublic void print(E e, Third t) {\n\t    System.out.println(e.name);\n\t    foo();\n\t    t.bar();\n\t}\n}";
    assert_eq!(expected, apply_edits(source_second, &edits_of(&changes[1])));
}

#[test]
fn test_move_static_method() {
    let Fixture { mut ws, project } = setup();
    let source_e = "package test1;\n\npublic class E {\n    public static void foo() {\n        /*[*//*]*/\n    }\n\n    public void bar() {\n        foo();\n    }\n}";
    let cu = ws.create_cu(&project, "src", "test1", "E.java", source_e);
    let source_foo = "package test1;\n\npublic class Foo {\n}";
    ws.create_cu(&project, "src", "test1", "Foo.java", source_foo);

    let params = construct_code_action_params(&ws, &cu, "/*[*//*]*/");
    let refactor_edit = mv(
        &mut ws,
        json!({ "moveKind": "moveStaticMember", "params": params, "destination": "Foo", "updateReferences": true }),
    );
    let changes = document_changes(&refactor_edit);
    assert_eq!(2, changes.len(), "{refactor_edit:#}");

    let expected = "package test1;\n\npublic class E {\n    public void bar() {\n        Foo.foo();\n    }\n}";
    assert_eq!(expected, apply_edits(source_e, &edits_of(&changes[0])));

    let expected = "package test1;\n\npublic class Foo {\n\n\tpublic static void foo() {\n\t    /*[*//*]*/\n\t}\n}";
    assert_eq!(expected, apply_edits(source_foo, &edits_of(&changes[1])));
}

#[test]
fn test_move_static_field() {
    let Fixture { mut ws, project } = setup();
    ws.create_cu(
        &project,
        "src",
        "test1",
        "Foo.java",
        "package test1;\n\npublic class Foo {\n    public void foo() {\n    }\n}",
    );
    let source_utility = "package test1;\n\npublic class Utility {\n}";
    ws.create_cu(&project, "src", "test1", "Utility.java", source_utility);
    let source_e = "package test1;\n\npublic class E {\n    static Foo foo = new Foo();\n    public void print() {\n        foo.foo();\n    }\n}";
    let cu = ws.create_cu(&project, "src", "test1", "E.java", source_e);

    let params = construct_code_action_params(&ws, &cu, "new Foo()");
    let refactor_edit = mv(
        &mut ws,
        json!({ "moveKind": "moveStaticMember", "params": params, "destination": "Utility", "updateReferences": true }),
    );
    let changes = document_changes(&refactor_edit);
    assert_eq!(2, changes.len(), "{refactor_edit:#}");

    let expected = "package test1;\n\npublic class E {\n    public void print() {\n        Utility.foo.foo();\n    }\n}";
    assert_eq!(expected, apply_edits(source_e, &edits_of(&changes[0])));

    let expected = "package test1;\n\npublic class Utility {\n\n\tstatic Foo foo = new Foo();\n}";
    assert_eq!(expected, apply_edits(source_utility, &edits_of(&changes[1])));
}

#[test]
fn test_move_static_inner_type() {
    let Fixture { mut ws, project } = setup();
    let source_foo = "package test1;\n\npublic class Foo {\n}";
    ws.create_cu(&project, "src", "test1", "Foo.java", source_foo);
    let source_e = "package test1;\n\npublic class E {\n    public void print() {\n        new Inner().run();\n    }\n    static class Inner {\n        void run() {\n        }\n    }\n}";
    let cu = ws.create_cu(&project, "src", "test1", "E.java", source_e);

    let params = construct_code_action_params(&ws, &cu, "class Inner");
    let refactor_edit = mv(
        &mut ws,
        json!({ "moveKind": "moveTypeToClass", "params": params, "destination": "Foo", "updateReferences": true }),
    );
    let changes = document_changes(&refactor_edit);
    assert_eq!(2, changes.len(), "{refactor_edit:#}");

    let expected = "package test1;\n\npublic class E {\n    public void print() {\n        new Foo.Inner().run();\n    }\n}";
    assert_eq!(expected, apply_edits(source_e, &edits_of(&changes[0])));

    let expected = "package test1;\n\npublic class Foo {\n\n\tstatic class Inner {\n\t    void run() {\n\t    }\n\t}\n}";
    assert_eq!(expected, apply_edits(source_foo, &edits_of(&changes[1])));
}

#[test]
fn test_move_inner_type_to_file() {
    let Fixture { mut ws, project } = setup();
    let source = "package test1;\n\npublic class Top {\n    String name;\n\n    public class Inner {\n        public void print() {\n            System.out.println(Top.this.name);\n        }\n    }\n}";
    let cu = ws.create_cu(&project, "src", "test1", "Top.java", source);

    let params = construct_code_action_params(&ws, &cu, "class Inner");
    let refactor_edit = mv(
        &mut ws,
        json!({ "moveKind": "moveTypeToNewFile", "params": params, "destination": "Foo", "updateReferences": true }),
    );
    let changes = document_changes(&refactor_edit);
    assert_eq!(3, changes.len(), "{refactor_edit:#}");

    let expected = "package test1;\n\npublic class Top {\n    String name;\n}";
    assert_eq!(expected, apply_edits(source, &edits_of(&changes[0])));

    let resource_operation = right(&changes[1]);
    assert_eq!("create", resource_operation["kind"]);
    assert_eq!(cu.replace("Top", "Inner"), resource_operation["uri"].as_str().unwrap());

    let expected = "package test1;\n\npublic class Inner {\n    /**\n\t *\n\t */\n\tprivate final Top top;\n\n\t/**\n\t * @param top\n\t */\n\tInner(Top top) {\n\t\tthis.top = top;\n\t}\n\n\tpublic void print() {\n        System.out.println(this.top.name);\n    }\n}";
    // `pack1.getCompilationUnit("Inner.java").getWorkingCopy(null)`: a new, empty buffer.
    assert_eq!(expected, apply_edits("", &edits_of(&changes[2])));
}
