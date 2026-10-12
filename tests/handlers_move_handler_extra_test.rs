//! Extra scenarios for `java/move` (`MoveHandler`) that are not in upstream's
//! `MoveHandlerTest`: the parts of the jdt.ui move refactorings
//! (`MoveStaticMembersProcessor`, `MoveInstanceMethodProcessor`, `MoveInnerToTopRefactoring`,
//! `MemberVisibilityAdjustor`) that the nine upstream tests do not reach -- moves into and out of
//! interfaces, delegates left behind by call sites that cannot be inlined, getters and visibility
//! adjustments for the target field, member types created in the moved body, Javadoc references,
//! `super(..)` calls and constructor Javadoc of moved inner types.
//!
//! The expected texts were taken from the reference jdt.ls: every test here passes with
//! `JDTLS_ORACLE=1` as well. The order of the changed documents is not asserted (jdt.ui iterates
//! a `HashMap`), only the new content of each changed file.

mod common;
use common::jdtls::{apply_edits, test_default_options, Workspace};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use tower_lsp::lsp_types::Url;

struct Fixture {
    ws: Workspace,
    project: PathBuf,
    uris: HashMap<String, String>,
}

/// An empty project (tabs, like `MoveHandlerTest.setup()`) with the given compilation units,
/// `(package, file name, source)`, and extra project options.
fn fixture(files: &[(&str, &str, &str)], options: &[(&str, &str)]) -> Fixture {
    let mut ws = Workspace::new();
    ws.settings["java"]["format"] = json!({ "insertSpaces": false });
    let mut project_options = test_default_options();
    project_options.insert("org.eclipse.jdt.core.formatter.tabulation.char".into(), "tab".into());
    for (key, value) in options {
        project_options.insert((*key).into(), (*value).into());
    }
    let project = ws.new_empty_project(&project_options);
    let mut f = Fixture { ws, project, uris: HashMap::new() };
    for (package, name, source) in files {
        add_unit(&mut f, package, name, source);
    }
    f
}

fn add_unit(f: &mut Fixture, package: &str, name: &str, source: &str) {
    let uri = f.ws.create_cu(&f.project, "src", package, name, source);
    f.uris.insert((*name).to_owned(), uri);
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
fn code_action_params(f: &Fixture, unit: &str, search: &str) -> Value {
    let uri = &f.uris[unit];
    let source = f.ws.read(uri);
    let start = source.rfind(search).unwrap_or_else(|| panic!("{search:?} not found in {unit}"));
    json!({
        "textDocument": { "uri": uri },
        "range": to_range(&source, start, search.len()),
        "context": { "diagnostics": [] }
    })
}

/// The new content of every document of the edit, by file name (new files start empty).
fn changed_files(f: &Fixture, response: &Value) -> BTreeMap<String, String> {
    assert!(response["errorMessage"].is_null(), "{response:#}");
    let mut files = BTreeMap::new();
    for change in response["edit"]["documentChanges"].as_array().expect("documentChanges") {
        if change.get("textDocument").is_none() {
            continue;
        }
        let uri = change["textDocument"]["uri"].as_str().unwrap();
        let path = Url::parse(uri).unwrap().to_file_path().unwrap();
        let before = if path.exists() { f.ws.read(uri) } else { String::new() };
        let edits = change["edits"].as_array().unwrap().clone();
        files.insert(uri.rsplit('/').next().unwrap().to_owned(), apply_edits(&before, &edits));
    }
    files
}

fn assert_files(actual: &BTreeMap<String, String>, expected: &[(&str, &str)]) {
    let expected: BTreeMap<String, String> = expected.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
    assert_eq!(expected.keys().collect::<Vec<_>>(), actual.keys().collect::<Vec<_>>(), "changed files");
    for (name, text) in &expected {
        assert_eq!(text, &actual[name], "{name}");
    }
}

/// `moveStaticMember` / `moveTypeToClass` of the declaration found by `search` in `unit`.
fn move_static(f: &mut Fixture, unit: &str, search: &str, move_kind: &str, destination: &str) -> BTreeMap<String, String> {
    let params = code_action_params(f, unit, search);
    let response = f.ws.request("java/move", json!({ "moveKind": move_kind, "params": params, "destination": destination, "updateReferences": true }));
    changed_files(f, &response)
}

fn instance_method_response(f: &mut Fixture, unit: &str, search: &str, target: &str) -> Value {
    // isMoveRefactoringSupported
    f.ws.init_options["extendedClientCapabilities"]["moveRefactoringSupport"] = json!(true);
    let params = code_action_params(f, unit, search);
    let uri = f.uris[unit].clone();
    let destinations = f.ws.request("java/getMoveDestinations", json!({ "moveKind": "moveInstanceMethod", "sourceUris": [uri], "params": params, "updateReferences": true }));
    assert!(destinations["errorMessage"].is_null(), "{destinations:#}");
    let destination = destinations["destinations"].as_array().expect("destinations").iter().find(|d| d["name"] == target).unwrap_or_else(|| panic!("no destination {target}: {destinations:#}")).clone();
    f.ws.request("java/move", json!({ "moveKind": "moveInstanceMethod", "params": params, "destination": destination, "updateReferences": true }))
}

/// `moveInstanceMethod` of the method found by `search` in `unit` to the field or parameter `target`.
fn move_instance(f: &mut Fixture, unit: &str, search: &str, target: &str) -> BTreeMap<String, String> {
    let response = instance_method_response(f, unit, search, target);
    changed_files(f, &response)
}

/// `moveTypeToNewFile` of the type found by `search` in `unit`.
fn move_inner(f: &mut Fixture, unit: &str, search: &str) -> BTreeMap<String, String> {
    let params = code_action_params(f, unit, search);
    let response = f.ws.request("java/move", json!({ "moveKind": "moveTypeToNewFile", "params": params, "destination": "Foo", "updateReferences": true }));
    changed_files(f, &response)
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): A static final field moved into an interface loses `public static final` (the interface member is implicitly all of them).
#[test]
fn test_move_static_field_to_interface() {
    let mut f = fixture(
        &[
            ("test1", "A.java", "package test1;\n\npublic class A {\n    public static final int X = 5;\n    static int twice(int a) {\n        return a * 2;\n    }\n    void use() {\n        int y = X + twice(1);\n    }\n}"),
            ("test1", "I.java", "package test1;\n\npublic interface I {\n}"),
        ],
        &[],
    );
    let changed = move_static(&mut f, "A.java", "X = 5", "moveStaticMember", "I");
    assert_files(
        &changed,
        &[
            ("A.java", "package test1;\n\npublic class A {\n    static int twice(int a) {\n        return a * 2;\n    }\n    void use() {\n        int y = I.X + twice(1);\n    }\n}"),
            ("I.java", "package test1;\n\npublic interface I {\n\n\tint X = 5;\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): A static method moved into an interface keeps `static` and loses its access modifier.
#[test]
fn test_move_static_method_to_interface() {
    let mut f = fixture(
        &[
            ("test1", "A.java", "package test1;\n\npublic class A {\n    static int twice(int a) {\n        return a * 2;\n    }\n    void use() {\n        int y = twice(1);\n    }\n}"),
            ("test1", "I.java", "package test1;\n\npublic interface I {\n}"),
        ],
        &[],
    );
    let changed = move_static(&mut f, "A.java", "twice(int a)", "moveStaticMember", "I");
    assert_files(
        &changed,
        &[
            ("A.java", "package test1;\n\npublic class A {\n    void use() {\n        int y = I.twice(1);\n    }\n}"),
            ("I.java", "package test1;\n\npublic interface I {\n\n\tstatic int twice(int a) {\n\t    return a * 2;\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): `final` is dropped, `synchronized` is kept, when a static method moves into an interface.
#[test]
fn test_move_static_method_to_interface_drops_final() {
    let mut f = fixture(
        &[
            ("test1", "A.java", "package test1;\n\npublic class A {\n    public static final synchronized int twice(int a) {\n        return a * 2;\n    }\n}"),
            ("test1", "I.java", "package test1;\n\npublic interface I {\n}"),
        ],
        &[],
    );
    let changed = move_static(&mut f, "A.java", "twice(int a)", "moveStaticMember", "I");
    assert_files(
        &changed,
        &[
            ("A.java", "package test1;\n\npublic class A {\n}"),
            ("I.java", "package test1;\n\npublic interface I {\n\n\tstatic synchronized int twice(int a) {\n\t    return a * 2;\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): A field that is not `final` can be moved into an interface: jdt.ui only reports an error status, the change is still computed and the modifiers are cleared.
#[test]
fn test_move_static_non_final_field_to_interface() {
    let mut f = fixture(
        &[
            ("test1", "A.java", "package test1;\n\npublic class A {\n    static int X = 5;\n}"),
            ("test1", "I.java", "package test1;\n\npublic interface I {\n}"),
        ],
        &[],
    );
    let changed = move_static(&mut f, "A.java", "X = 5", "moveStaticMember", "I");
    assert_files(
        &changed,
        &[
            ("A.java", "package test1;\n\npublic class A {\n}"),
            ("I.java", "package test1;\n\npublic interface I {\n\n\tint X = 5;\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): A private constant moved into an interface: the access modifier is cleared and the reference is qualified.
#[test]
fn test_move_static_private_field_to_interface() {
    let mut f = fixture(
        &[
            ("test1", "A.java", "package test1;\n\npublic class A {\n    private static final String S = \"s\";\n    void m() {\n        String t = S;\n    }\n}"),
            ("test1", "I.java", "package test1;\n\npublic interface I {\n}"),
        ],
        &[],
    );
    let changed = move_static(&mut f, "A.java", "S = ", "moveStaticMember", "I");
    assert_files(
        &changed,
        &[
            ("A.java", "package test1;\n\npublic class A {\n    void m() {\n        String t = I.S;\n    }\n}"),
            ("I.java", "package test1;\n\npublic interface I {\n\n\tString S = \"s\";\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): A static member type moved into an interface loses `static`.
#[test]
fn test_move_static_type_to_interface() {
    let mut f = fixture(
        &[
            ("test1", "A.java", "package test1;\n\npublic class A {\n    static class Inner {\n        int x;\n    }\n    static final String S = \"s\";\n}"),
            ("test1", "I.java", "package test1;\n\npublic interface I {\n}"),
        ],
        &[],
    );
    let changed = move_static(&mut f, "A.java", "class Inner", "moveTypeToClass", "I");
    assert_files(
        &changed,
        &[
            ("A.java", "package test1;\n\npublic class A {\n    static final String S = \"s\";\n}"),
            ("I.java", "package test1;\n\npublic interface I {\n\n\tclass Inner {\n\t    int x;\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): A field moved out of an interface gets `public static final` explicitly.
#[test]
fn test_move_static_field_from_interface() {
    let mut f = fixture(
        &[
            ("test1", "I.java", "package test1;\n\npublic interface I {\n    int X = 5;\n    void m();\n}"),
            ("test1", "A.java", "package test1;\n\npublic class A {\n    int y = I.X;\n}"),
        ],
        &[],
    );
    let changed = move_static(&mut f, "I.java", "X = 5", "moveStaticMember", "A");
    assert_files(
        &changed,
        &[
            ("A.java", "package test1;\n\npublic class A {\n    int y = A.X;\n\tpublic static final int X = 5;\n}"),
            ("I.java", "package test1;\n\npublic interface I {\n    void m();\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): A static interface method moved to a class gets `public static`.
#[test]
fn test_move_static_method_from_interface() {
    let mut f = fixture(
        &[
            ("test1", "I.java", "package test1;\n\npublic interface I {\n    static int twice(int a) {\n        return a * 2;\n    }\n}"),
            ("test1", "A.java", "package test1;\n\npublic class A {\n    int y = I.twice(2);\n}"),
        ],
        &[],
    );
    let changed = move_static(&mut f, "I.java", "twice", "moveStaticMember", "A");
    assert_files(
        &changed,
        &[
            ("A.java", "package test1;\n\npublic class A {\n    int y = A.twice(2);\n\n\tpublic static int twice(int a) {\n\t    return a * 2;\n\t}\n}"),
            ("I.java", "package test1;\n\npublic interface I {\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): A member type moved out of an interface gets `public static`.
#[test]
fn test_move_static_type_from_interface() {
    let mut f = fixture(
        &[
            ("test1", "I.java", "package test1;\n\npublic interface I {\n    class Inner {\n    }\n}"),
            ("test1", "A.java", "package test1;\n\npublic class A {\n    I.Inner y;\n}"),
        ],
        &[],
    );
    let changed = move_static(&mut f, "I.java", "class Inner", "moveTypeToClass", "A");
    assert_files(
        &changed,
        &[
            ("A.java", "package test1;\n\npublic class A {\n    public static class Inner {\n\t}\n\n\tA.Inner y;\n}"),
            ("I.java", "package test1;\n\npublic interface I {\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): The moved method is made public when it is referenced from another package afterwards.
#[test]
fn test_move_static_method_incoming_visibility() {
    let mut f = fixture(
        &[
            ("p1", "A.java", "package p1;\n\npublic class A {\n    static void foo() {\n    }\n}"),
            ("p1", "D.java", "package p1;\n\npublic class D {\n    void m() {\n        A.foo();\n    }\n}"),
            ("p2", "B.java", "package p2;\n\npublic class B {\n}"),
        ],
        &[],
    );
    let changed = move_static(&mut f, "A.java", "foo", "moveStaticMember", "p2.B");
    assert_files(
        &changed,
        &[
            ("A.java", "package p1;\n\npublic class A {\n}"),
            ("B.java", "package p2;\n\npublic class B {\n\n\tpublic static void foo() {\n\t}\n}"),
            ("D.java", "package p1;\n\nimport p2.B;\n\npublic class D {\n    void m() {\n        B.foo();\n    }\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): The members the moved method uses are only adjusted in units that reference the moved method (`C` is not part of the change).
#[test]
fn test_move_static_method_does_not_adjust_unreferencing_unit() {
    let mut f = fixture(
        &[
            ("p1", "A.java", "package p1;\n\npublic class A {\n    public static void foo() {\n        C.helper();\n        C.FIELD++;\n    }\n}"),
            ("p1", "C.java", "package p1;\n\npublic class C {\n    static void helper() {\n    }\n    static int FIELD;\n}"),
            ("p2", "B.java", "package p2;\n\npublic class B {\n}"),
        ],
        &[],
    );
    let changed = move_static(&mut f, "A.java", "foo", "moveStaticMember", "p2.B");
    assert_files(
        &changed,
        &[
            ("A.java", "package p1;\n\npublic class A {\n}"),
            ("B.java", "package p2;\n\nimport p1.C;\n\npublic class B {\n\n\tpublic static void foo() {\n\t    C.helper();\n\t    C.FIELD++;\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): `C` references the moved method, so its package-private members used by the moved method become public.
#[test]
fn test_move_static_method_adjusts_referencing_unit() {
    let mut f = fixture(
        &[
            ("p1", "A.java", "package p1;\n\npublic class A {\n    public static void foo() {\n        C.helper();\n        C.FIELD++;\n    }\n}"),
            ("p1", "C.java", "package p1;\n\npublic class C {\n    static void helper() {\n    }\n    static int FIELD;\n    void c() {\n        A.foo();\n    }\n}"),
            ("p2", "B.java", "package p2;\n\npublic class B {\n}"),
        ],
        &[],
    );
    let changed = move_static(&mut f, "A.java", "foo", "moveStaticMember", "p2.B");
    assert_files(
        &changed,
        &[
            ("A.java", "package p1;\n\npublic class A {\n}"),
            ("B.java", "package p2;\n\nimport p1.C;\n\npublic class B {\n\n\tpublic static void foo() {\n\t    C.helper();\n\t    C.FIELD++;\n\t}\n}"),
            ("C.java", "package p1;\n\nimport p2.B;\n\npublic class C {\n    public static void helper() {\n    }\n    public static int FIELD;\n    void c() {\n        B.foo();\n    }\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): A private helper used by the moved method becomes package visible in the source unit.
#[test]
fn test_move_static_method_adjusts_member_of_source_unit() {
    let mut f = fixture(
        &[
            ("p1", "A.java", "package p1;\n\npublic class A {\n    public static void foo() {\n        helper();\n    }\n    private static void helper() {\n    }\n}"),
            ("p1", "B.java", "package p1;\n\npublic class B {\n}"),
        ],
        &[],
    );
    let changed = move_static(&mut f, "A.java", "foo", "moveStaticMember", "B");
    assert_files(
        &changed,
        &[
            ("A.java", "package p1;\n\npublic class A {\n    static void helper() {\n    }\n}"),
            ("B.java", "package p1;\n\npublic class B {\n\n\tpublic static void foo() {\n\t    A.helper();\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): A call with `null` for the target parameter cannot be inlined: the original method stays and delegates to the moved method.
#[test]
fn test_move_instance_method_keeps_delegate_for_null_argument() {
    let mut f = fixture(
        &[
            ("test1", "Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n}"),
            ("test1", "E.java", "package test1;\n\npublic class E {\n    Second s;\n    public void frob(Second t) {\n        t.foo();\n    }\n    public void log() {\n        frob(null);\n        frob(s);\n    }\n}"),
        ],
        &[],
    );
    let changed = move_instance(&mut f, "E.java", "frob(Second t)", "t");
    assert_files(
        &changed,
        &[
            ("E.java", "package test1;\n\npublic class E {\n    Second s;\n    public void frob(Second t) {\n\t\tt.frob();\n\t}\n    public void log() {\n        frob(null);\n        s.frob();\n    }\n}"),
            ("Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n\n\tpublic void frob() {\n\t    foo();\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): The delegate returns the value of the moved method; the other call site is inlined.
#[test]
fn test_move_instance_method_delegate_returns_value() {
    let mut f = fixture(
        &[
            ("test1", "Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n}"),
            ("test1", "E.java", "package test1;\n\npublic class E {\n    public String frob(Second t, String x) {\n        t.foo();\n        return x;\n    }\n    void log(Second q) {\n        frob(q, \"a\");\n        frob(null, \"b\");\n    }\n}"),
        ],
        &[],
    );
    let changed = move_instance(&mut f, "E.java", "frob(Second t", "t");
    assert_files(
        &changed,
        &[
            ("E.java", "package test1;\n\npublic class E {\n    public String frob(Second t, String x) {\n\t\treturn t.frob(x);\n\t}\n    void log(Second q) {\n        q.frob(\"a\");\n        frob(null, \"b\");\n    }\n}"),
            ("Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n\n\tpublic String frob(String x) {\n\t    foo();\n\t    return x;\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): A method that is overridden in a subclass is not inlined at its call sites; the original method delegates.
#[test]
fn test_move_instance_method_overridden_method_keeps_delegate() {
    let mut f = fixture(
        &[
            ("test1", "Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n}"),
            ("test1", "E.java", "package test1;\n\npublic class E {\n    Second s;\n    public int frob(int a) {\n        s.foo();\n        return a;\n    }\n    void log() {\n        frob(1);\n    }\n}"),
            ("test1", "Sub.java", "package test1;\n\npublic class Sub extends E {\n    public int frob(int a) {\n        return a + 1;\n    }\n}"),
        ],
        &[],
    );
    let changed = move_instance(&mut f, "E.java", "frob(int a)", "s");
    assert_files(
        &changed,
        &[
            ("E.java", "package test1;\n\npublic class E {\n    Second s;\n    public int frob(int a) {\n\t\treturn s.frob(a);\n\t}\n    void log() {\n        frob(1);\n    }\n}"),
            ("Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n\n\tpublic int frob(int a) {\n\t    foo();\n\t    return a;\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): A method reference to the moved method is left alone, the invocation is inlined.
#[test]
fn test_move_instance_method_method_reference_keeps_delegate() {
    let mut f = fixture(
        &[
            ("test1", "Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n}"),
            ("test1", "E.java", "package test1;\n\npublic class E {\n    Second s;\n    public void frob() {\n        s.foo();\n    }\n    Runnable r = this::frob;\n    void log() {\n        frob();\n    }\n}"),
        ],
        &[],
    );
    let changed = move_instance(&mut f, "E.java", "frob() {", "s");
    assert_files(
        &changed,
        &[
            ("E.java", "package test1;\n\npublic class E {\n    Second s;\n    Runnable r = this::frob;\n    void log() {\n        s.frob();\n    }\n}"),
            ("Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n\n\tpublic void frob() {\n\t    foo();\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): The delegate accesses the target field with `this.` when a parameter has the name of a field.
#[test]
fn test_move_instance_method_delegate_uses_this_for_shadowing_parameter() {
    let mut f = fixture(
        &[
            ("test1", "Second.java", "package test1;\n\npublic class Second {\n    public int foo(int s) {\n        return s;\n    }\n}"),
            ("test1", "E.java", "package test1;\n\nimport java.util.List;\n\npublic class E {\n    Second s;\n    int a;\n    public int frob(int a, List<String> names) {\n        return s.foo(a) + names.size();\n    }\n    void log() {\n        frob(1, null);\n    }\n}"),
            ("test1", "Sub.java", "package test1;\n\npublic class Sub extends E {\n    public int frob(int a, java.util.List<String> names) {\n        return 1;\n    }\n}"),
        ],
        &[],
    );
    let changed = move_instance(&mut f, "E.java", "frob(int a", "s");
    assert_files(
        &changed,
        &[
            ("E.java", "package test1;\n\nimport java.util.List;\n\npublic class E {\n    Second s;\n    int a;\n    public int frob(int a, List<String> names) {\n\t\treturn this.s.frob(a, names);\n\t}\n    void log() {\n        frob(1, null);\n    }\n}"),
            ("Second.java", "package test1;\n\nimport java.util.List;\n\npublic class Second {\n    public int foo(int s) {\n        return s;\n    }\n\n\tpublic int frob(int a, List<String> names) {\n\t    return foo(a) + names.size();\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): A private target field with a getter is read through the getter from other packages.
#[test]
fn test_move_instance_method_uses_getter_of_private_field() {
    let mut f = fixture(
        &[
            ("test1", "Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n}"),
            ("test1", "E.java", "package test1;\n\npublic class E {\n    private Second s;\n    public Second getS() {\n        return s;\n    }\n    public void frob() {\n        s.foo();\n    }\n}"),
            ("test2", "F.java", "package test2;\n\nimport test1.E;\n\npublic class F {\n    void m(E e) {\n        e.frob();\n    }\n}"),
        ],
        &[],
    );
    let changed = move_instance(&mut f, "E.java", "frob()", "s");
    assert_files(
        &changed,
        &[
            ("E.java", "package test1;\n\npublic class E {\n    Second s;\n    public Second getS() {\n        return s;\n    }\n}"),
            ("F.java", "package test2;\n\nimport test1.E;\n\npublic class F {\n    void m(E e) {\n        e.getS().frob();\n    }\n}"),
            ("Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n\n\tpublic void frob() {\n\t    foo();\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): Without a getter, a private target field is made public for call sites in other packages.
#[test]
fn test_move_instance_method_makes_private_target_field_public() {
    let mut f = fixture(
        &[
            ("test1", "Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n}"),
            ("test1", "E.java", "package test1;\n\npublic class E {\n    private Second s;\n    public void frob() {\n        s.foo();\n    }\n}"),
            ("test2", "F.java", "package test2;\n\nimport test1.E;\n\npublic class F {\n    void m(E e) {\n        e.frob();\n    }\n}"),
        ],
        &[],
    );
    let changed = move_instance(&mut f, "E.java", "frob()", "s");
    assert_files(
        &changed,
        &[
            ("E.java", "package test1;\n\npublic class E {\n    public Second s;\n}"),
            ("F.java", "package test2;\n\nimport test1.E;\n\npublic class F {\n    void m(E e) {\n        e.s.frob();\n    }\n}"),
            ("Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n\n\tpublic void frob() {\n\t    foo();\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): A qualified call becomes `receiver.field.method()`.
#[test]
fn test_move_instance_method_qualified_call_with_package_field() {
    let mut f = fixture(
        &[
            ("test1", "Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n}"),
            ("test1", "E.java", "package test1;\n\npublic class E {\n    Second s;\n    public void frob() {\n        s.foo();\n    }\n}"),
            ("test1", "F.java", "package test1;\n\npublic class F {\n    void m(E e) {\n        e.frob();\n    }\n}"),
        ],
        &[],
    );
    let changed = move_instance(&mut f, "E.java", "frob()", "s");
    assert_files(
        &changed,
        &[
            ("E.java", "package test1;\n\npublic class E {\n    Second s;\n}"),
            ("F.java", "package test1;\n\npublic class F {\n    void m(E e) {\n        e.s.frob();\n    }\n}"),
            ("Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n\n\tpublic void frob() {\n\t    foo();\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): A qualified call of a public target field in another package.
#[test]
fn test_move_instance_method_qualified_call_with_public_field() {
    let mut f = fixture(
        &[
            ("test1", "Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n}"),
            ("test1", "E.java", "package test1;\n\npublic class E {\n    public Second s;\n    public void frob() {\n        s.foo();\n    }\n}"),
            ("test2", "F.java", "package test2;\n\nimport test1.E;\n\npublic class F {\n    void m(E e) {\n        e.frob();\n    }\n}"),
        ],
        &[],
    );
    let changed = move_instance(&mut f, "E.java", "frob()", "s");
    assert_files(
        &changed,
        &[
            ("E.java", "package test1;\n\npublic class E {\n    public Second s;\n}"),
            ("F.java", "package test2;\n\nimport test1.E;\n\npublic class F {\n    void m(E e) {\n        e.s.frob();\n    }\n}"),
            ("Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n\n\tpublic void frob() {\n\t    foo();\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): A method that needs its old `this` receives the receiver of a qualified call.
#[test]
fn test_move_instance_method_qualified_call_passes_receiver() {
    let mut f = fixture(
        &[
            ("test1", "Second.java", "package test1;\n\npublic class Second {\n    public void foo(int a) {\n    }\n}"),
            ("test1", "E.java", "package test1;\n\npublic class E {\n    public Second s;\n    public int f;\n    public void frob(int a) {\n        s.foo(f + a);\n    }\n}"),
            ("test1", "F.java", "package test1;\n\npublic class F {\n    void m(E e) {\n        e.frob(1);\n    }\n}"),
        ],
        &[],
    );
    let changed = move_instance(&mut f, "E.java", "frob(int a)", "s");
    assert_files(
        &changed,
        &[
            ("E.java", "package test1;\n\npublic class E {\n    public Second s;\n    public int f;\n}"),
            ("F.java", "package test1;\n\npublic class F {\n    void m(E e) {\n        e.s.frob(e, 1);\n    }\n}"),
            ("Second.java", "package test1;\n\npublic class Second {\n    public void foo(int a) {\n    }\n\n\tpublic void frob(E e, int a) {\n\t    foo(e.f + a);\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): A protected target field becomes public for a qualified call from another package; the inherited call is inlined with the plain field name.
#[test]
fn test_move_instance_method_protected_field_becomes_public() {
    let mut f = fixture(
        &[
            ("test1", "Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n}"),
            ("test1", "E.java", "package test1;\n\npublic class E {\n    protected Second s;\n    public void frob() {\n        s.foo();\n    }\n}"),
            ("test2", "F.java", "package test2;\n\nimport test1.E;\n\npublic class F extends E {\n    void m(E e) {\n        e.frob();\n        frob();\n    }\n}"),
        ],
        &[],
    );
    let changed = move_instance(&mut f, "E.java", "frob()", "s");
    assert_files(
        &changed,
        &[
            ("E.java", "package test1;\n\npublic class E {\n    public Second s;\n}"),
            ("F.java", "package test2;\n\nimport test1.E;\n\npublic class F extends E {\n    void m(E e) {\n        e.s.frob();\n        s.frob();\n    }\n}"),
            ("Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n\n\tpublic void frob() {\n\t    foo();\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): A qualified call to a method moved to a parameter.
#[test]
fn test_move_instance_method_qualified_call_to_parameter_target() {
    let mut f = fixture(
        &[
            ("test1", "Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n}"),
            ("test1", "E.java", "package test1;\n\npublic class E {\n    public void frob(Second t) {\n        t.foo();\n    }\n}"),
            ("test1", "F.java", "package test1;\n\npublic class F {\n    void m(E e, Second x) {\n        e.frob(x);\n    }\n}"),
        ],
        &[],
    );
    let changed = move_instance(&mut f, "E.java", "frob(Second t)", "t");
    assert_files(
        &changed,
        &[
            ("E.java", "package test1;\n\npublic class E {\n}"),
            ("F.java", "package test1;\n\npublic class F {\n    void m(E e, Second x) {\n        x.frob();\n    }\n}"),
            ("Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n\n\tpublic void frob() {\n\t    foo();\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): `new Inner()` of a non-static member type becomes `target.new Inner()`.
#[test]
fn test_move_instance_method_creates_member_types_on_the_target() {
    let mut f = fixture(
        &[
            ("test1", "Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n}"),
            ("test1", "E.java", "package test1;\n\npublic class E {\n    class Inner {\n    }\n    static class SInner {\n    }\n    public void frob(Second t) {\n        Inner i = new Inner();\n        SInner j = new SInner();\n        t.foo();\n    }\n}"),
        ],
        &[],
    );
    let changed = move_instance(&mut f, "E.java", "frob(Second t)", "t");
    assert_files(
        &changed,
        &[
            ("E.java", "package test1;\n\npublic class E {\n    class Inner {\n    }\n    static class SInner {\n    }\n}"),
            ("Second.java", "package test1;\n\nimport test1.E.Inner;\nimport test1.E.SInner;\n\npublic class Second {\n    public void foo() {\n    }\n\n\tpublic void frob(E e) {\n\t    Inner i = e.new Inner();\n\t    SInner j = new SInner();\n\t    foo();\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): Member types of the source type are qualified when the target is in the same unit.
#[test]
fn test_move_instance_method_qualifies_member_types_in_the_same_unit() {
    let mut f = fixture(
        &[
            ("test1", "E.java", "package test1;\n\npublic class E {\n    class Inner {\n    }\n    static class SInner {\n    }\n    Second s;\n    public void frob() {\n        Inner i = new Inner();\n        SInner j = new SInner();\n        SInner[] k = null;\n        s.foo();\n    }\n}\n\nclass Second {\n    void foo() {\n    }\n}"),
        ],
        &[],
    );
    let changed = move_instance(&mut f, "E.java", "frob() {", "s");
    assert_files(
        &changed,
        &[
            ("E.java", "package test1;\n\npublic class E {\n    class Inner {\n    }\n    static class SInner {\n    }\n    Second s;\n}\n\nclass Second {\n    void foo() {\n    }\n\n\tpublic void frob(E e) {\n\t    E.Inner i = e.new Inner();\n\t    E.SInner j = new E.SInner();\n\t    E.SInner[] k = null;\n\t    foo();\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): Javadoc references to the moved method become `#MISSING()`, as jdt.ui replaces them with an empty `MethodRef`.
#[test]
fn test_move_instance_method_javadoc_references() {
    let mut f = fixture(
        &[
            ("test1", "Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n}"),
            ("test1", "E.java", "package test1;\n\npublic class E {\n    Second s;\n    /**\n     * See {@link #frob()}.\n     */\n    public void frob() {\n        s.foo();\n    }\n    /**\n     * Calls {@link E#frob()} and {@link #frob()}.\n     * @see E#frob()\n     */\n    public void log() {\n        frob();\n    }\n}"),
        ],
        &[],
    );
    let changed = move_instance(&mut f, "E.java", "frob() {", "s");
    assert_files(
        &changed,
        &[
            ("E.java", "package test1;\n\npublic class E {\n    Second s;\n    /**\n     * Calls {@link #MISSING()} and {@link #MISSING()}.\n     * @see #MISSING()\n     */\n    public void log() {\n        s.frob();\n    }\n}"),
            ("Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n\n\t/**\n\t * See {@link #frob()}.\n\t */\n\tpublic void frob() {\n\t    foo();\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): Members used by the moved method are made visible in units that are not otherwise changed.
#[test]
fn test_move_instance_method_adjusts_visibility_in_other_unit() {
    let mut f = fixture(
        &[
            ("p1", "C.java", "package p1;\n\npublic class C {\n    static void helper() {\n    }\n    int f;\n}"),
            ("p1", "Second.java", "package p1;\n\npublic class Second {\n    public void foo() {\n    }\n}"),
            ("p1", "E.java", "package p1;\n\npublic class E {\n    public void frob(p2.T t) {\n        C.helper();\n        t.foo();\n    }\n}"),
            ("p2", "T.java", "package p2;\n\npublic class T {\n    public void foo() {\n    }\n}"),
        ],
        &[],
    );
    let changed = move_instance(&mut f, "E.java", "frob(p2.T t)", "t");
    assert_files(
        &changed,
        &[
            ("C.java", "package p1;\n\npublic class C {\n    public static void helper() {\n    }\n    int f;\n}"),
            ("E.java", "package p1;\n\npublic class E {\n}"),
            ("T.java", "package p2;\n\nimport p1.C;\n\npublic class T {\n    public void foo() {\n    }\n\n\tpublic void frob() {\n\t    C.helper();\n\t    foo();\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): A package-private parameter type and constructor used by the moved method become public.
#[test]
fn test_move_instance_method_adjusts_parameter_type_and_constructor() {
    let mut f = fixture(
        &[
            ("p1", "Hidden.java", "package p1;\n\nclass Hidden {\n    Hidden() {\n    }\n}"),
            ("p1", "E.java", "package p1;\n\npublic class E {\n    public void frob(p2.T t, Hidden h) {\n        t.foo();\n        Hidden x = new Hidden();\n    }\n}"),
            ("p2", "T.java", "package p2;\n\npublic class T {\n    public void foo() {\n    }\n}"),
        ],
        &[],
    );
    let changed = move_instance(&mut f, "E.java", "frob(p2.T t", "t");
    assert_files(
        &changed,
        &[
            ("E.java", "package p1;\n\npublic class E {\n}"),
            ("Hidden.java", "package p1;\n\npublic class Hidden {\n    public Hidden() {\n    }\n}"),
            ("T.java", "package p2;\n\nimport p1.Hidden;\n\npublic class T {\n    public void foo() {\n    }\n\n\tpublic void frob(Hidden h) {\n\t    foo();\n\t    Hidden x = new Hidden();\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): Private members used by the moved method become package visible; the private target field stays.
#[test]
fn test_move_instance_method_private_members() {
    let mut f = fixture(
        &[
            ("test1", "Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n}"),
            ("test1", "E.java", "package test1;\n\npublic class E {\n    private Second s;\n    private int count;\n    private void helper() {\n    }\n    private void frob() {\n        s.foo();\n        helper();\n        count++;\n    }\n    void log() {\n        frob();\n    }\n}"),
        ],
        &[],
    );
    let changed = move_instance(&mut f, "E.java", "frob() {", "s");
    assert_files(
        &changed,
        &[
            ("E.java", "package test1;\n\npublic class E {\n    private Second s;\n    int count;\n    void helper() {\n    }\n    void log() {\n        s.frob(this);\n    }\n}"),
            ("Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n\n\tvoid frob(E e) {\n\t    foo();\n\t    e.helper();\n\t    e.count++;\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): A private method moved to a type in another package.
#[test]
fn test_move_instance_method_private_method_to_other_package() {
    let mut f = fixture(
        &[
            ("p1", "E.java", "package p1;\n\npublic class E {\n    private int f;\n    private void frob(p2.T t) {\n        t.foo();\n    }\n    void log(p2.T t) {\n        frob(t);\n    }\n}"),
            ("p2", "T.java", "package p2;\n\npublic class T {\n    public void foo() {\n    }\n}"),
        ],
        &[],
    );
    let changed = move_instance(&mut f, "E.java", "frob(p2.T t)", "t");
    assert_files(
        &changed,
        &[
            ("E.java", "package p1;\n\npublic class E {\n    private int f;\n    void log(p2.T t) {\n        t.frob();\n    }\n}"),
            ("T.java", "package p2;\n\npublic class T {\n    public void foo() {\n    }\n\n\tpublic void frob() {\n\t    foo();\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): A protected method called from a subclass in another package.
#[test]
fn test_move_instance_method_protected_method_with_subclass_call() {
    let mut f = fixture(
        &[
            ("p1", "E.java", "package p1;\n\npublic class E {\n    protected void frob(T t) {\n        t.foo();\n    }\n    void log(T t) {\n        frob(t);\n    }\n}"),
            ("p1", "T.java", "package p1;\n\npublic class T {\n    public void foo() {\n    }\n}"),
            ("p2", "S.java", "package p2;\n\npublic class S extends p1.E {\n    void m(p1.T t) {\n        frob(t);\n    }\n}"),
        ],
        &[],
    );
    let changed = move_instance(&mut f, "E.java", "frob(T t)", "t");
    assert_files(
        &changed,
        &[
            ("E.java", "package p1;\n\npublic class E {\n    void log(T t) {\n        t.frob();\n    }\n}"),
            ("S.java", "package p2;\n\npublic class S extends p1.E {\n    void m(p1.T t) {\n        t.frob();\n    }\n}"),
            ("T.java", "package p1;\n\npublic class T {\n    public void foo() {\n    }\n\n\tprotected void frob() {\n\t    foo();\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): `super(..)` calls of subclasses get the enclosing instance, as do `new Inner(..)` calls.
#[test]
fn test_move_inner_type_updates_super_calls() {
    let mut f = fixture(
        &[
            ("test1", "Top.java", "package test1;\n\npublic class Top {\n    int f;\n    public class Inner {\n        Inner(int a) {\n            f = a;\n        }\n    }\n    public class Sub extends Inner {\n        Sub() {\n            super(1);\n        }\n    }\n    public class Sub2 extends Inner {\n    }\n    void m() {\n        new Inner(2);\n        this.new Inner(3);\n    }\n}"),
            ("test1", "Other.java", "package test1;\n\npublic class Other {\n    void m(Top top) {\n        top.new Inner(4);\n    }\n}"),
        ],
        &[],
    );
    let changed = move_inner(&mut f, "Top.java", "class Inner");
    assert_files(
        &changed,
        &[
            ("Inner.java", "package test1;\n\npublic class Inner {\n    /**\n\t *\n\t */\n\tprivate final Top top;\n\n\tInner(Top top, int a) {\n        this.top = top;\n\t\tthis.top.f = a;\n    }\n}"),
            ("Other.java", "package test1;\n\npublic class Other {\n    void m(Top top) {\n        new Inner(top, 4);\n    }\n}"),
            ("Top.java", "package test1;\n\npublic class Top {\n    int f;\n    public class Sub extends Inner {\n        Sub() {\n            super(Top.this, 1);\n        }\n    }\n    public class Sub2 extends Inner {\n    }\n    void m() {\n        new Inner(this, 2);\n        new Inner(this, 3);\n    }\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): The constructor Javadoc gets an `@param` tag for the enclosing instance.
#[test]
fn test_move_inner_type_adds_param_tag_to_constructor_javadoc() {
    let mut f = fixture(
        &[
            ("test1", "Top.java", "package test1;\n\npublic class Top {\n    int f;\n    public class Inner {\n        /**\n         * Creates it.\n         * @param a the a\n         * @throws IllegalStateException never\n         */\n        Inner(int a) {\n            f = a;\n        }\n        /**\n         * Another.\n         */\n        Inner() {\n            this(1);\n        }\n    }\n    void m() {\n        new Inner(2);\n    }\n}"),
        ],
        &[],
    );
    let changed = move_inner(&mut f, "Top.java", "class Inner");
    assert_files(
        &changed,
        &[
            ("Inner.java", "package test1;\n\npublic class Inner {\n    /**\n\t *\n\t */\n\tprivate final Top top;\n\t/**\n     * Creates it.\n     * @param a the a\n     * @param top TODO\n     * @throws IllegalStateException never\n     */\n    Inner(Top top, int a) {\n        this.top = top;\n\t\tthis.top.f = a;\n    }\n    /**\n     * Another.\n     * @param top TODO\n     */\n    Inner(Top top) {\n        this(top, 1);\n    }\n}"),
            ("Top.java", "package test1;\n\npublic class Top {\n    int f;\n    void m() {\n        new Inner(this, 2);\n    }\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): Subclasses without an explicit `super(..)` call are not updated (jdt.ui does not do it either).
#[test]
fn test_move_inner_type_leaves_implicit_super_calls() {
    let mut f = fixture(
        &[
            ("test1", "Top.java", "package test1;\n\npublic class Top {\n    int f;\n    public class Inner {\n        int g() { return f; }\n    }\n    public class Sub extends Inner {\n    }\n    public class Sub3 extends Inner {\n        Sub3() {\n        }\n    }\n}"),
        ],
        &[],
    );
    let changed = move_inner(&mut f, "Top.java", "class Inner");
    assert_files(
        &changed,
        &[
            ("Inner.java", "package test1;\n\npublic class Inner {\n    /**\n\t *\n\t */\n\tprivate final Top top;\n\n\t/**\n\t * @param top\n\t */\n\tInner(Top top) {\n\t\tthis.top = top;\n\t}\n\n\tint g() { return this.top.f; }\n}"),
            ("Top.java", "package test1;\n\npublic class Top {\n    int f;\n    public class Sub extends Inner {\n    }\n    public class Sub3 extends Inner {\n        Sub3() {\n        }\n    }\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): With a field prefix the enclosing instance field differs from the constructor parameter and is accessed without `this.`.
#[test]
fn test_move_inner_type_field_prefix_has_no_this() {
    let mut f = fixture(
        &[
            ("test1", "Top.java", "package test1;\n\npublic class Top {\n    int f;\n    public class Inner {\n        /**\n         * Creates it.\n         * @param a the a\n         */\n        Inner(int a) {\n            f = a;\n        }\n        int g() { return f; }\n    }\n    public class Sub extends Inner {\n        Sub() {\n            super(1);\n        }\n    }\n    void m() {\n        new Inner(2);\n    }\n}"),
        ],
        &[("org.eclipse.jdt.core.codeComplete.fieldPrefixes", "f")],
    );
    let changed = move_inner(&mut f, "Top.java", "class Inner");
    assert_files(
        &changed,
        &[
            ("Inner.java", "package test1;\n\npublic class Inner {\n    /**\n\t *\n\t */\n\tprivate final Top fTop;\n\t/**\n     * Creates it.\n     * @param a the a\n     * @param top TODO\n     */\n    Inner(Top top, int a) {\n        fTop = top;\n\t\tfTop.f = a;\n    }\n    int g() { return fTop.f; }\n}"),
            ("Top.java", "package test1;\n\npublic class Top {\n    int f;\n    public class Sub extends Inner {\n        Sub() {\n            super(Top.this, 1);\n        }\n    }\n    void m() {\n        new Inner(this, 2);\n    }\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): Private enclosing types are made package visible when the moved type keeps an enclosing instance.
#[test]
fn test_move_inner_type_makes_private_enclosing_type_visible() {
    let mut f = fixture(
        &[
            ("test1", "Top.java", "package test1;\n\npublic class Top {\n    private static class Mid {\n        private int f;\n        private class Inner {\n            private int h;\n            int g() {\n                return f;\n            }\n        }\n        int use() {\n            return new Inner().h;\n        }\n    }\n}"),
        ],
        &[],
    );
    let changed = move_inner(&mut f, "Top.java", "class Inner");
    assert_files(
        &changed,
        &[
            ("Inner.java", "package test1;\n\nclass Inner {\n    /**\n\t *\n\t */\n\tprivate final Top.Mid mid;\n\t/**\n\t * @param mid\n\t */\n\tInner(Top.Mid mid) {\n\t\tthis.mid = mid;\n\t}\n\tint h;\n    int g() {\n        return this.mid.f;\n    }\n}"),
            ("Top.java", "package test1;\n\npublic class Top {\n    static class Mid {\n        int f;\n        int use() {\n            return new Inner(this).h;\n        }\n    }\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): Private members of the moved type used by the old enclosing type, and the enclosing members it uses, become package visible.
#[test]
fn test_move_inner_type_adjusts_member_visibility() {
    let mut f = fixture(
        &[
            ("test1", "Top.java", "package test1;\n\npublic class Top {\n    private int f;\n    private void helper() {\n    }\n    public class Inner {\n        private int h;\n        private void priv() {\n        }\n        int g() {\n            helper();\n            return f + h;\n        }\n    }\n    int use(Inner i) {\n        i.priv();\n        return i.h;\n    }\n}"),
            ("test1", "Other.java", "package test1;\n\npublic class Other {\n    int use(Top.Inner i) {\n        return i.g();\n    }\n}"),
        ],
        &[],
    );
    let changed = move_inner(&mut f, "Top.java", "class Inner");
    assert_files(
        &changed,
        &[
            ("Inner.java", "package test1;\n\npublic class Inner {\n    /**\n\t *\n\t */\n\tprivate final Top top;\n\t/**\n\t * @param top\n\t */\n\tInner(Top top) {\n\t\tthis.top = top;\n\t}\n\tint h;\n    void priv() {\n    }\n    int g() {\n        this.top.helper();\n        return this.top.f + h;\n    }\n}"),
            ("Other.java", "package test1;\n\npublic class Other {\n    int use(Inner i) {\n        return i.g();\n    }\n}"),
            ("Top.java", "package test1;\n\npublic class Top {\n    int f;\n    void helper() {\n    }\n    int use(Inner i) {\n        i.priv();\n        return i.h;\n    }\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): the
/// project preference `org.eclipse.jdt.ui.keywordthis` makes the moved body access the fields of
/// the target with `this.` (`StubUtility.useThisForFieldAccess`).
#[test]
fn test_move_instance_method_uses_keyword_this_preference() {
    let Fixture { mut ws, project, uris } = fixture(&[], &[]);
    std::fs::create_dir_all(project.join(".settings")).unwrap();
    std::fs::write(project.join(".settings/org.eclipse.jdt.ls.core.prefs"), "eclipse.preferences.version=1\norg.eclipse.jdt.ui.keywordthis=true\n").unwrap();
    let mut f = Fixture { ws: std::mem::replace(&mut ws, Workspace::new()), project, uris };
    add_unit(&mut f, "test1", "Second.java", "package test1;\n\npublic class Second {\n    public int x;\n    public void foo(int v) {\n    }\n}");
    add_unit(&mut f, "test1", "E.java", "package test1;\n\npublic class E {\n    Second s;\n    public void frob() {\n        s.foo(s.x);\n        int y = s.x;\n    }\n}");
    let changed = move_instance(&mut f, "E.java", "frob() {", "s");
    assert_files(
        &changed,
        &[
            ("E.java", "package test1;\n\npublic class E {\n    Second s;\n}"),
            ("Second.java", "package test1;\n\npublic class Second {\n    public int x;\n    public void foo(int v) {\n    }\n\tpublic void frob(E e) {\n\t    foo(this.x);\n\t    int y = this.x;\n\t}\n}"),
        ],
    );
}

/// Extra scenario, not in upstream `MoveHandlerTest` (output confirmed with `JDTLS_ORACLE=1`): the
/// fatal clash of the method name with the target type names the target type in its context.
#[test]
fn test_move_instance_method_with_the_name_of_the_target_type() {
    let mut f = fixture(
        &[
            ("test1", "Second.java", "package test1;\n\npublic class Second {\n    public void foo() {\n    }\n}"),
            ("test1", "E.java", "package test1;\n\npublic class E {\n    public Second s;\n    public void Second() {\n        s.foo();\n    }\n}"),
        ],
        &[],
    );
    let response = instance_method_response(&mut f, "E.java", "Second() {", "s");
    assert_eq!(
        json!("Failed to move instance method. Reason: <FATALERROR\n\t\nFATALERROR: The method cannot have the same name as its target type 'Second'.\nContext: Second.java [in test1 [in src [in TestProject]]]\n  package test1\n  class Second\n    void foo()\ncode: none\nData: null\n>"),
        response["errorMessage"]
    );
}
