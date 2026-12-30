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

/// A fixture whose client can confirm the problems of a move (`isMoveRefactoringConfirmationSupported()`).
fn setup_confirmation(supported: bool) -> Fixture {
    let mut f = setup();
    f.ws.init_options["extendedClientCapabilities"]["moveRefactoringConfirmationSupport"] = json!(supported);
    f
}

fn assert_stale(result: &Value) {
    assert!(result["edit"].is_null() && result["confirmationToken"].is_null(), "{result:#}");
    assert!(result["errorMessage"].as_str().unwrap().contains("conditions changed"), "{result:#}");
}

fn confirmed(params: &Value, token: &Value) -> Value {
    let mut params = params.clone();
    params["confirmationToken"] = token.clone();
    params
}

fn without_document_uris(edit: &Value, root: &std::path::Path) -> String {
    edit.to_string().replace(&root.to_string_lossy().into_owned(), "")
}

/// `assertMoveConfirmation(params, expectedProblem, source)`; `create` builds the units and the
/// request in a fresh workspace, for a client with and one without confirmation support.
fn assert_move_confirmation(create: impl Fn(&mut Fixture) -> (Value, String), problem: &str) -> Value {
    let mut old = setup_confirmation(false);
    let (params, _) = create(&mut old);
    let legacy = mv(&mut old.ws, params);
    assert!(!legacy["edit"].is_null(), "{legacy:#}");
    assert!(legacy["errorMessage"].is_null() && legacy["confirmationToken"].is_null());

    let mut f = setup_confirmation(true);
    let (params, source) = create(&mut f);
    let confirmation = mv(&mut f.ws, params.clone());
    assert!(confirmation["edit"].is_null(), "{confirmation:#}");
    assert!(confirmation["errorMessage"].as_str().unwrap().contains(problem), "{confirmation:#}");
    let token = &confirmation["confirmationToken"];
    assert!(token.is_string(), "{confirmation:#}");
    assert_eq!(*token, mv(&mut f.ws, params.clone())["confirmationToken"]);
    assert_stale(&mv(&mut f.ws, confirmed(&params, &json!("invalid-token"))));

    let original = f.ws.read(&source);
    f.ws.open(&source);
    f.ws.change(&source, &format!("{original}\n// changed after confirmation\n"));
    assert_stale(&mv(&mut f.ws, confirmed(&params, token)));
    f.ws.change(&source, &original);

    let mut request = confirmed(&params, token);
    if !request["params"].is_null() {
        // The confirmation ignores the diagnostics of the client.
        let range = request["params"]["range"].clone();
        request["params"]["context"]["diagnostics"] = json!([{ "range": range, "message": "Updated client diagnostic" }]);
    }
    let result = mv(&mut f.ws, request);
    assert!(!result["edit"].is_null(), "{result:#}");
    assert!(result["errorMessage"].is_null() && result["confirmationToken"].is_null());
    assert_eq!(without_document_uris(&legacy["edit"], &old.ws.dir), without_document_uris(&result["edit"], &f.ws.dir));
    result
}

fn cu(f: &mut Fixture, name: &str, content: &str) -> String {
    f.ws.create_cu(&f.project.clone(), "src", "test1", name, content)
}

const NESTED_SOURCE: &str = "package test1; public class Source { public static class Nested {} }";

fn move_params(f: &Fixture, kind: &str, unit: &str, search: &str, destination: Value) -> Value {
    json!({ "moveKind": kind, "params": construct_code_action_params(&f.ws, unit, search), "destination": destination, "updateReferences": true })
}

#[test]
fn test_move_instance_method_confirms_target_null_check() {
    let result = assert_move_confirmation(
        |f| {
            let unit = cu(f, "Demo.java", "package test1;\n\npublic class Demo {\n    public static void main(String[] args) {\n        A a = new A();\n        System.out.println(a.process());\n    }\n}\n\nclass A {\n    C c;\n\n    int process() {\n        if (c != null) return 2;\n        return 0;\n    }\n}\n\nclass B extends A {\n}\n\nclass C extends B {\n}\n");
            let context = construct_code_action_params(&f.ws, &unit, "c != null");
            let response = get_move_destinations(&mut f.ws, json!({ "moveKind": "moveInstanceMethod", "sourceUris": [unit], "params": context }));
            let destinations = response["destinations"].as_array().unwrap();
            assert_eq!(1, destinations.len(), "{response:#}");
            assert_eq!("c", destinations[0]["name"]);
            (move_params(f, "moveInstanceMethod", &unit, "c != null", destinations[0].clone()), unit)
        },
        "compared to null",
    );
    let changes = document_changes(&result);
    assert_eq!(1, changes.len());
    let text = edits_of(&changes[0]).iter().map(|e| e["newText"].as_str().unwrap_or("").to_owned()).collect::<String>();
    assert!(text.contains("return c.process();"), "{text}");
    assert!(text.contains("if (this != null) return 2;"), "{text}");
}

fn assert_static_member_confirmation(member: &str, selection: &str, target_body: &str) {
    let result = assert_move_confirmation(
        |f| {
            cu(f, "Parent.java", "package test1;\npublic class Parent {\n    public static int value() { return 1; }\n    public static int field = 1;\n    public static class Nested {}\n}\n");
            cu(f, "Target.java", &format!("package test1; public class Target extends Parent {{ int use() {{ {target_body} }} }}"));
            let source = cu(f, "Source.java", &format!("package test1; public class Source {{ {member} }}"));
            (move_params(f, "moveStaticMember", &source, selection, json!("test1.Target")), source)
        },
        "override references",
    );
    assert_eq!(2, document_changes(&result).len());
}

#[test]
fn test_move_static_method_requires_confirmation() {
    assert_static_member_confirmation("public static int value() { return 2; }", "value()", "return value();");
}

#[test]
fn test_move_static_field_requires_confirmation() {
    assert_static_member_confirmation("public static int field = 2;", "field =", "return field;");
}

#[test]
fn test_move_type_to_class_requires_confirmation() {
    let result = assert_move_confirmation(
        |f| {
            cu(f, "Outer.java", "package test1; public class Outer { public class Target {} }");
            let source = cu(f, "Source.java", NESTED_SOURCE);
            (move_params(f, "moveTypeToClass", &source, "class Nested", json!("test1.Outer.Target")), source)
        },
        "Static members",
    );
    assert_eq!(2, document_changes(&result).len());
}

#[test]
fn test_move_confirmation_cannot_be_reused_for_another_destination_or_kind() {
    let mut f = setup_confirmation(true);
    cu(&mut f, "Outer.java", "package test1; public class Outer { public class Target {} public class Other {} }");
    let source = cu(&mut f, "Source.java", NESTED_SOURCE);
    let params = move_params(&f, "moveTypeToClass", &source, "class Nested", json!("test1.Outer.Target"));
    let confirmation = mv(&mut f.ws, params);
    let token = &confirmation["confirmationToken"];
    assert!(token.is_string(), "{confirmation:#}");
    for (kind, destination) in [("moveTypeToClass", "test1.Outer.Other"), ("moveStaticMember", "test1.Outer.Target")] {
        let params = move_params(&f, kind, &source, "class Nested", json!(destination));
        assert_stale(&mv(&mut f.ws, confirmed(&params, token)));
    }
}

#[test]
fn test_move_confirmation_is_not_required_when_the_problem_disappears() {
    let mut f = setup_confirmation(true);
    cu(&mut f, "Parent.java", "package test1; public class Parent { public static int value() { return 1; } }");
    let source = cu(&mut f, "Source.java", "package test1; public class Source { public static int value() { return 2; } }");
    let target = cu(&mut f, "Target.java", "package test1; public class Target extends Parent { int use() { return value(); } }");
    let params = move_params(&f, "moveStaticMember", &source, "value()", json!("test1.Target"));
    let confirmation = mv(&mut f.ws, params.clone());
    assert!(confirmation["confirmationToken"].is_string(), "{confirmation:#}");
    f.ws.open(&target);
    f.ws.change(&target, "package test1; public class Target extends Parent {}");
    let result = mv(&mut f.ws, confirmed(&params, &confirmation["confirmationToken"]));
    assert!(!result["edit"].is_null(), "{result:#}");
    assert!(result["errorMessage"].is_null() && result["confirmationToken"].is_null());
    assert_eq!(result, mv(&mut f.ws, params));
}

#[test]
fn test_move_confirmation_does_not_fingerprint_destination_source() {
    let mut f = setup_confirmation(true);
    let source = cu(&mut f, "Source.java", NESTED_SOURCE);
    let target = cu(&mut f, "Outer.java", "package test1; public class Outer { public class Target {} }");
    let params = move_params(&f, "moveTypeToClass", &source, "class Nested", json!("test1.Outer.Target"));
    let token = mv(&mut f.ws, params.clone())["confirmationToken"].clone();
    assert!(token.is_string());
    f.ws.open(&target);
    f.ws.change(&target, "package test1; public class Outer { /* destination changed */ public class Target {} }");
    assert_eq!(token, mv(&mut f.ws, params.clone())["confirmationToken"]);
    let result = mv(&mut f.ws, confirmed(&params, &token));
    assert!(!result["edit"].is_null(), "{result:#}");
}

#[test]
fn test_move_type_to_new_file_requires_confirmation() {
    let result = assert_move_confirmation(
        |f| {
            let source = cu(f, "Top.java", "package test1;\npublic class Top {\n    int value;\n    public class Inner {\n        public Inner(int top) {\n            System.out.println(Top.this.value + top);\n        }\n    }\n}\n");
            (move_params(f, "moveTypeToNewFile", &source, "class Inner", Value::Null), source)
        },
        "parameter name",
    );
    assert!(document_changes(&result).iter().any(|c| c["kind"] == "create"));
}

#[test]
fn test_move_resource_requires_confirmation_for_binary_references() {
    let result = assert_move_confirmation(
        |f| {
            let source = cu(f, "A.java", "package test1; public class A {}");
            let destination = create_package(&f.project, "test2");
            let directory = f.project.join("binary-references");
            let output = directory.join("bin");
            std::fs::create_dir_all(&output).unwrap();
            let client = directory.join("Client.java");
            std::fs::write(&client, "package binary; public class Client { public test1.A value; }").unwrap();
            let javac = PathBuf::from(std::env::var("JAVA_HOME").expect("JAVA_HOME")).join("bin/javac");
            let status = std::process::Command::new(javac)
                .args(["--release", "21", "-proc:none", "-sourcepath"]).arg(f.project.join("src"))
                .arg("-d").arg(&output).arg(&client).status().unwrap();
            assert!(status.success());
            std::fs::remove_file(output.join("test1/A.class")).unwrap();
            let classpath = f.project.join(".classpath");
            let text = std::fs::read_to_string(&classpath).unwrap();
            if !text.contains("binary-references") {
                std::fs::write(&classpath, text.replace("</classpath>", "\t<classpathentry kind=\"lib\" path=\"binary-references/bin\"/>\n</classpath>")).unwrap();
            }
            (json!({ "moveKind": "moveResource", "sourceUris": [source], "destination": destination, "updateReferences": true }), source)
        },
        "Binary references",
    );
    assert!(document_changes(&result).iter().any(|c| c["kind"] == "rename"));
}

#[test]
fn test_move_static_method_warning_does_not_require_confirmation() {
    let mut f = setup_confirmation(true);
    cu(&mut f, "Target.java", "package test1; public class Target {}");
    let source = cu(&mut f, "Source.java", "package test1; public class Source { public static native void method(); }");
    let params = move_params(&f, "moveStaticMember", &source, "method()", json!("test1.Target"));
    let result = mv(&mut f.ws, params);
    assert!(!result["edit"].is_null(), "{result:#}");
    assert!(result["errorMessage"].is_null() && result["confirmationToken"].is_null());
}

#[test]
fn test_fatal_move_errors_do_not_offer_confirmation() {
    let mut f = setup_confirmation(true);
    cu(&mut f, "Nested.java", "package test1; public class Nested {}");
    let source = cu(&mut f, "Source.java", "package test1; public class Source { public static int value = 1; public static class Nested {} }");
    let requests = [
        move_params(&f, "moveStaticMember", &source, "value =", json!("test1.Source")),
        move_params(&f, "moveTypeToClass", &source, "class Nested", json!("test1.Source")),
        move_params(&f, "moveTypeToNewFile", &source, "class Nested", Value::Null),
        json!({ "moveKind": "moveResource", "sourceUris": [source], "destination": "file:///missing-move-target", "updateReferences": true }),
    ];
    for params in requests {
        let result = mv(&mut f.ws, params);
        assert!(result["edit"].is_null() && result["confirmationToken"].is_null(), "{result:#}");
        assert!(result["errorMessage"].is_string());
    }
}
