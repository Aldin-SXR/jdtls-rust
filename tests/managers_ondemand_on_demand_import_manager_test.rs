//! Port of `org.eclipse.jdt.ls.core.internal.managers.ondemand.OnDemandImportManagerTest`:
//! the parts that a client can see. This server keeps no projects between sessions, so the
//! tests that close the projects of an earlier session have no counterpart.

mod common;

use common::jdtls::*;
use common::projects::names_of;
use serde_json::json;

#[test]
fn test_not_active_by_default() {
    let mut ws = Workspace::new();
    ws.import_projects(&["maven/salut"]);
    assert_eq!(vec!["foo.bar-salut"], names_of(&mut ws));
}

#[test]
fn test_initialize() {
    let mut ws = Workspace::new();
    ws.settings = json!({ "java": { "import": { "mode": "ondemand" } } });
    ws.import_projects(&["maven/salut"]);
    ws.wait_for_background_jobs();
    assert!(names_of(&mut ws).is_empty());
}
