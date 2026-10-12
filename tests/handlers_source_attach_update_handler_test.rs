//! Port of `org.eclipse.jdt.ls.core.internal.handlers.SourceAttachUpdateHandlerTest`.
//!
//! The mocked `JavaClientConnection.sendEventNotification` is the
//! `language/eventNotification` the client receives; the handler is
//! registered by the server itself. `SourceAttachmentCommand.updateSourceAttachment`
//! is `java.project.updateSourceAttachment`.

mod common;
use common::jdtls::*;
use serde_json::{json, Value};
use std::time::Duration;

const CLASS_FILE_URI: &str = "jdt://contents/foo.jar/foo/bar.java?%3Dsource-attachment%2Ffoo.jar%3Cfoo%28bar.class";
/// `EventType.SourceInvalidated`.
const SOURCE_INVALIDATED: u32 = 500;

#[test]
fn attach_source() {
    let mut ws = Workspace::new();
    ws.import_projects(&["eclipse/source-attachment"]);
    let source = ws.project_root("source-attachment").join("foo-sources.jar");
    assert!(source.exists());
    let attributes = json!({ "sourceAttachmentPath": source.to_str().unwrap(), "sourceAttachmentEncoding": "UTF-8" });
    let request = json!({ "classFileUri": CLASS_FILE_URI, "attributes": attributes }).to_string();

    // `attachListener.addElementChangeListener()`: the server's listener is live once it is ready.
    ws.wait_projects_built();
    // `reset(connection)`
    ws.client().settle(Duration::from_secs(2), Duration::from_secs(30));
    ws.client().take_notifications("language/eventNotification");

    let update_result = ws.request(
        "workspace/executeCommand",
        json!({ "command": "java.project.updateSourceAttachment", "arguments": [request] }),
    );
    assert!(!update_result.is_null());
    assert!(update_result.get("errorMessage").is_none_or(Value::is_null), "{update_result}");

    ws.client().settle(Duration::from_secs(3), Duration::from_secs(60));
    // Only the `SourceAttachUpdateHandler` listens on the mocked connection upstream; the
    // real client also gets the ClasspathUpdated (100) event of the rewritten `.classpath`.
    let events: Vec<Value> = ws
        .client()
        .take_notifications("language/eventNotification")
        .into_iter()
        .filter(|e| e["params"]["eventType"] == json!(SOURCE_INVALIDATED))
        .collect();
    // `verify(connection, times(1)).sendEventNotification(..)`
    assert_eq!(1, events.len(), "{events:#?}");
    let params = &events[0]["params"];
    assert_eq!(json!(SOURCE_INVALIDATED), params["eventType"]);
    // `((SourceInvalidatedEvent) data).contains(packageRoot, false)`: the root of
    // foo.jar is listed and was not auto-downloaded.
    let affected = params["data"]["affectedRootPaths"].as_object().expect("affectedRootPaths");
    let (_, auto_downloaded) = affected
        .iter()
        .find(|(path, _)| path.ends_with("foo.jar"))
        .unwrap_or_else(|| panic!("foo.jar is not an affected root: {affected:?}"));
    assert_eq!(&json!(false), auto_downloaded);
}
