//! All four upstream ImportOrganizeTest methods. `OrganizeImportsOperation` is
//! exercised through the public `java/organizeImports` request, with the import
//! order installed as `java.completion.importOrder` (upstream sets it on the
//! preferences) and the `IChooseImportQuery` answered by the client command
//! `java.action.organizeImports.chooseImports` (`workspace/executeClientCommand`),
//! whose candidates carry the same data the query receives.
mod common;
use common::jdtls::*;
use serde_json::{json, Value};
use std::path::PathBuf;

/// `setup()`: the maven/quickstart project with the default test options and
/// `number_of_empty_lines_to_preserve=99`.
fn setup() -> (Workspace, PathBuf) {
    let mut ws = Workspace::new();
    ws.import_projects(&["maven/quickstart"]);
    let root = ws.project_root("test-quickstart");
    let mut options = test_default_options();
    options.insert(
        "org.eclipse.jdt.core.formatter.number_of_empty_lines_to_preserve".into(),
        "99".into(),
    );
    ws.set_project_options(&root, &options);
    ws.init_options["extendedClientCapabilities"]["executeClientCommandSupport"] = json!(true);
    (ws, root)
}

/// `requireJUnitSources`: `DependencyUtil.getSources("junit", "junit", "3.8.1")`
/// extracted into the source folder (`addFilesFromJar`).
fn require_junit_sources(root: &std::path::Path) {
    let archive = PathBuf::from(std::env::var("HOME").unwrap())
        .join(".m2/repository/junit/junit/3.8.1/junit-3.8.1-sources.jar");
    assert!(archive.is_file(), "junit-3.8.1-sources.jar not found");
    let target = root.join("src/main/java");
    std::fs::create_dir_all(&target).unwrap();
    let status = std::process::Command::new("unzip")
        .arg("-qo")
        .arg(&archive)
        .arg("-d")
        .arg(&target)
        .status()
        .unwrap();
    assert!(status.success());
}

/// `createOperation`/`setOrganizeImportSettings`: the import order preference.
fn set_import_order(ws: &mut Workspace, order: &[&str]) {
    ws.settings["java"]["completion"] = json!({ "importOrder": order });
}

/// `createQuery(name, choices, nEntries)`: asserts the number of ambiguous
/// types and the number of candidates of each, and selects the candidate whose
/// fully qualified name is `choices[i]`. As upstream, nothing is asserted when
/// the operation finds no ambiguity and never calls the query.
fn install_query(ws: &mut Workspace, name: &'static str, choices: &'static [&str], n_entries: &'static [usize]) {
    ws.client().request_handlers.insert(
        "workspace/executeClientCommand".into(),
        Box::new(move |msg| {
            let selections = msg["params"]["arguments"][1].as_array().unwrap();
            assert_eq!(choices.len(), selections.len(), "{name}-query-nchoices1");
            assert_eq!(n_entries.len(), selections.len(), "{name}-query-nchoices2");
            let mut res = Vec::new();
            for (i, selection) in selections.iter().enumerate() {
                let candidates = selection["candidates"].as_array().unwrap();
                assert_eq!(candidates.len(), n_entries[i], "{name}-query-cnt{i}");
                assert!(!candidates.is_empty(), "{name}-query-setlen{i}");
                let found = candidates
                    .iter()
                    .filter(|c| c["fullyQualifiedName"] == choices[i])
                    .last()
                    .unwrap_or_else(|| panic!("{name}-query-notfound{i}"));
                res.push(found.clone());
            }
            Value::Array(res)
        }),
    );
}

/// `OrganizeImportsOperation.createTextEdit` applied to the unit.
fn organize(ws: &mut Workspace, uri: &str, source: &str) -> String {
    ws.wait_for_background_jobs();
    ws.open(uri);
    let edit = ws.request(
        "java/organizeImports",
        json!({"textDocument": {"uri": uri},
        "range": range(0,0,0,0), "context": {"diagnostics": []}}),
    );
    match edit["changes"][uri].as_array() {
        Some(edits) => apply_edits(source, edits),
        None => source.to_owned(),
    }
}

/// `assertImports`: `cu.getImports()` element names, in order.
fn assert_imports(name: &str, source: &str, imports: &[&str]) {
    let actual: Vec<String> = source
        .lines()
        .filter_map(|l| l.trim().strip_prefix("import "))
        .map(|l| {
            l.trim_end_matches(';')
                .trim()
                .trim_start_matches("static ")
                .trim()
                .to_owned()
        })
        .collect();
    assert_eq!(imports.len(), actual.len(), "{name}-count: {actual:?}");
    for (i, import) in imports.iter().enumerate() {
        assert_eq!(&actual[i], import, "{name}-cmpentries{i}");
    }
}

fn base_test_runner(ws: &mut Workspace, root: &std::path::Path) -> (String, String) {
    // `javaProject.findElement(new Path("junit/runner/BaseTestRunner.java"))`
    let path = root.join("src/main/java/junit/runner/BaseTestRunner.java");
    let source = std::fs::read_to_string(&path).expect("BaseTestRunner.java");
    // `root.createPackageFragment("mytest")` and the colliding TestListener
    // (`createType("public abstract class TestListener {\n}\n")`).
    ws.create_cu(
        root,
        "src/main/java",
        "mytest",
        "TestListener.java",
        "package mytest;\n\npublic abstract class TestListener {\n}\n",
    );
    let uri = common::projects::file_uri(&path);
    (uri, source)
}

#[test]
fn test1() {
    let (mut ws, root) = setup();
    require_junit_sources(&root);
    let (uri, source) = base_test_runner(&mut ws, &root);
    set_import_order(&mut ws, &[]);
    install_query(&mut ws, "BaseTestRunner", &["junit.framework.TestListener"], &[2]);
    let actual = organize(&mut ws, &uri, &source);
    //@formatter:off
    assert_imports("BaseTestRunner.java", &actual, &[
        "java.io.BufferedReader",
        "java.io.File",
        "java.io.FileInputStream",
        "java.io.FileOutputStream",
        "java.io.IOException",
        "java.io.InputStream",
        "java.io.PrintWriter",
        "java.io.StringReader",
        "java.io.StringWriter",
        "java.lang.reflect.InvocationTargetException",
        "java.lang.reflect.Method",
        "java.lang.reflect.Modifier",
        "java.text.NumberFormat",
        "java.util.Properties",
        "junit.framework.AssertionFailedError",
        "junit.framework.Test",
        "junit.framework.TestListener",
        "junit.framework.TestSuite"
    ]);
    //@formatter:on
}

#[test]
fn test1_with_order() {
    let (mut ws, root) = setup();
    require_junit_sources(&root);
    let (uri, source) = base_test_runner(&mut ws, &root);
    set_import_order(&mut ws, &["junit", "java.text", "java.io", "java"]);
    install_query(&mut ws, "BaseTestRunner", &["junit.framework.TestListener"], &[2]);
    let actual = organize(&mut ws, &uri, &source);
    //@formatter:off
    assert_imports("BaseTestRunner.java", &actual, &[
        "junit.framework.AssertionFailedError",
        "junit.framework.Test",
        "junit.framework.TestListener",
        "junit.framework.TestSuite",
        "java.text.NumberFormat",
        "java.io.BufferedReader",
        "java.io.File",
        "java.io.FileInputStream",
        "java.io.FileOutputStream",
        "java.io.IOException",
        "java.io.InputStream",
        "java.io.PrintWriter",
        "java.io.StringReader",
        "java.io.StringWriter",
        "java.lang.reflect.InvocationTargetException",
        "java.lang.reflect.Method",
        "java.lang.reflect.Modifier",
        "java.util.Properties"
    ]);
    //@formatter:on
}

#[test]
fn test_static_imports1() {
    let (mut ws, root) = setup();
    let mut buf = String::new();
    buf.push_str("package pack1;\n");
    buf.push_str("\n");
    buf.push_str("import static java.lang.System.out;\n");
    buf.push_str("\n");
    buf.push_str("public class C {\n");
    buf.push_str("    public int foo() {\n");
    buf.push_str("        out.print(File.separator);\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    let uri = ws.create_cu(&root, "src/main/java", "pack1", "C.java", &buf);
    set_import_order(&mut ws, &["java", "pack", "#java"]);
    install_query(&mut ws, "C", &[], &[]);
    let actual = organize(&mut ws, &uri, &buf);
    let mut buf = String::new();
    buf.push_str("package pack1;\n");
    buf.push_str("\n");
    buf.push_str("import java.io.File;\n");
    buf.push_str("\n");
    buf.push_str("import static java.lang.System.out;\n");
    buf.push_str("\n");
    buf.push_str("public class C {\n");
    buf.push_str("    public int foo() {\n");
    buf.push_str("        out.print(File.separator);\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    assert_eq!(buf, actual);
}

#[test]
fn test_static_imports2() {
    let (mut ws, root) = setup();
    let mut buf = String::new();
    buf.push_str("package pack1;\n");
    buf.push_str("\n");
    buf.push_str("import static java.io.File.*;\n");
    buf.push_str("\n");
    buf.push_str("public class C {\n");
    buf.push_str("    public String foo() {\n");
    buf.push_str("        return pathSeparator + separator + File.separator;\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    let uri = ws.create_cu(&root, "src/main/java", "pack1", "C.java", &buf);
    set_import_order(&mut ws, &["#java.io.File", "java", "pack"]);
    install_query(&mut ws, "C", &[], &[]);
    let actual = organize(&mut ws, &uri, &buf);
    let mut buf = String::new();
    buf.push_str("package pack1;\n");
    buf.push_str("\n");
    buf.push_str("import static java.io.File.pathSeparator;\n");
    buf.push_str("import static java.io.File.separator;\n");
    buf.push_str("\n");
    buf.push_str("import java.io.File;\n");
    buf.push_str("\n");
    buf.push_str("public class C {\n");
    buf.push_str("    public String foo() {\n");
    buf.push_str("        return pathSeparator + separator + File.separator;\n");
    buf.push_str("    }\n");
    buf.push_str("}\n");
    assert_eq!(buf, actual);
}
