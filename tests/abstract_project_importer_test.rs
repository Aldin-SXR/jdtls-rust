//! Port of `org.eclipse.jdt.ls.core.internal.AbstractProjectImporterTest`.
//!
//! The upstream tests call the protected
//! `AbstractProjectImporter.findProjectPathByConfigurationName(projectConfigurations,
//! names, includeNested)` through a test subclass (`ProjectImporter`) that only
//! makes it public. `find_project_path` below is that call: the Rust function
//! lives in `src/project/importer_paths.rs` (std only) and is used by the Gradle,
//! Maven and Eclipse importers; the file is included here directly.

#[path = "../src/project/importer_paths.rs"]
#[allow(dead_code)]
mod importer_paths;

use std::path::PathBuf;

const BUILD_GRADLE_DESCRIPTOR: &str = "build.gradle";
const SETTINGS_GRADLE_DESCRIPTOR: &str = "settings.gradle";
const POM_FILE: &str = "pom.xml";

/// `new File("projects", dir).toPath().resolve(file).toUri()` as an `IPath`
/// (`FileUtil.toPath`): the absolute path of the file.
fn configuration_path(dir: &str, file: &str) -> PathBuf {
    std::env::current_dir()
        .unwrap()
        .join("projects")
        .join(dir)
        .join(file)
}

/// `ProjectImporter.findProjectPath`, which makes
/// `AbstractProjectImporter.findProjectPathByConfigurationName` public: the
/// base directories of the configuration files whose name ends with one of
/// `names`, sorted, with nested directories removed unless `include_nested`.
fn find_project_path(
    project_configurations: &[PathBuf],
    names: &[&str],
    include_nested: bool,
) -> Vec<PathBuf> {
    importer_paths::find_project_path_by_configuration_name(
        project_configurations,
        names,
        include_nested,
    )
}

#[test]
fn test_exclude_nested_configurations() {
    let configuration_paths = vec![
        configuration_path("gradle", "subprojects/project1/build.gradle"),
        configuration_path("gradle", "subprojects/project2/build.gradle"),
        configuration_path("gradle", "subprojects/build.gradle"),
        configuration_path("gradle", "subprojects/settings.gradle"),
    ];

    let paths = find_project_path(
        &configuration_paths,
        &[BUILD_GRADLE_DESCRIPTOR, SETTINGS_GRADLE_DESCRIPTOR],
        false,
    );

    assert!(paths.len() == 1);
    for path in &paths {
        assert!(path.ends_with("subprojects"));
    }
}

#[test]
fn test_include_nested_configurations() {
    let configuration_paths = vec![
        configuration_path("maven", "multimodule3/pom.xml"),
        configuration_path("maven", "multimodule3/module1/pom.xml"),
        configuration_path("maven", "multimodule3/module2/pom.xml"),
    ];
    let paths = find_project_path(&configuration_paths, &[POM_FILE], true);

    assert!(paths.len() == 3);
}
