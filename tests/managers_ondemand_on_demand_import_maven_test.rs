//! Port of `org.eclipse.jdt.ls.core.internal.managers.ondemand.OnDemandImportMavenTest`:
//! `tryOnDemandImport` runs when a file is opened.

mod common;

use common::jdtls::*;
use common::projects::{file_uri, names_of};
use serde_json::json;
use std::path::PathBuf;

/// `manager.initialize(root)` for a copy of `folder`.
fn on_demand(folder: &str) -> (Workspace, PathBuf) {
    let mut ws = Workspace::new();
    ws.settings = json!({ "java": { "import": { "mode": "ondemand" } } });
    ws.import_projects(&[folder]);
    let root = ws.dir.join(folder);
    (ws, root)
}

const FOO: &str = "src/main/java/org/sample/Bar.java";

#[test]
fn test_try_on_demand_import_maven() {
    let (mut ws, root) = on_demand("maven/salut");
    ws.wait_for_background_jobs();
    assert!(names_of(&mut ws).is_empty(), "{:?}", names_of(&mut ws));
    ws.open(&file_uri(&root.join(FOO)));
    ws.wait_for_background_jobs();
    assert_eq!(vec!["foo.bar-salut"], names_of(&mut ws));
}

#[test]
fn test_try_on_demand_import_already_imported() {
    let (mut ws, root) = on_demand("maven/salut");
    for file in [FOO, "src/main/java/org/sample/TestJavadoc.java"] {
        ws.open(&file_uri(&root.join(file)));
        ws.wait_for_background_jobs();
        assert_eq!(vec!["foo.bar-salut"], names_of(&mut ws));
    }
}

#[test]
fn test_try_on_demand_import_unknown_file() {
    let (mut ws, _root) = on_demand("maven/salut");
    let outside = ws.external_dir().join("Foo.java");
    std::fs::write(&outside, "class Foo {}").unwrap();
    ws.open(&file_uri(&outside));
    ws.wait_for_background_jobs();
    assert!(!names_of(&mut ws).contains(&"foo.bar-salut".to_owned()));
}

#[test]
fn test_try_on_demand_import_not_active() {
    let mut ws = Workspace::new();
    ws.import_projects(&["maven/salut"]);
    // The normal import does not wait for a file.
    assert_eq!(vec!["foo.bar-salut"], names_of(&mut ws));
}

#[test]
fn test_qualified_names_across_separate_imports() {
    let (mut ws, root) = on_demand("maven/multimodule-same-artifacts");
    let java = |dir: PathBuf| -> PathBuf {
        let mut stack = vec![dir];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()) {
                if entry.is_dir() { stack.push(entry) } else if entry.extension().is_some_and(|e| e == "java") { return entry }
            }
        }
        panic!("no Java file");
    };
    for project in ["project-one", "project-two"] {
        let module = std::fs::read_dir(root.join(project)).unwrap().map(|e| e.unwrap().path()).find(|p| p.join("pom.xml").is_file()).unwrap_or(root.join(project));
        ws.open(&file_uri(&java(module)));
        ws.wait_for_background_jobs();
    }
    let names = names_of(&mut ws);
    for name in ["com.example.one-my-app", "com.example.two-my-app"] {
        assert!(names.iter().any(|n| n == name), "{names:?}");
    }
}
