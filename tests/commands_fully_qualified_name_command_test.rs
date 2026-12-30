//! Port of `org.eclipse.jdt.ls.core.internal.commands.FullyQualifiedNameCommandTest`.

mod common;
use common::jdtls::*;
use common::projects::file_uri;
use serde_json::json;

fn assert_name(expected: &str, file: &str, line: u32, character: u32) {
    let mut ws = Workspace::new();
    ws.import_projects(&["maven/salut"]);
    let uri = file_uri(&ws.project_root("foo.bar-salut").join("src/main/java/org/sample").join(file));
    let params = json!({ "textDocument": { "uri": uri }, "position": { "line": line, "character": character } });
    let result = ws.request("workspace/executeCommand", json!({ "command": "java.getFullyQualifiedName", "arguments": [params] }));
    assert_eq!(json!(expected), result);
}

#[test]
fn test_type_fully_qualified_name() {
    assert_name("org.sample.TestJavadoc", "TestJavadoc.java", 2, 16);
}

#[test]
fn test_method_fully_qualified_name() {
    assert_name("org.sample.TestJavadoc.foo", "TestJavadoc.java", 4, 17);
}

#[test]
fn test_field_fully_qualified_name() {
    assert_name("org.sample.TestJavadoc$Inner.test", "TestJavadoc.java", 6, 18);
}

#[test]
fn test_imported_type_fully_qualified_name() {
    assert_name("org.apache.commons.lang3.text.WordUtils", "TestJavadoc.java", 1, 38);
}

#[test]
fn test_package_fully_qualified_name() {
    assert_name("org.sample", "TestJavadoc.java", 0, 12);
}

#[test]
fn test_local_variable_fully_qualified_name() {
    assert_name("org.sample.TestJavadoc.foo.inner", "TestJavadoc.java", 5, 9);
}

#[test]
fn test_annotation_fully_qualified_name() {
    assert_name("java.lang.Deprecated", "CallHierarchyOther.java", 11, 4);
}
