//! Port of `org.eclipse.jdt.ls.core.internal.framework.protobuf.ProtobufSupport`:
//! the notification offered after the import when the generated protobuf source
//! folders are empty, and the Gradle tasks behind `java.protobuf.generateSources`.

use crate::project::gradle;
use crate::project::{EntryKind, ImportSettings, Project, Workspace, GRADLE_NATURE};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The classpath entry attribute of the protobuf source output directories.
pub const PROTOBUF_GENERATED_SOURCE: &str = "protobuf_generated_source";

/// `ProtobufSupport.findProtobufOutputDirectories`.
fn protobuf_output_directories(project: &Project) -> BTreeSet<PathBuf> {
    let mut dirs = BTreeSet::new();
    for entry in &project.classpath {
        if entry.kind != EntryKind::Source {
            continue;
        }
        if entry.attributes.iter().any(|(n, v)| n == PROTOBUF_GENERATED_SOURCE && v == "true") {
            // `entry.getPath().removeFirstSegments(1)`: relative to the project.
            let rel = entry.path.trim_start_matches('/').split_once('/').map_or("", |(_, rest)| rest);
            dirs.insert(project.location.join(rel));
        }
    }
    dirs
}

/// `ProtobufSupport.containsJavaFiles`: false at the first missing directory.
fn contains_java_files(dirs: &BTreeSet<PathBuf>) -> bool {
    for dir in dirs {
        if !dir.exists() {
            return false;
        }
        let found = walkdir::WalkDir::new(dir)
            .into_iter()
            .filter_map(Result::ok)
            .any(|e| e.file_type().is_file() && e.path().extension().is_some_and(|x| x == "java"));
        if found {
            return true;
        }
    }
    false
}

/// `ProtobufSupport.onDidProjectsImported`: the names of the Gradle Java
/// projects that have protobuf source folders without generated Java files.
pub fn projects_to_generate(ws: &Workspace) -> Vec<String> {
    let mut names = Vec::new();
    for project in ws.projects.iter().filter(|p| p.has_nature(GRADLE_NATURE) && p.is_java()) {
        let dirs = protobuf_output_directories(project);
        if dirs.is_empty() {
            continue;
        }
        if !contains_java_files(&dirs) {
            names.push(project.name.clone());
        }
    }
    names
}

/// `ProtobufSupport.runGenerateProtobufTasks`: the Gradle tasks
/// `generateProto` and `generateTestProto` of the project's build.
pub fn run_generate_protobuf_tasks(ws: &Workspace, settings: &ImportSettings, project_name: &str) {
    let Some(project) = ws.project(project_name) else {
        return;
    };
    if !project.has_nature(GRADLE_NATURE) {
        return;
    }
    let root: PathBuf = gradle::build_root(project);
    if let Err(e) = gradle::run_tasks(Path::new(&root), settings, &["generateProto", "generateTestProto"]) {
        tracing::warn!("Cannot run the protobuf tasks of {project_name}: {e:?}");
    }
}
