//! Port of `org.eclipse.jdt.ls.core.internal.handlers.ConfigurationHandlerTest`.
//!
//! `ConfigurationHandler.getFormattingOptions(uri)` is internal; its only
//! caller is `CodeActionHandler.getCodeActionCommands`, which asks the client
//! for `java.format.tabSize` / `java.format.insertSpaces` through
//! `workspace/configuration`. When the client does not support that request,
//! `getFormattingOptions` returns `null`, i.e. the server never sends it.

mod common;
use common::jdtls::{range, test_default_options, Workspace};
use serde_json::json;

#[test]
fn test_get_configuration_when_it_is_not_supported() {
    let mut ws = Workspace::new();
    // `clientPreferences.isWorkspaceConfigurationSupported()` -> false
    ws.capabilities["workspace"]["configuration"] = json!(false);
    let project = ws.new_empty_project(&test_default_options());
    let uri = ws.create_cu(&project, "src", "test1", "E.java", "package test1;\npublic class E {\n}\n");
    ws.open(&uri);

    let result = ws.request(
        "textDocument/codeAction",
        json!({ "textDocument": { "uri": uri }, "range": range(1, 13, 1, 13), "context": { "diagnostics": [] } }),
    );
    assert!(result.is_array(), "{result}");
    assert!(
        ws.client().take_server_requests("workspace/configuration").is_empty(),
        "the server must not send workspace/configuration to a client that does not support it"
    );
}
