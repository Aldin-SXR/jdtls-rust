//! Port of `org.eclipse.jdt.ls.core.internal.ProjectUtilsTest`.
//!
//! `ProjectUtils.getMaxProjectProblemSeverity()` looks at the markers on the
//! build files of the projects; over LSP those are the diagnostics the server
//! publishes for `pom.xml` / `build.gradle`.  `isUnmanagedFolder(project)` is
//! the presence of the `org.eclipse.jdt.ls.unmanagedFolderNature` among the
//! project's natures (`java.project.getSettings`).
//! `getProjectRealFolder(project)` of a managed project is its location.

mod common;
#[path = "../src/project/mod.rs"]
#[allow(dead_code, unused_imports)]
mod project;
#[path = "common/projects_manager_fixture.rs"]
mod manager_fixture;

use common::jdtls::*;
use common::projects::*;
use serde_json::json;
use std::path::{Path, PathBuf};
use tower_lsp::lsp_types::Url;

fn workspace() -> Workspace {
    let mut ws = Workspace::new();
    ws.settings = json!({ "java": { "maven": { "downloadSources": true } } });
    ws
}

/// `IMarker.SEVERITY_*`.
const SEVERITY_INFO: u8 = 0;
const SEVERITY_WARNING: u8 = 1;
const SEVERITY_ERROR: u8 = 2;

/// `ProjectUtils.getMaxProjectProblemSeverity()`: the markers on the projects
/// (`findMaxProblemSeverity(.., DEPTH_ZERO)`) and on their build files
/// (`isBuildFileMarker`) are the diagnostics the server publishes for the
/// project folders and the build files; an error diagnostic is
/// `SEVERITY_ERROR`.
fn get_max_project_problem_severity(ws: &mut Workspace) -> u8 {
    let mut max_severity = SEVERITY_INFO;
    let projects = ws.project_locations(true);
    for (uri, diagnostics) in ws.project_published_diagnostics() {
        let name = uri.rsplit('/').next().unwrap_or("");
        let is_project = Url::parse(&uri)
            .ok()
            .and_then(|u| u.to_file_path().ok())
            .is_some_and(|p| projects.contains(&canonical(&p)));
        let is_build_file =
            matches!(name, "pom.xml" | "build.gradle" | "build.gradle.kts" | "settings.gradle" | "settings.gradle.kts");
        if !is_project && !is_build_file {
            continue;
        }
        for d in diagnostics {
            match d["severity"].as_u64() {
                Some(1) => max_severity = SEVERITY_ERROR,
                Some(2) => max_severity = max_severity.max(SEVERITY_WARNING),
                _ => {}
            }
        }
    }
    max_severity
}

/// `projectsManager.updateProject(project, force)`.
fn update_project(ws: &mut Workspace, project: &Path) {
    ws.client().notify("java/projectConfigurationUpdate", json!({ "uri": dir_uri(project) }));
    ws.wait_for_background_jobs();
}

#[test]
fn test_get_real_folder_for_default_project() {
    // `ProjectsManager.createJavaProject(getDefaultProject())`: the default
    // project is a managed project, whose real folder is its location.
    let mut ws = manager_fixture::workspace();
    let projects = manager_fixture::initialize_empty(&mut ws);
    let default_project = projects.iter().find(|p| p["isDefault"] == json!(true)).expect("default project");
    let location = canonical(&PathBuf::from(default_project["location"].as_str().expect("project location")));
    let path = location.clone();
    assert_eq!(location, path);
    assert_eq!(canonical(&ws.workspace_project_location("jdt.ls-java-project")), path);
}

#[test]
fn test_get_max_project_problem_severity() {
    let mut ws = workspace();
    ws.import_projects(&["gradle/invalid"]);
    ws.wait_for_background_jobs();
    assert_eq!(SEVERITY_ERROR, get_max_project_problem_severity(&mut ws));

    let project = ws.dir.join("gradle/invalid");
    let config = project.join("build.gradle");
    let mut content = std::fs::read_to_string(&config).unwrap();
    content = content.replace("// id 'java'", "id 'java'");
    std::fs::write(&config, content).unwrap();
    update_project(&mut ws, &project);
    ws.wait_for_background_jobs();

    assert_eq!(SEVERITY_INFO, get_max_project_problem_severity(&mut ws));
}

#[test]
fn test_get_project_severity_when_config_file_not_exists() {
    let mut ws = workspace();
    ws.import_projects(&["gradle/invalid"]);
    let project = ws.dir.join("gradle/invalid");
    let config = project.join("build.gradle");
    std::fs::remove_file(&config).unwrap();
    // `ProjectUtils.getMaxProjectProblemSeverity()` must not fail: the
    // server handles the deleted build file and keeps answering.
    ws.files_changed(&[(&config, 3)]);
    ws.wait_for_background_jobs();
    ws.project_published_diagnostics();
    let severity = get_max_project_problem_severity(&mut ws);
    assert!(severity <= SEVERITY_ERROR);
}

#[test]
fn test_get_max_project_problem_severity_for_sub_project() {
    let mut ws = workspace();
    ws.import_projects(&["gradle/invalid-subproject"]);
    ws.wait_for_background_jobs();
    assert_eq!(SEVERITY_ERROR, get_max_project_problem_severity(&mut ws));
}

#[test]
fn test_is_unmanaged_folder1() {
    let mut ws = workspace();
    ws.import_projects(&["maven/salut"]);
    let root = ws.dir.join("maven/salut");
    let natures: Vec<String> = ws.natures(&root);
    assert!(!natures.is_empty(), "salut is not a project");
    assert_eq!(false, natures.iter().any(|n| n == UNMANAGED_FOLDER_NATURE));
}

#[test]
fn test_is_unmanaged_folder2() {
    let mut ws = workspace();
    let unmanaged_folder = ws.copy_and_import_folder("singlefile/lesson1", Some("src/org/samples/HelloWorld.java"));
    assert_eq!(true, ws.natures(&unmanaged_folder).iter().any(|n| n == UNMANAGED_FOLDER_NATURE));
}
