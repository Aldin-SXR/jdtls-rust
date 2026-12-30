//! On-demand project import (`java.import.mode: ondemand`, jdt.ls `managers.ondemand`).
//!
//! No project is imported at startup. Opening a Java file imports the nearest Maven or Gradle
//! module above it, and definitions in the jar of a module that is not imported yet lead to the
//! sources of that module.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};

#[cfg(test)]
use tower_lsp::lsp_types::Url;

use super::{canonicalize_lenient, maven::POM_FILE, Project, ProjectKind, Workspace};

const GRADLE_BUILD_FILES: [&str; 2] = ["build.gradle", "build.gradle.kts"];
const GRADLE_SETTINGS_FILES: [&str; 2] = ["settings.gradle", "settings.gradle.kts"];
/// `ModuleScanner.EXCLUDED_DIRECTORIES`.
const EXCLUDED_DIRECTORIES: [&str; 4] = ["target", "build", "node_modules", "bin"];

/// `ImportMode.fromString(value, FULL) == ON_DEMAND`.
pub fn is_on_demand(mode: &str) -> bool {
    mode.eq_ignore_ascii_case("ondemand")
}

/// `AbstractModuleIndex`: the modules found above opened files, and which of them were imported.
#[derive(Debug)]
pub struct ModuleIndex {
    workspace: PathBuf,
    build_files: &'static [&'static str],
    known: Vec<PathBuf>,
    imported: Vec<PathBuf>,
}

impl ModuleIndex {
    pub fn maven(workspace: &Path) -> Self {
        Self::new(workspace, &[POM_FILE])
    }

    pub fn gradle(workspace: &Path) -> Self {
        Self::new(workspace, &GRADLE_BUILD_FILES)
    }

    fn new(workspace: &Path, build_files: &'static [&'static str]) -> Self {
        Self { workspace: canonicalize_lenient(workspace), build_files, known: Vec::new(), imported: Vec::new() }
    }

    /// The directory of the nearest build file above `file`, within the workspace.
    pub fn find_module_path(&mut self, file: &Path) -> Option<PathBuf> {
        let file = canonicalize_lenient(file);
        let module = file
            .ancestors()
            .skip(usize::from(file.is_file()))
            .take_while(|dir| dir.starts_with(&self.workspace))
            .find(|dir| self.build_files.iter().any(|f| dir.join(f).is_file()))?
            .to_owned();
        if !self.known.contains(&module) {
            self.known.push(module.clone());
        }
        Some(module)
    }

    /// The modules to import for `module`: none when it was imported before.
    pub fn resolve_modules_to_import(&mut self, module: &Path) -> Vec<PathBuf> {
        let module = module.to_owned();
        if !self.known.contains(&module) || self.imported.contains(&module) {
            return Vec::new();
        }
        self.imported.push(module.clone());
        vec![module]
    }

    pub fn mark_not_imported(&mut self, module: &Path) {
        self.imported.retain(|m| m != module);
    }

    pub fn is_imported(&self, module: &Path) -> bool {
        self.imported.iter().any(|m| m == module)
    }

    pub fn module_count(&self) -> usize {
        self.known.len()
    }
}

/// `OnDemandImportManager`'s indexes: per root, those of the Gradle and the Maven importer.
static INDEXES: Mutex<Vec<ModuleIndex>> = Mutex::new(Vec::new());
/// `ModuleScanner.modules`; `None` while on-demand mode is not active.
static MODULES: RwLock<Option<Vec<ModuleInfo>>> = RwLock::new(None);

/// `OnDemandImportManager.initialize(rootPaths)`; scans the modules in the background.
pub fn initialize(roots: &[PathBuf], maven: bool, gradle: bool) {
    {
        let mut indexes = INDEXES.lock().unwrap_or_else(|e| e.into_inner());
        indexes.clear();
        for root in roots {
            if gradle {
                indexes.push(ModuleIndex::gradle(root));
            }
            if maven {
                indexes.push(ModuleIndex::maven(root));
            }
        }
        tracing::info!("On-demand mode initialized: {} importer(s) registered for {} root path(s)", indexes.len(), roots.len());
    }
    *MODULES.write().unwrap_or_else(|e| e.into_inner()) = Some(Vec::new());
    let roots = roots.to_vec();
    std::thread::spawn(move || {
        let mut found = Vec::new();
        roots.iter().for_each(|root| scan(root, &mut found));
        tracing::info!("Module scan completed: {} module(s) found", found.len());
        *MODULES.write().unwrap_or_else(|e| e.into_inner()) = Some(found);
    });
}

/// The modules to import for an opened file, from the first importer that knows it.
pub fn modules_to_import(file: &Path) -> Vec<PathBuf> {
    let mut indexes = INDEXES.lock().unwrap_or_else(|e| e.into_inner());
    for index in indexes.iter_mut() {
        if let Some(module) = index.find_module_path(file) {
            let modules = index.resolve_modules_to_import(&module);
            if !modules.is_empty() {
                return modules;
            }
        }
    }
    Vec::new()
}

/// A module that could not be imported is tried again when another of its files is opened.
pub fn mark_not_imported(module: &Path) {
    INDEXES.lock().unwrap_or_else(|e| e.into_inner()).iter_mut().for_each(|i| i.mark_not_imported(module));
}

/// The build files that import the modules opened so far. A Gradle module is imported from its
/// root project (`GradleProjectImporter.findGradleRoot`).
pub fn configurations() -> Vec<PathBuf> {
    let indexes = INDEXES.lock().unwrap_or_else(|e| e.into_inner());
    let mut out: Vec<PathBuf> = Vec::new();
    for index in indexes.iter() {
        for module in &index.imported {
            let gradle = index.build_files == GRADLE_BUILD_FILES;
            let root = module
                .ancestors()
                .take_while(|dir| gradle && dir.starts_with(&index.workspace))
                .find(|dir| GRADLE_SETTINGS_FILES.iter().any(|f| dir.join(f).is_file()))
                .unwrap_or(module);
            let names = index.build_files.iter().chain(gradle.then_some(&GRADLE_SETTINGS_FILES).into_iter().flatten());
            if let Some(file) = names.map(|f| root.join(f)).find(|f| f.is_file()) {
                if !out.contains(&file) {
                    out.push(file);
                }
            }
        }
    }
    out
}

/// Whether the import keeps `project`: importing a Gradle module also yields its siblings, which
/// upstream closes again.
pub fn keeps(project: &Project) -> bool {
    project.kind != ProjectKind::Gradle
        || INDEXES.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|i| i.is_imported(&canonicalize_lenient(&project.root)))
}

/// `ModuleInfo`.
#[derive(Debug, Clone)]
struct ModuleInfo {
    artifact: String,
    source_folders: Vec<PathBuf>,
}

/// `ModuleScanner.scanDirectory`.
fn scan(dir: &Path, out: &mut Vec<ModuleInfo>) {
    out.extend(scan_module(dir));
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut children: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            !name.starts_with('.') && !EXCLUDED_DIRECTORIES.contains(&name.as_ref())
        })
        .map(|e| e.path())
        .collect();
    children.sort();
    children.iter().for_each(|child| scan(child, out));
}

/// `IBuildSupport.scanModule` of the Gradle and Maven build support.
fn scan_module(dir: &Path) -> Option<ModuleInfo> {
    let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut source_folders: Vec<PathBuf> = ["src/main/java", "src/test/java"].iter().map(|f| dir.join(f)).filter(|f| f.is_dir()).collect();
    if GRADLE_BUILD_FILES.iter().any(|f| dir.join(f).is_file()) {
        return Some(ModuleInfo { artifact: name, source_folders });
    }
    let text = std::fs::read_to_string(dir.join(POM_FILE)).ok()?;
    let mut artifact = None;
    if let Ok(pom) = roxmltree::Document::parse(&text) {
        let value = |node: roxmltree::Node<'_, '_>| node.text().map(|t| t.trim().to_owned());
        artifact = pom.root_element().children().find(|n| n.has_tag_name("artifactId") || n.tag_name().name() == "artifactId").and_then(value);
        for tag in ["sourceDirectory", "testSourceDirectory"] {
            let folder = pom.descendants().filter(|n| n.tag_name().name() == tag).last().and_then(value).map(|f| canonicalize_lenient(&dir.join(f)));
            source_folders.extend(folder.filter(|f| f.is_dir() && !source_folders.contains(f)));
        }
    }
    Some(ModuleInfo { artifact: artifact.unwrap_or(name), source_folders })
}

/// `JarPathStrategy.extractArtifactId`.
fn artifact_of_jar(jar: &str) -> Option<&str> {
    let name = jar.strip_suffix(".jar")?;
    let version = name.char_indices().rev().find(|(i, c)| *i > 0 && *c == '-' && name[i + 1..].starts_with(|d: char| d.is_ascii_digit()));
    Some(version.map_or(name, |(i, _)| &name[..i]))
}

/// `OnDemandImportManager.findSourceForClassFile`: the workspace source of a class file in `root`.
pub fn source_of(root: &Path, package: &str, class_file: &str) -> Option<PathBuf> {
    let modules = MODULES.read().unwrap_or_else(|e| e.into_inner());
    let modules = modules.as_ref()?;
    let top_level = class_file.split('$').next()?.trim_end_matches(".class");
    let relative = Path::new(&package.replace('.', "/")).join(format!("{top_level}.java"));
    let artifact = root.file_name().and_then(|n| n.to_str()).and_then(artifact_of_jar);
    let same = modules.iter().filter(|m| Some(m.artifact.as_str()) == artifact);
    same.chain(modules.iter()).flat_map(|m| &m.source_folders).map(|f| f.join(&relative)).find(|f| f.is_file())
}

impl Workspace {
    /// The projects an on-demand import does not keep are closed.
    pub(super) fn close_on_demand_siblings(&mut self) {
        self.projects.retain(keeps);
    }
}

#[cfg(test)]
fn fixture(rel: &str) -> PathBuf {
    canonicalize_lenient(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/projects").join(rel))
}

/// Port of `org.eclipse.jdt.ls.core.internal.managers.ondemand.MavenModuleIndexTest`.
#[cfg(test)]
mod maven_module_index_test {
    use super::*;

    const FILE: &str = "src/main/java/org/sample/Bar.java";

    fn index() -> (PathBuf, ModuleIndex) {
        let root = fixture("maven/salut");
        (root.clone(), ModuleIndex::maven(&root))
    }

    #[test]
    fn test_find_module_path() {
        let (root, mut index) = index();
        assert_eq!(Some(root.clone()), index.find_module_path(&root.join(FILE)));
    }

    #[test]
    fn test_find_module_path_outside_workspace() {
        assert_eq!(None, index().1.find_module_path(Path::new("/nonexistent/outside/workspace/Foo.java")));
    }

    #[test]
    fn test_resolve_modules_to_import() {
        let (root, mut index) = index();
        let module = index.find_module_path(&root.join(FILE)).unwrap();
        assert_eq!(vec![module.clone()], index.resolve_modules_to_import(&module));
        assert!(index.resolve_modules_to_import(&module).is_empty());
    }

    #[test]
    fn test_is_imported() {
        let (root, mut index) = index();
        let module = index.find_module_path(&root.join(FILE)).unwrap();
        assert!(!index.is_imported(&module));
        index.resolve_modules_to_import(&module);
        assert!(index.is_imported(&module));
    }

    #[test]
    fn test_module_count() {
        let (root, mut index) = index();
        assert_eq!(0, index.module_count());
        index.find_module_path(&root.join(FILE));
        assert_eq!(1, index.module_count());
    }

    #[test]
    fn test_find_module_path_for_uri() {
        let (root, mut index) = index();
        let uri = Url::from_file_path(root.join(FILE)).unwrap();
        assert_eq!(Some(root), index.find_module_path(&crate::project::uri_to_path(&uri).unwrap()));
    }

    #[test]
    fn test_find_module_path_for_uri_null() {
        let uri = Url::parse("file:///nonexistent/path/Foo.java").unwrap();
        assert_eq!(None, index().1.find_module_path(&crate::project::uri_to_path(&uri).unwrap()));
    }
}

/// Port of `org.eclipse.jdt.ls.core.internal.managers.ondemand.GradleModuleIndexTest`.
#[cfg(test)]
mod gradle_module_index_test {
    use super::*;

    fn index() -> (PathBuf, ModuleIndex) {
        let root = fixture("gradle/multi-module");
        (root.clone(), ModuleIndex::gradle(&root))
    }

    #[test]
    fn test_find_module_path() {
        let (root, mut index) = index();
        assert_eq!(Some(root.join("client")), index.find_module_path(&root.join("client/src/main/java/Client.java")));
    }

    #[test]
    fn test_find_module_path_server() {
        let (root, mut index) = index();
        assert_eq!(Some(root.join("server")), index.find_module_path(&root.join("server/src/main/java/Server.java")));
    }

    #[test]
    fn test_find_module_path_outside_workspace() {
        assert_eq!(None, index().1.find_module_path(Path::new("/nonexistent/outside/workspace/Foo.java")));
    }

    #[test]
    fn test_resolve_modules_to_import() {
        let (root, mut index) = index();
        let module = index.find_module_path(&root.join("client/src/main/java/Client.java")).unwrap();
        assert_eq!(1, index.resolve_modules_to_import(&module).len());
        assert!(index.resolve_modules_to_import(&module).is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artifact_ids_come_from_jar_names() {
        assert_eq!(Some("commons-lang3"), artifact_of_jar("commons-lang3-3.5.jar"));
        assert_eq!(Some("my-app"), artifact_of_jar("my-app-1.0-SNAPSHOT.jar"));
        assert_eq!(Some("plain"), artifact_of_jar("plain.jar"));
        assert_eq!(None, artifact_of_jar("classes"));
    }

    #[test]
    fn scans_the_modules_of_a_workspace() {
        let mut found = Vec::new();
        scan(&fixture("maven/multimodule"), &mut found);
        let modules: Vec<&str> = found.iter().map(|m| m.artifact.as_str()).collect();
        assert_eq!(vec!["multimodule", "module1", "childmodule", "module2", "module3"], modules);
    }
}
