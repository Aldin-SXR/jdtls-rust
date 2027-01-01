//! Port of `org.eclipse.jdt.ls.core.internal.handlers.ReferencesHandlerTest`.
//!
//! Upstream builds the handler with a fresh `PreferenceManager` mock, so
//! `isClientSupportsClassFileContent()` is `false` unless a test enables it.

mod common;
use common::jdtls::{range, Workspace};
use serde_json::{json, Value};

fn setup() -> Workspace {
    let mut ws = Workspace::new();
    ws.import_projects(&["eclipse/hello"]);
    ws.init_options = json!({ "extendedClientCapabilities": { "classFileContentsSupport": false } });
    ws
}

fn with_class_file_support(ws: &mut Workspace) {
    ws.init_options = json!({ "extendedClientCapabilities": { "classFileContentsSupport": true } });
}

fn find_references(ws: &mut Workspace, uri: &str, line: u32, character: u32, include_declaration: bool) -> Vec<Value> {
    let result = ws.request(
        "textDocument/references",
        json!({
            "textDocument": { "uri": uri },
            "position": { "line": line, "character": character },
            "context": { "includeDeclaration": include_declaration }
        }),
    );
    assert!(!result.is_null(), "findReferences should not return null");
    result.as_array().cloned().unwrap_or_default()
}

#[test]
fn test_empty() {
    let mut ws = setup();
    let references = find_references(&mut ws, "/foo/bar", 1, 1, false);
    assert!(references.is_empty(), "references are not empty");
}

#[test]
fn test_reference() {
    let mut ws = setup();
    let uri = ws.path_uri("eclipse/hello/src/java/Foo2.java");
    let references = find_references(&mut ws, &uri, 5, 16, false);
    assert_eq!(1, references.len(), "{references:?}");
    let referee_uri = ws.path_uri("eclipse/hello/src/java/Foo3.java");
    assert_eq!(referee_uri, references[0]["uri"]);
}

#[test]
fn test_include_accessors() {
    let mut ws = setup();
    let uri = ws.path_uri("eclipse/hello/src/org/ref/Apple.java");
    ws.update_settings(json!({ "java": { "references": { "includeAccessors": false } } }));
    let references = find_references(&mut ws, &uri, 3, 18, false);
    assert_eq!(3, references.len(), "{references:?}");
    ws.update_settings(json!({ "java": { "references": { "includeAccessors": true } } }));
    let references = find_references(&mut ws, &uri, 3, 18, false);
    assert_eq!(5, references.len(), "{references:?}");
    assert_eq!(ws.path_uri("eclipse/hello/src/org/ref/Apple.java"), references[0]["uri"]);
    assert_eq!(ws.path_uri("eclipse/hello/src/org/ref/Test.java"), references[4]["uri"]);
}

#[test]
fn test_enum_in_class_file() {
    let mut ws = setup();
    with_class_file_support(&mut ws);
    ws.import_projects(&["eclipse/reference"]);
    let file_uri = ws.class_file_uri("reference", "org.sample.Foo");
    let references = find_references(&mut ws, &file_uri, 5, 6, false);
    assert_eq!(2, references.len(), "{references:?}");
    let referee_uri = ws.path_uri("eclipse/reference/src/org/reference/Main.java");
    assert_eq!(referee_uri, references[0]["uri"]);
    assert_eq!(file_uri, references[1]["uri"]);
}

// https://github.com/redhat-developer/vscode-java/issues/2227
#[test]
fn test_potential_match() {
    let mut ws = setup();
    with_class_file_support(&mut ws);
    ws.import_projects(&["eclipse/reference"]);
    let uri = ws.path_uri("eclipse/reference/src/org/reference/User.java");
    let references = find_references(&mut ws, &uri, 1, 15, false);
    assert_eq!(0, references.len(), "{references:?}");
}

// https://github.com/eclipse/eclipse.jdt.ls/issues/2148
#[test]
fn test_declaration_in_references() {
    let mut ws = setup();
    ws.import_projects(&["eclipse/reference"]);
    let uri = ws.path_uri("eclipse/reference/src/org/reference/Main.java");
    let references = find_references(&mut ws, &uri, 12, 22, true);
    assert_eq!(2, references.len(), "{references:?}");
    assert_eq!(range(12, 20, 12, 32), references[0]["range"]);
    assert_eq!(range(14, 15, 14, 25), references[1]["range"]);
}

// https://github.com/eclipse/eclipse.jdt.ls/issues/2405
#[test]
fn test_references_in_jre() {
    let mut ws = setup();
    ws.use_upstream_test_jdk("hello");
    with_class_file_support(&mut ws);
    let uri = ws.class_file_uri("hello", "java.lang.System");
    // `System.out` declaration in the System class file.
    let contents = ws.request("java/classFileContents", json!({ "uri": uri }));
    let line = contents.as_str().unwrap().lines().position(|l| l.contains("public static final PrintStream out")).unwrap() as u32;
    let references = find_references(&mut ws, &uri, line, 37, false);
    let location = references
        .iter()
        .find(|r| r["uri"].as_str().unwrap().starts_with("jdt://contents/rtstubs.jar/java.lang/System.class"));
    assert!(location.is_some());
}

#[test]
fn test_project_only_search_scope() {
    let mut ws = setup();
    with_class_file_support(&mut ws);
    ws.import_projects(&["eclipse/reference"]);
    ws.update_settings(json!({ "java": { "search": { "scope": "projectOnly" } } }));
    let uri = ws.class_file_uri("reference", "org.sample.Foo");
    let references = find_references(&mut ws, &uri, 5, 6, false);
    assert_eq!(1, references.len(), "{references:?}");
    assert_eq!(ws.path_uri("eclipse/reference/src/org/reference/Main.java"), references[0]["uri"]);
}

/// References in a library without attached source are those of jdt.ls: the
/// occurrences, in the decompiled class, of each declared member that matches.
/// The expected answers were recorded from jdt.ls 1.64.0 (`lib-src` is the
/// source of `lib.jar`).
#[test]
fn library_without_source_reports_declared_members() {
    let mut ws = setup();
    with_class_file_support(&mut ws);
    ws.import_projects(&["eclipse/sourceless-library"]);
    let uri = ws.path_uri("eclipse/sourceless-library/src/a/A.java");
    let mut library = |line: u32, character: u32, include_declaration: bool| -> Vec<(String, [u64; 4])> {
        find_references(&mut ws, &uri, line, character, include_declaration)
            .iter()
            .filter(|location| location["uri"].as_str().unwrap().starts_with("jdt://"))
            .map(|location| {
                let uri = location["uri"].as_str().unwrap();
                let class = uri.rsplit("%28").next().unwrap().trim_end_matches(".class").to_owned();
                let at = |end: &str, part: &str| location["range"][end][part].as_u64().unwrap();
                (class, [at("start", "line"), at("start", "character"), at("end", "line"), at("end", "character")])
            })
            .collect()
    };
    let expected = |items: &[(&str, [u64; 4])]| items.iter().map(|(c, r)| (c.to_string(), *r)).collect::<Vec<_>>();

    // Box<String>: members with other type arguments do not match.
    assert_eq!(expected(&[
        ("Box", [49, 32, 49, 36]), ("Box", [9, 15, 9, 20]), ("Box", [10, 7, 10, 10]),
        ("StringBox", [29, 8, 29, 11]), ("Other", [27, 19, 27, 22]), ("Other", [9, 15, 9, 16]),
    ]), library(4, 5, false));
    // Box.area: overridden in its own package and in lib.sub, which is not reported.
    assert_eq!(expected(&[
        ("Box", [32, 15, 32, 19]), ("Box", [34, 11, 34, 15]),
        ("StringBox", [25, 15, 25, 19]), ("StringBox", [32, 11, 32, 15]),
    ]), library(12, 85, true));
    // A member of a nested type whose parameter jdt.ls cannot match in the text.
    assert_eq!(expected(&[("Box$Node", [0, 0, 0, 0])]), library(12, 190, true));
    // A field.
    assert_eq!(expected(&[
        ("StringBox", [8, 17, 8, 22]), ("StringBox", [17, 18, 17, 23]), ("StringBox", [21, 11, 21, 16]),
    ]), library(12, 133, true));
}
