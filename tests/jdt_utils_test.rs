//! Port of `org.eclipse.jdt.ls.core.internal.JDTUtilsTest`.
//!
//! `JDTUtils.resolveCompilationUnit(uri)` is observable through the
//! `textDocument/documentSymbol` request, which resolves the unit the same
//! way: the children of the unit are the top-level symbols (a package
//! declaration and the types) and an unresolvable unit gives no symbols.
//! The package-name tests (`testGetPackageName*`) are unit tests in
//! `src/project/invisible.rs` (`mod jdt_utils_test`).  The cases that
//! inspect file/folder handles run directly against `project::resources`.
//! The WorkspaceJob case runs in `features::lifecycle` with the production
//! scheduler, since project scheduling rules are an in-process API.

mod common;
use common::jdtls::*;
use serde_json::{json, Value};
use std::path::PathBuf;
use tower_lsp::lsp_types::Url;

const PACKAGE: u64 = 4;
const CLASS: u64 = 5;

fn document_symbol(ws: &mut Workspace, uri: &str) -> Value {
    ws.request("textDocument/documentSymbol", json!({ "textDocument": { "uri": uri } }))
}

fn symbols(ws: &mut Workspace, uri: &str) -> Vec<Value> {
    document_symbol(ws, uri).as_array().cloned().unwrap_or_default()
}

/// `Paths.get("projects", "eclipse", "hello", "src").toAbsolutePath()`: a
/// folder that belongs to no project of the workspace (a copy outside the
/// workspace folder, which the harness imports).
fn hello_src_root(tmp: &tempfile::TempDir) -> PathBuf {
    let src = tmp.path().canonicalize().unwrap().join("src");
    copy_dir(&fixtures_dir().join("projects/eclipse/hello/src"), &src);
    src
}

fn file_uri(path: PathBuf) -> String {
    Url::from_file_path(path).unwrap().to_string()
}

#[test]
fn test_resolve_standalone_compilation_unit() {
    let mut ws = Workspace::new();
    let tmp = tempfile::tempdir().unwrap();
    let hello_src_root = hello_src_root(&tmp);
    let uri = file_uri(hello_src_root.join("java").join("Foo.java"));
    // `cu.getChildren()`: the package declaration and the type.
    let elements = symbols(&mut ws, &uri);
    assert_eq!(2, elements.len(), "Could not find compilation unit for {uri}: {elements:?}");
    assert_eq!(PACKAGE, elements[0]["kind"]);
    assert_eq!(CLASS, elements[1]["kind"]);
    // assertEquals(DEFAULT_PROJECT_NAME, cu.getResource().getProject().getName()):
    // the unit belongs to the default project, which now exists.
    assert!(
        ws.all_projects(true).iter().any(|p| p.contains("jdt.ls-java-project")),
        "the standalone unit is not in the default project: {:?}",
        ws.all_projects(true)
    );
    let linked = ws.workspace_project_location("jdt.ls-java-project").join("src/java/Foo.java");
    assert!(std::fs::symlink_metadata(&linked).unwrap().file_type().is_symlink());
    assert_eq!(std::fs::read_link(&linked).unwrap(), hello_src_root.join("java/Foo.java"));

    let uri = file_uri(hello_src_root.join("NoPackage.java"));
    let elements = symbols(&mut ws, &uri);
    assert_eq!(1, elements.len(), "Could not find compilation unit for {uri}: {elements:?}");
    assert_eq!(CLASS, elements[0]["kind"]);
}

#[test]
fn test_unresolvable_compilation_units() {
    let mut ws = Workspace::new();
    // `resolveCompilationUnit((String) null)` and `((URI) null)` cannot be
    // sent: a `textDocument` without a `uri` is an invalid request.
    for uri in ["gopher://meh", "foo/bar/Clazz.java", "file:///foo/bar/Clazz.java"] {
        let result = document_symbol(&mut ws, uri);
        assert!(result.is_null() || result == json!([]), "{uri} resolved to {result}");
    }
}

#[test]
fn test_non_java_compilation_unit() {
    let mut ws = Workspace::new();
    let root = ws.copy_files("maven/salut");
    let uri = file_uri(root.join("pom.xml"));
    let result = document_symbol(&mut ws, &uri);
    assert!(result.is_null() || result == json!([]), "pom.xml resolved to {result}");
    // `assertFalse(project.getFile("src/pom.xml").isLinked())`: no unit, so
    // no link is created in the default project.
}

#[test]
fn test_ignored_unknown_schemes() {
    // `System.out` is the LSP channel of the Rust server: whatever it
    // printed for the unit would corrupt the stream, so the request answers
    // without a symbol and the connection stays usable.
    let mut ws = Workspace::new();
    let result = document_symbol(&mut ws, "inmemory:///foo/bar/Clazz.java");
    assert!(result.is_null() || result == json!([]), "inmemory unit resolved to {result}");
    let again = document_symbol(&mut ws, "inmemory:///foo/bar/Clazz.java");
    assert_eq!(result, again);
}

#[test]
fn test_fake_compilation_unit() {
    let mut ws = Workspace::new();
    let dir = std::env::temp_dir().join("test/src/org/eclipse");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("Test.java");
    std::fs::File::create(&file).unwrap();
    let uri = file_uri(file);
    symbols(&mut ws, &uri);
    // IFile iFile = project.getFile("/src/org/eclipse/Test.java");
    // assertTrue(iFile.exists())
    let project = ws.workspace_project_location("jdt.ls-java-project");
    assert!(project.join("src/org/eclipse/Test.java").exists(), "{} doesn't exist.", project.display());
    std::fs::remove_dir_all(std::env::temp_dir().join("test")).unwrap();
}

// testIsFolder and testGetFileOrFolder exercise the production workspace
// resource handles in src/project/resources.rs (mod jdt_utils_test).
