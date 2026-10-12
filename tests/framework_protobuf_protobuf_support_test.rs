//! Port of `org.eclipse.jdt.ls.core.internal.framework.protobuf.ProtobufSupportTest`.
//!
//! `preferences.setProtobufSupportEnabled(true)` is the
//! `java.jdt.ls.protobufSupport.enabled` setting;
//! `clientRequests.get("sendActionableNotification")` the
//! `language/actionableNotification` notifications the client received;
//! `ProtobufSupport.generateProtobufSources(projectNames, monitor)` the
//! `java.protobuf.generateSources` command. `onDidProjectsImported` runs when
//! the projects have been imported, so the explicit call of the upstream test
//! is covered by the import itself.

mod common;

use common::gradle::*;
use common::jdtls::*;
use serde_json::json;
use std::time::Duration;

/// `setUp()`: protobuf support is enabled.
fn protobuf_workspace() -> Workspace {
    let mut ws = workspace();
    ws.settings["java"]["jdt"] = json!({ "ls": { "protobufSupport": { "enabled": true } } });
    ws
}

#[test]
fn test_after_imports_for_protobuf() {
    let mut ws = protobuf_workspace();
    import_gradle_project(&mut ws, "protobuf");

    ws.wait_for_background_jobs();
    ws.client().settle(Duration::from_secs(2), Duration::from_secs(30));

    let notifications: Vec<_> = ws
        .client()
        .notifications
        .iter()
        .filter(|n| n["method"] == "language/actionableNotification")
        .cloned()
        .collect();
    assert_eq!(1, notifications.len(), "{notifications:#?}");
}

#[test]
fn test_generate_protobuf_sources() {
    let mut ws = protobuf_workspace();
    let project = import_gradle_project(&mut ws, "protobuf");
    let name = "protobuf";

    ws.execute("java.protobuf.generateSources", vec![json!([name])]);

    ws.wait_for_background_jobs();

    assert!(project.join("build/extracted-protos").exists());
}
