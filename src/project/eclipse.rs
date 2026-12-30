//! Eclipse project import (`EclipseProjectImporter`): `.project` +
//! `.classpath` + `.settings`, read the way the Eclipse resource and Java
//! models read them.

use super::detect::FileDetector;
use super::{
    project_prefs, source_attachment, ClasspathEntry, EntryKind, ImportSettings, Marker, Project,
    ProjectKind, Workspace, JAVA_NATURE,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// `IProjectDescription.DESCRIPTION_FILE_NAME`.
pub const DESCRIPTION_FILE: &str = ".project";
/// `IJavaProject.CLASSPATH_FILE_NAME`.
pub const CLASSPATH_FILE: &str = ".classpath";

/// `EclipseProjectImporter.applies` + `importToWorkspace` for `root`.
/// `configs`: `projectConfigurations` under `root` (`applies(buildFiles)`).
pub fn import(
    root: &Path,
    settings: &ImportSettings,
    ws: &Workspace,
    configs: Option<&[PathBuf]>,
) -> Vec<Project> {
    let dirs: Vec<PathBuf> = match configs {
        Some(files) => {
            let imported: Vec<&Path> = ws.projects.iter().map(|p| p.location.as_path()).collect();
            super::importer_paths::find_project_path_by_configuration_name(
                files,
                &[DESCRIPTION_FILE],
                true,
            )
            .into_iter()
            .filter(|d| !imported.contains(&d.as_path()))
            .collect()
        }
        None => {
            let mut detector = FileDetector::new(root, &[DESCRIPTION_FILE])
                .add_exclusions(["**/bin"])
                .add_exclusions(&settings.exclusions);
            for p in ws
                .projects
                .iter()
                .filter(|p| p.kind != ProjectKind::Invisible)
            {
                detector =
                    detector.add_exclusions([p.location.to_string_lossy().replace('\\', "\\\\")]);
            }
            detector.scan()
        }
    };
    let mut out: Vec<Project> = Vec::new();
    for dir in dirs.into_iter().filter(|d| d.join(CLASSPATH_FILE).exists()) {
        let Some(desc) = read_description(&dir) else {
            continue;
        };
        if !desc.natures.iter().any(|n| n == JAVA_NATURE) {
            continue;
        }
        let dir = super::canonicalize_lenient(&dir);
        // `findUniqueProject` when a project of that name lives elsewhere.
        let taken = |n: &str| {
            ws.projects
                .iter()
                .chain(out.iter())
                .any(|p| p.name == n && p.location != dir)
        };
        let name = find_unique_project(&desc.name, taken);
        out.push(load_with(&dir, &name, desc.natures));
    }
    out
}

/// `EclipseProjectImporter.findUniqueProject`: `name`, `name (2)`, `name (3)`…
pub fn find_unique_project(basename: &str, exists: impl Fn(&str) -> bool) -> String {
    let mut i = 1;
    loop {
        let name = if i < 2 {
            basename.to_owned()
        } else {
            format!("{basename} ({i})")
        };
        if !exists(&name) {
            return name;
        }
        i += 1;
    }
}

pub struct Description {
    pub name: String,
    pub natures: Vec<String>,
    /// A resource filter uses a matcher that is not registered.
    pub has_missing_filter: bool,
}

/// Resource filter matchers available in jdt.ls (`org.eclipse.core.resources`).
const KNOWN_FILTER_MATCHERS: &[&str] = &["org.eclipse.core.resources.regexFilterMatcher"];

/// `IWorkspace.loadProjectDescription(<dir>/.project)`.
pub fn read_description(dir: &Path) -> Option<Description> {
    let text = std::fs::read_to_string(dir.join(DESCRIPTION_FILE)).ok()?;
    let doc = roxmltree::Document::parse(&text).ok()?;
    let root = doc.root_element();
    let name = root
        .children()
        .find(|n| n.has_tag_name("name"))
        .and_then(|n| n.text())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            dir.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        });
    let natures = root
        .children()
        .filter(|n| n.has_tag_name("natures"))
        .flat_map(|n| n.children().filter(|c| c.has_tag_name("nature")))
        .filter_map(|n| n.text().map(|t| t.trim().to_owned()))
        .filter(|t| !t.is_empty())
        .collect();
    let has_missing_filter = root
        .children()
        .filter(|n| n.has_tag_name("filteredResources"))
        .flat_map(|n| n.descendants().filter(|m| m.has_tag_name("matcher")))
        .filter_map(|m| {
            m.children()
                .find(|c| c.has_tag_name("id"))
                .and_then(|c| c.text())
        })
        .any(|id| !KNOWN_FILTER_MATCHERS.contains(&id.trim()));
    Some(Description {
        name,
        natures,
        has_missing_filter,
    })
}

/// Load an Eclipse project from `dir` (must contain `.project`).
pub fn load(dir: &Path) -> Option<Project> {
    let dir = super::canonicalize_lenient(dir);
    let desc = read_description(&dir)?;
    let name = desc.name.clone();
    Some(load_with(&dir, &name, desc.natures))
}

fn load_with(dir: &Path, name: &str, natures: Vec<String>) -> Project {
    let mut project = Project::new(name, dir, ProjectKind::Eclipse);
    project.natures = natures;
    project.options = project_prefs(dir);
    project.build_files = vec![dir.join(DESCRIPTION_FILE), dir.join(CLASSPATH_FILE)];
    if project.is_java() {
        match std::fs::read_to_string(dir.join(CLASSPATH_FILE)) {
            Ok(cp) => apply_classpath(&mut project, &cp),
            Err(_) => {
                // JavaProject.defaultClasspath(): the project folder is the source folder.
                let mut src = ClasspathEntry::new(EntryKind::Source, format!("/{name}"));
                src.location = Some(dir.to_path_buf());
                project.classpath.push(src);
                project.classpath.push(ClasspathEntry::new(
                    EntryKind::Container,
                    super::JRE_CONTAINER,
                ));
                project.output = Some(dir.join("bin"));
            }
        }
    }
    project.resource_filters = project.resource_filters.with_project_description(&super::metadata::resolve(dir, name, DESCRIPTION_FILE));
    project
}

fn attributes_of(entry: roxmltree::Node) -> Vec<(String, String)> {
    entry
        .children()
        .filter(|n| n.has_tag_name("attributes"))
        .flat_map(|n| n.children().filter(|a| a.has_tag_name("attribute")))
        .filter_map(|a| {
            Some((
                a.attribute("name")?.to_owned(),
                a.attribute("value").unwrap_or("").to_owned(),
            ))
        })
        .collect()
}

fn patterns(attr: Option<&str>) -> Vec<String> {
    attr.map(|s| {
        s.split('|')
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .collect()
    })
    .unwrap_or_default()
}

/// Apply `.classpath` entries to `project` (`JavaProject.decodeClasspath`).
pub fn apply_classpath(project: &mut Project, classpath_xml: &str) {
    let Ok(doc) = roxmltree::Document::parse(classpath_xml) else {
        return;
    };
    let root = project.location.clone();
    let name = project.name.clone();
    for node in doc
        .root_element()
        .children()
        .filter(|n| n.has_tag_name("classpathentry"))
    {
        let kind = node.attribute("kind").unwrap_or("");
        let path = node.attribute("path").unwrap_or("");
        let attributes = attributes_of(node);
        let output = node
            .attribute("output")
            .map(|o| resolve_project_path(&root, &name, o));
        let exported = node.attribute("exported") == Some("true");
        match kind {
            "src" if path.starts_with('/') => {
                let mut e = ClasspathEntry::new(EntryKind::Project, path);
                e.attributes = attributes;
                e.exported = exported;
                project.classpath.push(e);
            }
            "src" => {
                let full = if path.is_empty() || path == "." {
                    format!("/{name}")
                } else {
                    format!("/{name}/{}", path.trim_end_matches('/'))
                };
                let mut e = ClasspathEntry::new(EntryKind::Source, full);
                e.location = Some(if path.is_empty() || path == "." {
                    root.clone()
                } else {
                    root.join(path)
                });
                e.output = output;
                e.attributes = attributes;
                e.inclusions = patterns(node.attribute("including"));
                e.exclusions = patterns(node.attribute("excluding"));
                project.classpath.push(e);
            }
            "lib" => {
                let (eclipse_path, location) = library_path(&root, &name, path);
                let mut e = ClasspathEntry::new(EntryKind::Library, eclipse_path);
                e.source_attachment = node
                    .attribute("sourcepath")
                    .filter(|s| !s.is_empty())
                    .map(|s| library_path(&root, &name, s).1);
                e.location = Some(location);
                e.attributes = attributes;
                e.exported = exported;
                project.classpath.push(e);
            }
            "var" => {
                let mut e = ClasspathEntry::new(EntryKind::Variable, path);
                e.location = resolve_variable_path(path);
                e.source_attachment = e.location.as_deref().and_then(source_attachment);
                e.attributes = attributes;
                e.exported = exported;
                project.classpath.push(e);
            }
            "con" => {
                let mut e = ClasspathEntry::new(EntryKind::Container, path);
                e.attributes = attributes;
                e.exported = exported;
                project.classpath.push(e);
            }
            "output" => project.output = Some(resolve_project_path(&root, &name, path)),
            _ => {}
        }
    }
    if project.output.is_none() {
        project.output = Some(root.join("bin"));
    }
}

/// A project-relative path (or `/project/...` workspace path) as a location.
fn resolve_project_path(root: &Path, name: &str, path: &str) -> PathBuf {
    match path.strip_prefix(&format!("/{name}")) {
        Some(rest) => root.join(rest.trim_start_matches('/')),
        None if path.starts_with('/') => root
            .parent()
            .map(|p| p.join(path.trim_start_matches('/')))
            .unwrap_or_else(|| PathBuf::from(path)),
        None => root.join(path),
    }
}

/// `(Eclipse path, location)` of a library entry path from `.classpath`.
fn library_path(root: &Path, name: &str, path: &str) -> (String, PathBuf) {
    let p = Path::new(path);
    if p.is_absolute() {
        // Absolute: an external file if it exists, else a workspace path.
        if p.exists() {
            return (path.to_owned(), p.to_path_buf());
        }
        if let Some(rest) = path.strip_prefix(&format!("/{name}/")) {
            return (path.to_owned(), root.join(rest));
        }
        // Workspace-relative "/project/lib.jar": sibling projects share a parent in fixtures.
        if let Some(parent) = root.parent() {
            let candidate = parent.join(path.trim_start_matches('/'));
            if candidate.exists() {
                return (path.to_owned(), candidate);
            }
        }
        return (path.to_owned(), p.to_path_buf());
    }
    (format!("/{name}/{path}"), root.join(path))
}

/// `JavaCore.setClasspathVariable`: the variables of `java.classpath.variables`.
static CLASSPATH_VARIABLES: std::sync::RwLock<BTreeMap<String, String>> = std::sync::RwLock::new(BTreeMap::new());

pub fn set_classpath_variables(variables: &BTreeMap<String, String>) {
    CLASSPATH_VARIABLES.write().unwrap_or_else(|e| e.into_inner()).clone_from(variables);
}

/// `Preferences.setClasspathVariables`: `name=path` settings.
pub fn parse_classpath_variables(settings: &[String]) -> BTreeMap<String, String> {
    let mut variables = BTreeMap::new();
    for setting in settings {
        match setting.split_once('=') {
            Some((name, path)) if !name.is_empty() && !path.contains('=') => {
                variables.insert(name.to_owned(), path.to_owned());
            }
            _ => tracing::info!("Invalid preference: java.classpath.variables={setting}"),
        }
    }
    variables
}

/// Resolves the variable entries again after the variables changed.
pub fn update_variable_entries(project: &mut Project) -> bool {
    let mut changed = false;
    for entry in project.classpath.iter_mut().filter(|e| e.kind == EntryKind::Variable) {
        let location = resolve_variable_path(&entry.path);
        changed |= entry.location != location;
        entry.location = location;
    }
    if changed {
        project.derive_views();
    }
    changed
}

fn resolve_variable_path(path: &str) -> Option<PathBuf> {
    let (var, rest) = path.split_once('/').unwrap_or((path, ""));
    let configured = CLASSPATH_VARIABLES.read().unwrap_or_else(|e| e.into_inner()).get(var).map(PathBuf::from);
    let base = match (configured, var) {
        (Some(base), _) => base,
        (None, "M2_REPO") => super::maven::local_repository(),
        (None, "JRE_LIB" | "JRE_SRC" | "JRE_SRCROOT") => return None,
        (None, _) => PathBuf::from(std::env::var(var).ok()?),
    };
    Some(if rest.is_empty() { base } else { base.join(rest) })
}

/// `ClasspathEntry.validateClasspath` problems reported as build path
/// markers on the project.
pub fn validate_classpath(project: &mut Project) {
    let problems = classpath_problems(project);
    project.markers.extend(problems);
}

/// The build path problems of `project`'s raw classpath: missing libraries
/// and required (non-optional) source folders.
pub fn classpath_problems(project: &Project) -> Vec<Marker> {
    let mut out = Vec::new();
    let name = project.name.clone();
    let mut errors = Vec::new();
    for e in &project.classpath {
        match e.kind {
            EntryKind::Library | EntryKind::Variable => {
                if e.location.as_deref().is_some_and(|l| !l.exists()) || e.location.is_none() {
                    let shown = e
                        .path
                        .strip_prefix(&format!("/{name}/"))
                        .unwrap_or(&e.path)
                        .to_owned();
                    errors.push(format!(
                        "Project '{name}' is missing required library: '{shown}'"
                    ));
                }
            }
            EntryKind::Source => {
                if e.location.as_deref().is_some_and(|l| !l.exists())
                    && e.attribute("optional") != Some("true")
                {
                    let shown = e
                        .path
                        .strip_prefix(&format!("/{name}/"))
                        .unwrap_or(&e.path)
                        .to_owned();
                    errors.push(format!(
                        "Project '{name}' is missing required source folder: '{shown}'"
                    ));
                }
            }
            EntryKind::Container if e.path == super::MAVEN_CONTAINER => {
                for child in e.children.iter().filter(|c| c.kind == EntryKind::Library) {
                    if let Some(location) = child.location.as_deref().filter(|l| !l.exists()) {
                        errors.push(format!(
                            "The container 'Maven Dependencies' references non existing library '{}'",
                            location.display()
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    for msg in errors {
        out.push(Marker::project(msg, 1, "964"));
    }
    out
}

pub(crate) fn dirs_home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

#[cfg(test)]
mod projects_manager_test {
    use super::*;

    /// `ProjectsManagerTest.testClasspathVariables`, plus the invalid settings.
    #[test]
    fn test_classpath_variables() {
        let settings = ["var1=/home/user1", "var2=/home/user2", "=x", "a=b=c", "none"].map(str::to_owned);
        let variables = parse_classpath_variables(&settings);
        assert_eq!(2, variables.len());
        assert_eq!("/home/user1", variables["var1"]);
        set_classpath_variables(&variables);
        assert_eq!(Some(PathBuf::from("/home/user1/lib/a.jar")), resolve_variable_path("var1/lib/a.jar"));
        assert_eq!(Some(PathBuf::from("/home/user2")), resolve_variable_path("var2"));
        set_classpath_variables(&BTreeMap::new());
        assert_eq!(None, resolve_variable_path("var1/lib/a.jar"));
    }
}
