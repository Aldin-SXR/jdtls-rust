//! Port of `org.eclipse.jdt.ls.core.internal.javafx.JavaFXTest`.
//!
//! "Test requires Java 8 in toolchains.xml": the upstream test looks for a
//! `JavaSE-1.8` VM that bundles JavaFX. Here that is the
//! `java.configuration.runtimes` entry for `JavaSE-1.8` pointing at a JDK 8
//! with JavaFX (`$JAVAFX_JDK8_HOME`, default `~/.local/jdks/jdk8`);
//! `java8env.setDefaultVM(java8DefaultVm)` is pointing `JavaSE-1.8` back at the
//! plain JDK 8 `~/.local/jdks/jdk8` (a configured runtime stays registered when
//! it is removed from the settings, so the environment has to be repointed).
//! The test is skipped (`assumeFalse(java8vm == null)`) without a JDK 8 that bundles JavaFX.

mod common;

use common::jdtls::*;
use common::projects::*;
use serde_json::json;
use std::path::PathBuf;

/// The JDK 8 that `JavaSE-1.8` is configured with.
fn java8_home() -> Option<PathBuf> {
    let home = std::env::var("JAVAFX_JDK8_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap()).join(".local/jdks/jdk8"));
    // "Test requires Java 8 in toolchains.xml": the JDK 8 must bundle JavaFX
    // (`jre/lib/ext/jfxrt.jar`), like upstream's `java8vm` lookup.
    (home.join("bin/java").exists() && home.join("jre/lib/ext/jfxrt.jar").exists()).then_some(home)
}

#[test]

fn test_java_fx() {
    let name = "java8fx";
    let Some(java8_home) = java8_home() else {
        // Assumptions.assumeFalse(java8vm == null, "JavaSE-1.8 VM is not found, skipping test")
        eprintln!("JavaSE-1.8 VM is not found, skipping test");
        return;
    };
    let mut ws = Workspace::new();
    // Import JavaFX project and checks it compiles without errors
    ws.settings = json!({ "java": { "configuration": { "runtimes": [
        { "name": "JavaSE-1.8", "path": java8_home, "default": true }
    ] } } });
    ws.import_projects(&[&format!("eclipse/{name}")]);
    let project = ws.dir.join("eclipse").join(name);
    ws.assert_no_errors(&project);

    // JavaRuntime.setDefaultVMInstall(defaultJRE, monitor, true); java8env.setDefaultVM(java8DefaultVm)
    let plain_java8 = PathBuf::from(std::env::var("HOME").unwrap()).join(".local/jdks/jdk8");
    ws.update_settings(json!({ "java": { "configuration": { "runtimes": [
        { "name": "JavaSE-1.8", "path": plain_java8, "default": true }
    ] } } }));
    ws.wait_for_background_jobs();
    let errors = ws.error_markers(&project);
    assert_ne!(0, errors.len());
    let errors_str = markers_to_string(&errors);
    assert!(
        errors_str.contains("javafx cannot be resolved"),
        "Unexpected errors:\n {errors_str}"
    );
}
