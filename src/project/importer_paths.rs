//! Port of `AbstractProjectImporter.findProjectPathByConfigurationName` and
//! `eliminateNestedPaths`: the shared first step of every importer's `applies`.
//! Std only, so tests can include this file directly.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Java's `Path.compareTo` on Unix compares the path bytes, which differs from
/// Rust's component-wise `Ord` (`a-b/c` sorts before `a/b` in Java).
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct ByBytes(Vec<u8>);

fn path_bytes(p: &Path) -> Vec<u8> {
    p.to_string_lossy().as_bytes().to_vec()
}

/// `AbstractProjectImporter.findProjectPathByConfigurationName`: the parent
/// directories of the configuration files whose last segment ends with one of
/// `names`, de-duplicated and sorted, with directories nested below an earlier
/// one removed unless `include_nested`.
pub fn find_project_path_by_configuration_name<P: AsRef<Path>>(
    project_configurations: &[P],
    names: &[&str],
    include_nested: bool,
) -> Vec<PathBuf> {
    let mut set: BTreeSet<(ByBytes, PathBuf)> = BTreeSet::new();
    for path in project_configurations {
        let path = path.as_ref();
        let Some(last) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        if names.iter().any(|name| last.ends_with(name)) {
            if let Some(parent) = path.parent() {
                set.insert((ByBytes(path_bytes(parent)), parent.to_path_buf()));
            }
        }
    }
    let filtered: Vec<PathBuf> = set.into_iter().map(|(_, p)| p).collect();
    if include_nested {
        filtered
    } else {
        eliminate_nested_paths(filtered)
    }
}

/// `AbstractProjectImporter.eliminateNestedPaths` (the input is sorted).
pub fn eliminate_nested_paths(filtered_paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut parent_dir: Option<PathBuf> = None;
    let mut result = Vec::new();
    for path in filtered_paths {
        match &parent_dir {
            Some(parent) if path.starts_with(parent) => continue,
            _ => {
                parent_dir = Some(path.clone());
                result.push(path);
            }
        }
    }
    result
}
