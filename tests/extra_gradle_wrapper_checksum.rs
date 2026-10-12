//! Extra scenarios beyond the upstream suite: `GradleProjectImporter.checkWrapperChecksum`.
//! A project whose `gradle-wrapper.jar` is not a published Gradle wrapper makes the server warn
//! (`window/showMessage`, or the `gradle/checksum/prompt` client command for clients that
//! support it); the `java.imports.gradle.wrapper.checksums` preference allows a checksum.
//! Needs the Gradle environment of `scripts/run-parity-tests.sh` (`jdk21`). Run with
//! `JDTLS_ORACLE=1` to compare against the real jdt.ls.
mod common;

use common::jdtls::{copy_dir, fixtures_dir, Workspace};
use serde_json::{json, Value};
use std::time::Duration;

const FAKE_WRAPPER: &[u8] = b"not a gradle wrapper";

/// SHA-256 of `FAKE_WRAPPER`.
fn fake_checksum() -> String {
    use std::io::Write;
    let mut child = std::process::Command::new("sha256sum")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(FAKE_WRAPPER).unwrap();
    let out = child.wait_with_output().unwrap();
    String::from_utf8(out.stdout).unwrap().split_whitespace().next().unwrap().to_owned()
}

fn workspace_with_fake_wrapper(prompt_support: bool, settings: Value) -> (Workspace, String) {
    let mut ws = common::gradle::workspace();
    if prompt_support {
        ws.init_options["extendedClientCapabilities"]["gradleChecksumWrapperPromptSupport"] = json!(true);
    }
    if !settings.is_null() {
        ws.settings["java"]["imports"] = settings;
    }
    let root = ws.dir.join("gradle/fake-wrapper");
    copy_dir(&fixtures_dir().join("projects/gradle/simple-gradle"), &root);
    let jar = root.join("gradle/wrapper/gradle-wrapper.jar");
    std::fs::write(&jar, FAKE_WRAPPER).unwrap();
    ws.add_root(root);
    (ws, jar.to_string_lossy().into_owned())
}

#[test]
fn unknown_wrapper_jar_is_reported_as_a_message() {
    let (mut ws, jar) = workspace_with_fake_wrapper(false, Value::Null);
    ws.wait_projects_built();
    let message = ws
        .client()
        .recv_until(Duration::from_secs(60), |m| {
            m["method"] == "window/showMessage" && m["params"]["message"].as_str().is_some_and(|t| t.contains("Security Warning"))
        })
        .expect("a wrapper checksum warning");
    let text = message["params"]["message"].as_str().unwrap();
    assert_eq!(message["params"]["type"], json!(1));
    assert!(text.contains(&format!("The gradle wrapper '{jar}' could be malicious")), "{text}");
    assert!(text.contains(&format!("\"sha256\": \"{}\"", fake_checksum())), "{text}");
    assert!(text.contains("java.imports.gradle.wrapper.checksums"), "{text}");
}

#[test]
fn unknown_wrapper_jar_is_reported_as_a_prompt_command() {
    let (mut ws, jar) = workspace_with_fake_wrapper(true, Value::Null);
    ws.wait_projects_built();
    let notify = ws
        .client()
        .recv_until(Duration::from_secs(60), |m| {
            m["method"] == "workspace/notify" && m["params"]["command"] == "gradle/checksum/prompt"
        })
        .expect("a checksum prompt");
    assert_eq!(notify["params"]["arguments"], json!([jar, fake_checksum()]));
}

#[test]
fn allowed_checksum_is_not_reported() {
    let allowed = json!({ "wrapper": { "checksums": [{ "sha256": fake_checksum(), "allowed": true }] } });
    let (mut ws, _) = workspace_with_fake_wrapper(false, json!({ "gradle": allowed }));
    ws.wait_projects_built();
    ws.client().settle(Duration::from_secs(5), Duration::from_secs(40));
    let messages = ws.client().take_notifications("window/showMessage");
    assert!(
        messages.iter().all(|m| !m["params"]["message"].as_str().unwrap_or_default().contains("Security Warning")),
        "{messages:?}"
    );
}

/// `java.project.upgradeGradle` points the wrapper at another Gradle version and returns the
/// path of the rewritten `gradle-wrapper.properties`.
#[test]
fn upgrade_gradle_rewrites_the_wrapper_properties() {
    let mut ws = common::gradle::workspace();
    let project = common::gradle::import_gradle_project(&mut ws, "simple-gradle");
    let uri = ws.project_uri("simple-gradle");
    let result = ws.request(
        "workspace/executeCommand",
        json!({"command": "java.project.upgradeGradle", "arguments": [uri, "8.9"]}),
    );
    let properties = project.join("gradle/wrapper/gradle-wrapper.properties");
    assert_eq!(result, json!(properties.to_string_lossy()));
    let text = std::fs::read_to_string(&properties).unwrap();
    assert!(text.contains("distributionUrl=https\\://services.gradle.org/distributions/gradle-8.9-bin.zip"), "{text}");
    assert!(text.contains("zipStorePath=wrapper/dists"), "{text}");
}
