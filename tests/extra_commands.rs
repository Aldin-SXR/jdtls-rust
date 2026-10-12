//! Extra scenarios beyond the upstream suite: server-level commands and custom requests that
//! jdt.ls registers but that no upstream test exercises. Run with `JDTLS_ORACLE=1` to compare
//! against the real jdt.ls 1.58.0.
mod common;
use common::jdtls::Workspace;
use serde_json::{json, Value};

fn hello() -> Workspace {
    let mut ws = Workspace::new();
    ws.import_projects(&["eclipse/hello"]);
    ws.wait_projects_built();
    ws
}

fn command(ws: &mut Workspace, command: &str, arguments: Value) -> Value {
    ws.request("workspace/executeCommand", json!({"command": command, "arguments": arguments}))
}

/// `java.getTroubleshootingInfo` reports the effective Maven settings and the importers.
#[test]
fn test_troubleshooting_info() {
    let mut ws = hello();
    let info = command(&mut ws, "java.getTroubleshootingInfo", json!([]));
    let home = std::env::var("HOME").unwrap();
    assert_eq!(info["mavenUserSettings"], json!(format!("{home}/.m2/settings.xml")));
    assert_eq!(info["activeImporters"].as_array().unwrap().len(), 4);
    assert!(info["activeImporters"][0].as_str().unwrap().ends_with("GradleProjectImporter"));
    assert!(info.get("gradleJavaHome").is_none());
}

/// `java.decompile` returns the content behind a `jdt://` class-file URI, and an empty string
/// for resources no content provider claims.
#[test]
fn test_decompile_command() {
    let mut ws = hello();
    let uri = ws.class_file_uri("hello", "java.lang.Object");
    let content = command(&mut ws, "java.decompile", json!([uri]));
    let content = content.as_str().expect("string content");
    assert!(content.contains("class Object"), "{content}");
    let file = ws.path_uri("hello/src/java/Foo.java");
    println!("{}", command(&mut ws, "java.decompile", json!([file])));
    println!("{}", command(&mut ws, "java.decompile", json!(["::not a uri"])));
}

/// `skipProjectConfiguration` (extended client capability): the client manages the projects
/// itself, so the server imports none on start.
#[test]
fn test_skip_project_configuration() {
    let mut ws = Workspace::new();
    ws.init_options["extendedClientCapabilities"]["skipProjectConfiguration"] = json!(true);
    ws.import_projects(&["eclipse/hello"]);
    ws.wait_projects_built();
    let projects = command(&mut ws, "java.project.getAll", json!([]));
    assert_eq!(projects, json!([]));
}

/// `java/validateDocument` (notification): the document is validated and its diagnostics are
/// published right away.
#[test]
fn test_validate_document() {
    let mut ws = Workspace::new();
    let root = ws.new_empty_project(&common::jdtls::test_default_options());
    let uri = ws.create_cu(&root, "src", "test", "A.java", "package test;\npublic class A {\n  void m() { int x = \"s\"; }\n}\n");
    ws.open(&uri);
    ws.wait_projects_built();
    ws.client().settle(std::time::Duration::from_secs(2), std::time::Duration::from_secs(20));
    ws.client().notifications.clear();
    ws.client().notify("java/validateDocument", json!({"textDocument": {"uri": uri}}));
    let published = ws
        .client()
        .recv_until(std::time::Duration::from_secs(30), |m| {
            m["method"] == "textDocument/publishDiagnostics" && m["params"]["uri"] == uri
        })
        .expect("diagnostics are published");
    let diagnostics = published["params"]["diagnostics"].as_array().unwrap();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0]["severity"], json!(1));
}

/// Preview features enabled on a release that does not support them: the server sends a
/// `language/eventNotification` of type `PreviewFeaturesNotAllowed` (600) naming the project.
#[test]
fn test_preview_features_not_allowed_event() {
    let mut ws = Workspace::new();
    let mut options = common::jdtls::test_default_options();
    for key in ["compliance", "source", "codegen.targetPlatform"] {
        options.insert(format!("org.eclipse.jdt.core.compiler.{key}"), "17".into());
    }
    options.insert("org.eclipse.jdt.core.compiler.problem.enablePreviewFeatures".into(), "enabled".into());
    let root = ws.new_empty_project(&options);
    ws.create_cu(&root, "src", "test", "A.java", "package test;\npublic class A {}\n");
    ws.wait_projects_built();
    ws.request("java/buildWorkspace", json!(true));
    let c = ws.client();
    let event = c
        .recv_until(std::time::Duration::from_secs(30), |m| {
            m["method"] == "language/eventNotification" && m["params"]["eventType"] == json!(600)
        })
        .expect("PreviewFeaturesNotAllowed event");
    let data = event["params"]["data"].as_array().unwrap();
    assert!(!data.is_empty());
    assert!(data[0]["uri"].as_str().unwrap().starts_with("file:/"), "{data:?}");
    assert!(data[0]["message"].as_str().unwrap().contains("17"), "{data:?}");
}

/// `CodeLensPreferenceChangeListener`: changing the references or implementations code lens
/// preference makes the server send `workspace/codeLens/refresh` to a client that supports it.
#[test]
fn test_code_lens_refresh_on_preference_change() {
    let mut ws = Workspace::new();
    ws.capabilities["workspace"]["codeLens"] = json!({ "refreshSupport": true });
    ws.import_projects(&["eclipse/hello"]);
    ws.wait_projects_built();
    ws.client().server_requests.clear();
    ws.update_settings(json!({ "java": { "referencesCodeLens": { "enabled": false } } }));
    ws.client().settle(std::time::Duration::from_secs(2), std::time::Duration::from_secs(20));
    let refreshes = |ws: &mut Workspace| {
        ws.client().server_requests.iter().filter(|r| r["method"] == "workspace/codeLens/refresh").count()
    };
    assert_eq!(refreshes(&mut ws), 1);
    // The same value again is not a change.
    ws.update_settings(json!({ "java": { "referencesCodeLens": { "enabled": false } } }));
    ws.client().settle(std::time::Duration::from_secs(2), std::time::Duration::from_secs(20));
    assert_eq!(refreshes(&mut ws), 1);
    ws.update_settings(json!({ "java": { "implementationCodeLens": "all" } }));
    ws.client().settle(std::time::Duration::from_secs(2), std::time::Duration::from_secs(20));
    assert_eq!(refreshes(&mut ws), 2);
}
