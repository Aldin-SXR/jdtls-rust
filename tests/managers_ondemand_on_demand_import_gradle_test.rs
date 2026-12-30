//! Port of `org.eclipse.jdt.ls.core.internal.managers.ondemand.OnDemandImportGradleTest`.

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

const CLIENT: &str = "client/src/main/java/Client.java";

#[test]
fn test_try_on_demand_import_gradle() {
    let (mut ws, root) = on_demand("gradle/multi-module");
    ws.wait_for_background_jobs();
    assert!(names_of(&mut ws).is_empty());
    ws.open(&file_uri(&root.join(CLIENT)));
    ws.wait_for_background_jobs();
    let names = names_of(&mut ws);
    assert!(names.contains(&"client".to_owned()), "{names:?}");
    // The siblings of the root synchronization are closed again.
    assert!(!names.contains(&"server".to_owned()), "{names:?}");
}

#[test]
fn test_try_on_demand_import_gradle_already_imported() {
    let (mut ws, root) = on_demand("gradle/multi-module");
    let uri = file_uri(&root.join(CLIENT));
    ws.open(&uri);
    ws.wait_for_background_jobs();
    let first = names_of(&mut ws);
    ws.client().notify("textDocument/didClose", json!({ "textDocument": { "uri": uri } }));
    ws.open(&uri);
    ws.wait_for_background_jobs();
    assert_eq!(first, names_of(&mut ws));
}

#[test]
fn test_try_on_demand_import_gradle_unknown_file() {
    let (mut ws, _root) = on_demand("gradle/multi-module");
    let outside = ws.external_dir().join("Foo.java");
    std::fs::write(&outside, "class Foo {}").unwrap();
    ws.open(&file_uri(&outside));
    ws.wait_for_background_jobs();
    assert!(!names_of(&mut ws).contains(&"client".to_owned()));
}
