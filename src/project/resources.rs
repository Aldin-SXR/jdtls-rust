//! Workspace resource handles and standalone compilation-unit links.

use super::Workspace;
use std::path::{Path, PathBuf};
use tower_lsp::lsp_types::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceKind {
    File,
    Folder,
    Project,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resource {
    pub project: PathBuf,
    pub path: PathBuf,
    pub location: PathBuf,
    pub kind: ResourceKind,
}

impl Resource {
    pub fn exists(&self) -> bool {
        match self.kind {
            ResourceKind::File => self.location.is_file(),
            ResourceKind::Folder | ResourceKind::Project => self.location.is_dir(),
        }
    }

    pub fn is_linked(&self) -> bool {
        std::fs::symlink_metadata(&self.path).is_ok_and(|m| m.file_type().is_symlink())
    }

    /// Refresh directly from disk, including changes made outside the server.
    pub fn members(&self) -> std::io::Result<Vec<Resource>> {
        std::fs::read_dir(&self.location)?
            .map(|entry| {
                let entry = entry?;
                Ok(Resource {
                    project: self.project.clone(),
                    path: self.path.join(entry.file_name()),
                    location: entry.path(),
                    kind: if entry.path().is_dir() {
                        ResourceKind::Folder
                    } else {
                        ResourceKind::File
                    },
                })
            })
            .collect()
    }
}

impl Workspace {
    /// Like findFilesForLocationURI, this can return a file handle for a folder.
    pub fn find_file(&self, uri: &Url) -> Option<Resource> {
        let location = uri.to_file_path().ok()?;
        for project in self.all_projects() {
            if location.starts_with(&project.root) {
                return Some(Resource {
                    project: project.root,
                    path: location.clone(),
                    location,
                    kind: ResourceKind::File,
                });
            }
            if let Some(path) = linked_file(&project.root.join("src"), &location) {
                return Some(Resource {
                    project: project.root,
                    path,
                    location,
                    kind: ResourceKind::File,
                });
            }
        }
        None
    }

    pub fn find_folder(&self, uri: &Url) -> Option<Resource> {
        let mut resource = self.find_file(uri)?;
        if !resource.location.is_dir() {
            return None;
        }
        resource.kind = if resource.path == resource.project {
            ResourceKind::Project
        } else {
            ResourceKind::Folder
        };
        Some(resource)
    }

    pub fn get_file_or_folder(&self, uri: &Url) -> Option<Resource> {
        self.find_folder(uri).or_else(|| self.find_file(uri))
    }

    pub fn is_folder(&self, uri: &Url) -> bool {
        self.find_folder(uri)
            .is_some_and(|r| r.kind == ResourceKind::Folder)
    }

    /// Resolve a saved Java file and create the default project's linked file
    /// when it belongs to no source folder. Virtual buffers stay in the store.
    pub fn resolve_compilation_unit(&self, uri: &Url) -> std::io::Result<Option<Resource>> {
        let Ok(location) = uri.to_file_path() else {
            return Ok(None);
        };
        if location
            .extension()
            .is_none_or(|extension| extension != "java")
            || !location.is_file()
        {
            return Ok(None);
        }
        if self
            .project_for_uri(uri)
            .is_some_and(|p| p.source_folder_for(&location).is_some())
        {
            return Ok(self.find_file(uri));
        }
        let Some(project) = &self.default_project else {
            return Ok(None);
        };
        self.jobs.with_rule(project, || {
            self.ensure_default_project()?;
            let package = super::invisible::package_name(&location, project);
            let path = project
                .join("src")
                .join(package.replace('.', "/"))
                .join(location.file_name().unwrap());
            let Some(parent) = path.parent() else {
                return Ok(None);
            };
            std::fs::create_dir_all(parent)?;
            if std::fs::symlink_metadata(&path).is_err() {
                #[cfg(unix)]
                let result = std::os::unix::fs::symlink(&location, &path);
                #[cfg(windows)]
                let result = std::os::windows::fs::symlink_file(&location, &path);
                if let Err(error) = result {
                    if error.kind() != std::io::ErrorKind::AlreadyExists {
                        return Err(error);
                    }
                }
            }
            Ok(Some(Resource {
                project: project.clone(),
                path,
                location,
                kind: ResourceKind::File,
            }))
        })
    }
}

fn linked_file(folder: &Path, location: &Path) -> Option<PathBuf> {
    for entry in std::fs::read_dir(folder).ok()?.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_symlink() && std::fs::read_link(&path).ok().as_deref() == Some(location) {
            return Some(path);
        }
        if kind.is_dir() {
            if let Some(found) = linked_file(&path, location) {
                return Some(found);
            }
        }
    }
    None
}

#[cfg(test)]
mod jdt_utils_test {
    use super::*;
    use crate::project::DEFAULT_PROJECT_NAME;

    fn workspace(tmp: &tempfile::TempDir) -> Workspace {
        let ws = Workspace {
            default_project: Some(tmp.path().join(DEFAULT_PROJECT_NAME)),
            ..Workspace::default()
        };
        ws.ensure_default_project().unwrap();
        ws
    }


    #[test]
    fn test_is_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = workspace(&tmp);
        let dir = ws
            .default_project
            .as_ref()
            .unwrap()
            .join("src/org/eclipse/testIsFolder");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Test.java");
        std::fs::File::create(&file).unwrap();
        let folder_uri = Url::from_directory_path(&dir).unwrap();
        let file_uri = Url::from_file_path(&file).unwrap();
        assert!(ws.is_folder(&folder_uri));
        assert_eq!(
            ws.get_file_or_folder(&folder_uri).unwrap().kind,
            ResourceKind::Folder
        );
        assert_eq!(
            ws.get_file_or_folder(&file_uri).unwrap().kind,
            ResourceKind::File
        );
        assert!(!ws.is_folder(&file_uri));
        assert!(ws.find_file(&file_uri).is_some());
        assert!(ws.find_folder(&folder_uri).is_some());
    }

    #[test]
    fn test_get_file_or_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = workspace(&tmp);
        let project = ws.default_project.as_ref().unwrap();
        let parent_folder = project.join("src/org/eclipse");
        std::fs::create_dir_all(&parent_folder).unwrap();
        let parent = ws
            .find_folder(&Url::from_directory_path(&parent_folder).unwrap())
            .unwrap();
        let original_member_num = parent.members().unwrap().len();
        let new_package = project.join("src/org/eclipse/testGetFileOrFolder");
        std::fs::create_dir_all(&new_package).unwrap();
        let resource = ws
            .get_file_or_folder(&Url::from_directory_path(&new_package).unwrap())
            .unwrap();
        assert_eq!(resource.kind, ResourceKind::Folder);
        assert_eq!(
            original_member_num + 1,
            parent.members().unwrap().len(),
            "The parent package should be aware of the newly created child package"
        );
    }
}
