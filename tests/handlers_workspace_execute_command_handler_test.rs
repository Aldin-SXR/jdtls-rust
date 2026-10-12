//! Port of `org.eclipse.jdt.ls.core.internal.handlers.WorkspaceExecuteCommandHandlerTest`.
//!
//! The cases that call the delegate command handlers the jdt.ls test plug-in
//! contributes (`testcommand1`, `dup`, ...) are unit tests in
//! `src/features/execute_command.rs`; `testRegistryEventListener` installs real
//! Equinox extension bundles through `java.reloadBundles` and checks their commands.

mod common;
use common::jdtls::*;
use serde_json::json;
use std::time::{Duration, Instant};

#[test]
fn test_execute_command_nonexisting_command() {
    let mut ws = Workspace::new();
    let resp = ws.client().request_response(
        "workspace/executeCommand",
        json!({ "command": "testcommand.not.existing", "arguments": ["hello", "world"] }),
    );
    let ex = &resp["error"];
    assert_eq!("No delegateCommandHandler for testcommand.not.existing", ex["message"], "{resp}");
    // ResponseErrorCode.MethodNotFound
    assert_eq!(-32601, ex["code"]);
}

// The other cases call the delegate command handlers of the jdt.ls test
// plug-in; they are unit tests of the registry in
// `src/features/execute_command.rs`.

/// Whether `workspace/executeCommand` finds a delegate command handler for `command`
/// (`WorkspaceExecuteCommandHandler.getAllCommands().contains(command)`), waiting up
/// to 30 seconds for the extension registry to reach `expected`.
fn command_registered(ws: &mut Workspace, command: &str, expected: bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let resp = ws.client().request_response("workspace/executeCommand", json!({ "command": command, "arguments": [] }));
        let registered = !resp["error"]["message"].as_str().is_some_and(|m| m.starts_with("No delegateCommandHandler for"));
        if registered == expected || Instant::now() > deadline {
            return registered;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[test]
fn test_registry_event_listener() {
    let mut ws = Workspace::new();
    ws.client();
    let bundle1 = fixtures_dir().join("testresources").join("jdt.ls.extension-0.0.1.jar");
    let bundle2 = fixtures_dir().join("testresources").join("jdt.ls.extension-0.0.2.jar");

    // `loadBundles(List.of(getBundle("testresources", "jdt.ls.extension-0.0.1.jar")))`
    let loaded = ws.execute("java.reloadBundles", vec![json!([bundle1.to_str().unwrap()])]);
    assert_eq!(json!(true), loaded);
    // The bundle is started once its `Activator` class is loaded (the extension handler
    // answers), and its commands are registered with the delegate command handlers.
    assert!(command_registered(&mut ws, "jdt.ls.extension.command1", true));
    assert!(command_registered(&mut ws, "jdt.ls.extension.command2", true));

    // `loadBundles(List.of(getBundle("testresources", "jdt.ls.extension-0.0.2.jar")))`
    let loaded = ws.execute("java.reloadBundles", vec![json!([bundle2.to_str().unwrap()])]);
    assert_eq!(json!(true), loaded);
    assert!(command_registered(&mut ws, "jdt.ls.extension.command2", true));
    assert!(command_registered(&mut ws, "jdt.ls.extension.command3", true));
    assert!(!command_registered(&mut ws, "jdt.ls.extension.command1", false));
}
