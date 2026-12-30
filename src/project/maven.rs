//! Maven project import: a Rust replacement for the m2e model resolution
//! jdt.ls relies on.  Builds the effective POM (parent chain, properties,
//! dependencyManagement incl. BOM imports) and resolves dependencies
//! transitively against the local repository — no Maven process needed.

use super::detect::FileDetector;
use super::maven_support::{self as support, compare_versions, in_range, is_range, Activation, Remote};
use super::{
    compliance_options, normalize_java_version, project_prefs, source_attachment, ClasspathEntry,
    EntryKind, ImportSettings, Marker, Project, ProjectKind, Workspace,
};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default)]
pub struct Dep {
    pub group: String,
    pub artifact: String,
    pub version: Option<String>,
    pub scope: Option<String>,
    pub classifier: Option<String>,
    pub typ: Option<String>,
    pub optional: bool,
    pub exclusions: Vec<(String, String)>,
    /// The jar of a `system` dependency.
    pub system_path: Option<String>,
}

impl Dep {
    /// The classifier of the artifact file (`test-jar` implies `tests`).
    fn artifact_classifier(&self) -> Option<&str> {
        self.classifier.as_deref().filter(|c| !c.is_empty())
            .or((self.typ.as_deref() == Some("test-jar")).then_some("tests"))
    }
    /// `Dependency.getManagementKey`: management applies to one type and classifier.
    fn management_key(&self) -> ManagementKey {
        (self.group.clone(), self.artifact.clone(), self.typ.clone().filter(|t| !t.is_empty()).unwrap_or_else(|| "jar".into()),
            self.classifier.clone().unwrap_or_default())
    }
}

/// Group, artifact, type and classifier.
type ManagementKey = (String, String, String, String);

#[derive(Debug, Clone, Default)]
struct RawProfile {
    id: String,
    activation: Activation,
    body: RawPom,
}

#[derive(Debug, Clone, Default)]
struct ParentRef {
    group: String,
    artifact: String,
    version: String,
    relative_path: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct RawPom {
    group: Option<String>,
    artifact: String,
    version: Option<String>,
    packaging: Option<String>,
    parent: Option<ParentRef>,
    properties: BTreeMap<String, String>,
    deps: Vec<Dep>,
    dep_mgmt: Vec<Dep>,
    modules: Vec<String>,
    source_dir: Option<String>,
    test_source_dir: Option<String>,
    compiler: BTreeMap<String, String>,
    compiler_args: Vec<String>,
    extra_sources: Vec<(String, bool)>,
    /// `<resources>` / `<testResources>` directories, when declared.
    resources: Option<Vec<String>>,
    test_resources: Option<Vec<String>>,
    build_dir: Option<String>,
    output_dir: Option<String>,
    test_output_dir: Option<String>,
    processor_paths: Option<Vec<Dep>>,
    repositories: Vec<Remote>,
    profiles: Vec<RawProfile>,
    /// `<distributionManagement><relocation>`.
    relocation: Option<(Option<String>, Option<String>, Option<String>)>,
}

impl RawPom {
    /// Lay `over` (a child POM or an active profile) on this one.
    fn overlay(&mut self, over: &RawPom) {
        self.properties.extend(over.properties.iter().map(|(k, v)| (k.clone(), v.clone())));
        self.compiler.extend(over.compiler.iter().map(|(k, v)| (k.clone(), v.clone())));
        if !over.compiler_args.is_empty() {
            self.compiler_args = over.compiler_args.clone();
        }
        // The first declaration of a dependency or repository wins.
        let before = |over: &[Dep], own: &mut Vec<Dep>| { own.splice(0..0, over.iter().cloned()); };
        before(&over.deps, &mut self.deps);
        before(&over.dep_mgmt, &mut self.dep_mgmt);
        self.repositories.splice(0..0, over.repositories.iter().cloned());
        macro_rules! set { ($($f:ident),*) => { $(if over.$f.is_some() { self.$f = over.$f.clone(); })* } }
        set!(source_dir, test_source_dir, resources, test_resources, build_dir, output_dir, test_output_dir, processor_paths);
    }
}

/// Effective (inherited + interpolated) model.
#[derive(Debug, Clone, Default)]
pub struct Model {
    pub group: String,
    pub artifact: String,
    pub version: String,
    pub packaging: String,
    pub properties: BTreeMap<String, String>,
    pub deps: Vec<Dep>,
    pub dep_mgmt: HashMap<ManagementKey, Dep>,
    pub modules: Vec<String>,
    pub source_dir: String,
    pub test_source_dir: String,
    pub compiler: BTreeMap<String, String>,
    pub compiler_args: Vec<String>,
    pub extra_sources: Vec<(String, bool)>,
    pub resources: Vec<String>,
    pub test_resources: Vec<String>,
    pub build_dir: String,
    pub output_dir: String,
    pub test_output_dir: String,
    /// `<annotationProcessorPaths>` of the compiler plugin.
    pub processor_paths: Option<Vec<Dep>>,
    pub repositories: Vec<Remote>,
    /// Where `<relocation>` says the artifact moved to.
    pub relocation: Option<(String, String, String)>,
    /// `group:artifact:version` of a parent POM that cannot be resolved.
    pub unresolved_parent: Option<String>,
}

/// Compiler execution configuration retained when m2e configures a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompilerConfiguration {
    parameters: (Option<String>, Option<String>, Option<String>),
    options: BTreeMap<String, String>,
    arguments: Vec<String>,
}
impl CompilerConfiguration {
    fn from_model(model: &Model) -> Self {
        Self { parameters: compiler_parameters(model),
            options: model.compiler.iter().map(|(key, value)| (key.clone(), interpolate(value, &model.properties))).collect(),
            arguments: model.compiler_args.iter().map(|value| interpolate(value, &model.properties)).collect() }
    }
}

#[derive(Debug, Clone)]
pub struct ConfiguredCompiler {
    configuration: CompilerConfiguration,
    settings: MavenSettings,
}

pub const CONFIGURATION_UPDATE_REQUIRED: &str = "Project configuration is not up-to-date with pom.xml. Select: Maven->Update Project... from the project context menu or use Quick Fix.";

pub fn compiler_configuration_changed(project: &Project) -> bool {
    let Some(configured) = &project.maven_compiler_configuration else { return false };
    let Some(model) = Resolver::with_settings(&configured.settings).model(&project.location.join(POM_FILE)) else { return false };
    configured.configuration != CompilerConfiguration::from_model(&model)
}

fn child_text(node: roxmltree::Node, tag: &str) -> Option<String> {
    node.children()
        .find(|n| n.has_tag_name(tag))
        .and_then(|n| n.text())
        .map(|s| s.trim().to_owned())
}

fn parse_dep(node: roxmltree::Node) -> Dep {
    Dep {
        group: child_text(node, "groupId").unwrap_or_default(),
        artifact: child_text(node, "artifactId").unwrap_or_default(),
        version: child_text(node, "version"),
        scope: child_text(node, "scope"),
        classifier: child_text(node, "classifier"),
        typ: child_text(node, "type"),
        optional: child_text(node, "optional").is_some_and(|s| s == "true"),
        exclusions: node
            .children()
            .filter(|n| n.has_tag_name("exclusions"))
            .flat_map(|n| n.children().filter(|e| e.has_tag_name("exclusion")))
            .map(|e| {
                (
                    child_text(e, "groupId").unwrap_or_default(),
                    child_text(e, "artifactId").unwrap_or_default(),
                )
            })
            .collect(),
        system_path: child_text(node, "systemPath"),
    }
}

/// The nearest directory, up to (excluding) `workspace_root`, with a `.mvn` directory.
pub fn multi_module_project_directory(file: &Path, workspace_root: Option<&Path>) -> Option<PathBuf> {
    let basedir = if file.is_dir() { file } else { file.parent()? };
    basedir.ancestors().take_while(|dir| Some(*dir) != workspace_root).find(|dir| dir.join(".mvn").is_dir()).map(Path::to_path_buf)
}

/// Maven's pull parser accepts attributes that aren't separated by
/// whitespace (`a="1"b="2"`), which XML forbids: the repaired text of a
/// document that doesn't parse as it is.
fn repaired_xml(text: &str) -> Option<String> {
    static MISSING_SPACE: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r#"(="[^"<>]*")([A-Za-z_][\w:.-]*=)"#).unwrap()
    });
    let mut fixed = text.to_owned();
    loop {
        let next = MISSING_SPACE.replace_all(&fixed, "$1 $2").into_owned();
        if next == fixed {
            break;
        }
        fixed = next;
    }
    (fixed != text).then_some(fixed)
}

pub fn parse_pom(text: &str) -> Option<RawPom> {
    let repaired;
    let doc = match roxmltree::Document::parse(text) {
        Ok(doc) => doc,
        Err(_) => {
            repaired = repaired_xml(text)?;
            roxmltree::Document::parse(&repaired).ok()?
        }
    };
    let root = doc.root_element();
    let mut pom = RawPom {
        group: child_text(root, "groupId"),
        artifact: child_text(root, "artifactId").unwrap_or_default(),
        version: child_text(root, "version"),
        packaging: child_text(root, "packaging"),
        ..Default::default()
    };
    parse_body(root, &mut pom);
    for profile in root.children().filter(|n| n.has_tag_name("profiles"))
        .flat_map(|n| n.children().filter(|n| n.has_tag_name("profile")))
    {
        let mut body = RawPom::default();
        parse_body(profile, &mut body);
        pom.profiles.push(RawProfile {
            id: child_text(profile, "id").unwrap_or_default(),
            activation: support::activation(profile).unwrap_or_default(),
            body,
        });
    }
    // m2e LocalProjectScanner visits modules from every profile, including
    // inactive profiles, when importing the module tree.
    for module in root
        .children()
        .filter(|n| n.has_tag_name("profiles"))
        .flat_map(|n| n.children().filter(|n| n.has_tag_name("profile")))
        .flat_map(|n| n.children().filter(|n| n.has_tag_name("modules")))
        .flat_map(|n| n.children().filter(|n| n.has_tag_name("module")))
    {
        if let Some(module) = module.text().map(str::trim) {
            if !pom.modules.iter().any(|m| m == module) {
                pom.modules.push(module.to_owned());
            }
        }
    }
    Some(pom)
}

/// The elements a project and a profile share.
fn parse_body(node: roxmltree::Node, pom: &mut RawPom) {
    for n in node.children().filter(|n| n.is_element()) {
        match n.tag_name().name() {
            "parent" => {
                pom.parent = Some(ParentRef {
                    group: child_text(n, "groupId").unwrap_or_default(),
                    artifact: child_text(n, "artifactId").unwrap_or_default(),
                    version: child_text(n, "version").unwrap_or_default(),
                    relative_path: child_text(n, "relativePath"),
                })
            }
            "properties" => {
                for p in n.children().filter(|c| c.is_element()) {
                    pom.properties.insert(
                        p.tag_name().name().to_owned(),
                        p.text().unwrap_or("").trim().to_owned(),
                    );
                }
            }
            "dependencies" => {
                pom.deps = n
                    .children()
                    .filter(|c| c.has_tag_name("dependency"))
                    .map(parse_dep)
                    .collect()
            }
            "dependencyManagement" => {
                pom.dep_mgmt = n
                    .descendants()
                    .filter(|c| c.has_tag_name("dependency"))
                    .map(parse_dep)
                    .collect()
            }
            "modules" => {
                pom.modules = n
                    .children()
                    .filter(|c| c.has_tag_name("module"))
                    .filter_map(|c| c.text().map(|t| t.trim().to_owned()))
                    .collect()
            }
            "repositories" => pom.repositories = support::repositories(node),
            "distributionManagement" => {
                pom.relocation = n.children().find(|c| c.has_tag_name("relocation")).map(|r| {
                    (child_text(r, "groupId"), child_text(r, "artifactId"), child_text(r, "version"))
                })
            }
            "build" => parse_build(n, pom),
            _ => {}
        }
    }
}

fn parse_build(build: roxmltree::Node, pom: &mut RawPom) {
    pom.source_dir = child_text(build, "sourceDirectory");
    pom.test_source_dir = child_text(build, "testSourceDirectory");
    pom.build_dir = child_text(build, "directory");
    pom.output_dir = child_text(build, "outputDirectory");
    pom.test_output_dir = child_text(build, "testOutputDirectory");
    let directories = |list: &str, item: &str| build.children().find(|n| n.has_tag_name(list)).map(|n| {
        n.children().filter(|r| r.has_tag_name(item)).filter_map(|r| child_text(r, "directory")).collect()
    });
    pom.resources = directories("resources", "resource");
    pom.test_resources = directories("testResources", "testResource");
    let plugins = build
        .children()
        .filter(|n| n.has_tag_name("plugins") || n.has_tag_name("pluginManagement"))
        .flat_map(|n| n.descendants().filter(|p| p.has_tag_name("plugin")));
    for plugin in plugins {
        let aid = child_text(plugin, "artifactId").unwrap_or_default();
        if aid == "maven-compiler-plugin" {
            if let Some(cfg) = plugin.children().find(|c| c.has_tag_name("configuration")) {
                for key in [
                    "source",
                    "target",
                    "release",
                    "compilerArgument",
                    "enablePreview",
                    "parameters",
                    "compilerId",
                    "proc",
                ] {
                    if let Some(v) = child_text(cfg, key) {
                        pom.compiler.entry(key.to_owned()).or_insert(v);
                    }
                }
                if let Some(paths) = cfg.children().find(|c| c.has_tag_name("annotationProcessorPaths")) {
                    pom.processor_paths.get_or_insert_with(|| {
                        paths.children().filter(|c| c.is_element()).map(parse_dep).collect()
                    });
                }
                if let Some(args) = cfg.children().find(|c| c.has_tag_name("compilerArgs")) {
                    if pom.compiler_args.is_empty() {
                        pom.compiler_args = args
                            .children()
                            .filter(|c| c.is_element())
                            .filter_map(|c| c.text().map(|t| t.trim().to_owned()))
                            .collect();
                    }
                }
            }
        } else if aid == "build-helper-maven-plugin" {
            for exec in plugin.descendants().filter(|e| e.has_tag_name("execution")) {
                let goal_test = exec.descendants().any(|g| {
                    g.has_tag_name("goal")
                        && g.text().is_some_and(|t| t.trim() == "add-test-source")
                });
                for src in exec
                    .descendants()
                    .filter(|s| s.has_tag_name("sources"))
                    .flat_map(|s| s.children().filter(|c| c.has_tag_name("source")))
                {
                    if let Some(t) = src.text() {
                        pom.extra_sources.push((t.trim().to_owned(), goal_test));
                    }
                }
            }
        }
    }
}

/// Resolves POMs from the workspace and the local repository.
pub struct Resolver {
    pub local_repo: PathBuf,
    pub repositories: Vec<super::download::Repository>,
    cache: HashMap<PathBuf, Option<Model>>,
    raw_cache: HashMap<PathBuf, Option<std::rc::Rc<RawPom>>>,
    settings: MavenSettings,
    xml: support::Settings,
    /// Repositories declared by the POMs being resolved.
    declared: Vec<Remote>,
    /// POMs of the workspace's Maven projects.
    workspace: HashMap<(String, String), (String, PathBuf)>,
}

impl Resolver {
    pub fn new() -> Self {
        Self::with_settings(&MavenSettings::default())
    }

    pub fn with_settings(settings: &MavenSettings) -> Self {
        let xml = support::Settings::load(
            settings.user_settings.as_deref(), settings.global_settings.as_deref(), settings.jdk_version.as_deref());
        Self {
            local_repo: xml.local_repository.clone().unwrap_or_else(local_repository),
            repositories: super::download::default_repositories(),
            cache: HashMap::new(),
            raw_cache: HashMap::new(),
            settings: settings.clone(),
            xml,
            declared: Vec::new(),
            workspace: HashMap::new(),
        }
    }

    fn offline(&self) -> bool {
        self.settings.offline || self.xml.offline
    }

    /// The repositories to ask, in Maven's order: those of `settings.xml`,
    /// of the POMs, then the defaults. Maven Central has no snapshots.
    fn remotes(&self) -> Vec<Remote> {
        let central = super::download::central();
        let defaults = self.repositories.iter().map(|r| Remote { snapshots: *r != central, ..Remote::new(r.clone()) });
        self.xml.effective(self.xml.repositories.iter().chain(&self.declared).cloned().chain(defaults))
    }

    /// The highest available version in `range`.
    fn version_in_range(&self, g: &str, a: &str, range: &str) -> Option<String> {
        let directory = self.repo_dir(g, a, "");
        let remotes = if self.offline() { Vec::new() } else { self.remotes() };
        let mut versions = super::download::versions(&directory, &remotes, g, a);
        if let Some((version, _)) = self.workspace.get(&(g.to_owned(), a.to_owned())) {
            versions.push(version.clone());
        }
        versions.retain(|version| in_range(range, version));
        versions.into_iter().max_by(|a, b| compare_versions(a, b))
    }

    /// Download `group:artifact:version[:classifier]@ext` into the local
    /// repository (see `download`).
    pub fn download_artifact(
        &self,
        g: &str,
        a: &str,
        v: &str,
        classifier: Option<&str>,
        ext: &str,
    ) -> Option<PathBuf> {
        if self.offline() {
            return None;
        }
        let remotes: Vec<Remote> = self.remotes().into_iter().filter(|r| r.serves(v)).collect();
        super::download::fetch_from(
            &self.local_repo,
            &remotes,
            g,
            a,
            v,
            classifier,
            ext,
        )
    }

    pub fn repo_pom(&self, g: &str, a: &str, v: &str) -> PathBuf {
        self.repo_dir(g, a, v).join(format!("{a}-{v}.pom"))
    }

    fn artifact_model(&mut self, g: &str, a: &str, v: &str) -> Option<Model> {
        if let Some((version, pom)) = self.workspace.get(&(g.to_owned(), a.to_owned())) {
            if version == v {
                let pom = pom.clone();
                return self.model(&pom);
            }
        }
        let pom = self.repo_pom(g, a, v);
        if !pom.is_file() {
            self.download_artifact(g, a, v, None, "pom")?;
        }
        self.model(&pom)
    }

    fn repo_dir(&self, g: &str, a: &str, v: &str) -> PathBuf {
        let mut p = self.local_repo.clone();
        for seg in g.split('.') {
            p.push(seg);
        }
        p.push(a);
        p.push(v);
        p
    }

    pub fn artifact_jar(
        &self,
        g: &str,
        a: &str,
        v: &str,
        classifier: Option<&str>,
    ) -> Option<PathBuf> {
        let dir = self.repo_dir(g, a, v);
        let name = match classifier {
            Some(c) if !c.is_empty() => format!("{a}-{v}-{c}.jar"),
            _ => format!("{a}-{v}.jar"),
        };
        let p = dir.join(&name);
        if p.is_file() {
            return Some(p);
        }
        // Timestamped SNAPSHOT jars.
        if v.ends_with("-SNAPSHOT") {
            let base = v.trim_end_matches("-SNAPSHOT");
            let entries = std::fs::read_dir(&dir).ok()?;
            let mut cands: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    let n = p.file_name().unwrap_or_default().to_string_lossy();
                    n.starts_with(&format!("{a}-{base}-"))
                        && n.ends_with(".jar")
                        && !n.ends_with("-sources.jar")
                })
                .collect();
            cands.sort();
            return cands.pop();
        }
        None
    }

    /// Effective model of the POM at `path`.
    pub fn model(&mut self, path: &Path) -> Option<Model> {
        let key = path.to_path_buf();
        if let Some(m) = self.cache.get(&key) {
            return m.clone();
        }
        // Guard against parent cycles.
        self.cache.insert(key.clone(), None);
        let m = self.build_model(path);
        self.cache.insert(key, m.clone());
        m
    }

    /// The parsed POM at `path`.
    fn raw(&mut self, path: &Path) -> Option<std::rc::Rc<RawPom>> {
        if let Some(raw) = self.raw_cache.get(path) {
            return raw.clone();
        }
        let raw = std::fs::read_to_string(path).ok().and_then(|text| parse_pom(&text)).map(std::rc::Rc::new);
        self.raw_cache.insert(path.to_path_buf(), raw.clone());
        raw
    }

    /// The POM file of `raw`'s parent.
    fn parent_pom(&mut self, dir: &Path, raw: &RawPom) -> Option<PathBuf> {
        let p = raw.parent.as_ref()?;
        let rel = p.relative_path.clone().unwrap_or_else(|| "../pom.xml".to_owned());
        let mut candidate = dir.join(&rel);
        if candidate.is_dir() {
            candidate = candidate.join(POM_FILE);
        }
        if !rel.is_empty() && candidate.is_file() {
            let candidate = super::canonicalize_lenient(&candidate);
            if let Some(found) = self.raw(&candidate) {
                let group = found.group.as_ref().or(found.parent.as_ref().map(|p| &p.group));
                if found.artifact == p.artifact && group == Some(&p.group) {
                    return Some(candidate);
                }
            }
        }
        if let Some((version, pom)) = self.workspace.get(&(p.group.clone(), p.artifact.clone())) {
            if *version == p.version {
                return Some(pom.clone());
            }
        }
        let version = if is_range(&p.version) {
            self.version_in_range(&p.group, &p.artifact, &p.version)?
        } else {
            p.version.clone()
        };
        let pom = self.repo_pom(&p.group, &p.artifact, &version);
        if pom.is_file() {
            return Some(pom);
        }
        self.download_artifact(&p.group, &p.artifact, &version, None, "pom")
    }

    /// `raw` with its active profiles applied (`DefaultProfileSelector`).
    fn with_profiles(&self, raw: &RawPom, dir: &Path, selected: &[String]) -> RawPom {
        let mut out = raw.clone();
        out.profiles.clear();
        let mut properties = raw.properties.clone();
        for name in ["basedir", "project.basedir"] {
            properties.insert(name.into(), dir.to_string_lossy().into_owned());
        }
        let deselected = |p: &RawProfile| selected.iter()
            .any(|s| s.strip_prefix(['!', '-']) == Some(p.id.as_str()));
        let active = |p: &RawProfile| !deselected(p) && (selected.iter().any(|s| s.trim_start_matches(['+', '?']) == p.id)
            || p.activation.holds(dir, self.settings.jdk_version.as_deref(), &properties));
        let explicit = raw.profiles.iter().any(active);
        for profile in &raw.profiles {
            if active(profile) || (!explicit && profile.activation.by_default && !deselected(profile)) {
                out.overlay(&profile.body);
                out.extra_sources.extend(profile.body.extra_sources.iter().cloned());
            }
        }
        out
    }

    /// Maven's order: apply profiles to each POM of the parent chain, merge
    /// the chain, and only then interpolate, so that a child's property
    /// changes what its parents declared with it.
    fn build_model(&mut self, path: &Path) -> Option<Model> {
        let raw = self.raw(path)?;
        let dir = path.parent().unwrap_or(Path::new("")).to_path_buf();
        let is_project = !path.starts_with(&self.local_repo);
        let mut selected = Vec::new();
        if is_project {
            selected.extend(resolver_configuration(&dir, &raw.artifact).split(',')
                .map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()));
            selected.extend(self.xml.active_profiles.iter().cloned());
        }

        let declared = self.declared.len();
        let mut m = Model::default();
        let mut chain = vec![self.with_profiles(&raw, &dir, &selected)];
        let mut visited = vec![path.to_path_buf()];
        let mut current = dir.clone();
        while chain[chain.len() - 1].parent.is_some() {
            let child = chain[chain.len() - 1].clone();
            // The child's repositories are where its parent may be.
            let mut properties = self.xml.properties.clone();
            properties.extend(child.properties.clone());
            self.declare(&child.repositories, &properties);
            let parent = self.parent_pom(&current, &child).filter(|p| !visited.contains(p));
            let found = parent.and_then(|p| Some((self.raw(&p)?, p)));
            let Some((parent, pom)) = found else {
                m.unresolved_parent = child.parent.as_ref()
                    .map(|p| format!("{}:{}:{}", p.group, p.artifact, p.version));
                break;
            };
            current = pom.parent().unwrap_or(Path::new("")).to_path_buf();
            visited.push(pom);
            chain.push(self.with_profiles(&parent, &current, &selected));
        }
        let mut merged = RawPom::default();
        for pom in chain.iter().rev() {
            merged.overlay(pom);
        }

        // Modules and the sources plugins add are not inherited.
        m.modules = raw.modules.clone();
        let mut props = merged.properties;
        if is_project {
            props.extend(self.xml.properties.clone());
        }
        let parent = raw.parent.as_ref();
        if let Some(p) = parent {
            props.insert("project.parent.version".into(), p.version.clone());
            props.insert("project.parent.groupId".into(), p.group.clone());
        }
        m.artifact = interpolate(&raw.artifact, &props);
        m.group = interpolate(&raw.group.clone().or_else(|| parent.map(|p| p.group.clone())).unwrap_or_default(), &props);
        m.version = interpolate(&raw.version.clone().or_else(|| parent.map(|p| p.version.clone())).unwrap_or_default(), &props);
        m.packaging = raw.packaging.clone().unwrap_or_else(|| "jar".to_owned());
        let basedir = dir.to_string_lossy().into_owned();
        for (k, v) in [
            ("project.version", &m.version),
            ("pom.version", &m.version),
            ("version", &m.version),
            ("project.groupId", &m.group),
            ("pom.groupId", &m.group),
            ("project.artifactId", &m.artifact),
            ("project.basedir", &basedir),
            ("basedir", &basedir),
        ] {
            props.insert(k.to_owned(), v.clone());
        }
        if let Some(directory) = &self.settings.multi_module_project_directory {
            props.insert("maven.multiModuleProjectDirectory".to_owned(), directory.to_string_lossy().into_owned());
        }
        for name in ["java.version", "user.home", "os.name", "os.arch", "file.separator"] {
            if !props.contains_key(name) {
                if let Some(value) = support::system_property(name, self.settings.jdk_version.as_deref()) {
                    props.insert(name.to_owned(), value);
                }
            }
        }
        // `${project.build.directory}` and the output folders are absolute paths.
        let mut folder = |property: &str, value: Option<String>, default: &str| {
            let value = interpolate(value.as_deref().unwrap_or(default), &props);
            let value = dir.join(value).to_string_lossy().into_owned();
            props.insert(property.to_owned(), value.clone());
            value
        };
        m.build_dir = folder("project.build.directory", merged.build_dir, "target");
        m.output_dir = folder("project.build.outputDirectory", merged.output_dir, "${project.build.directory}/classes");
        m.test_output_dir = folder("project.build.testOutputDirectory", merged.test_output_dir, "${project.build.directory}/test-classes");
        m.source_dir = merged.source_dir.unwrap_or_else(|| "src/main/java".to_owned());
        m.test_source_dir = merged.test_source_dir.unwrap_or_else(|| "src/test/java".to_owned());

        let interp = |s: &str| interpolate(s, &props);
        let interp_dep = |d: &Dep| Dep {
            group: interp(&d.group),
            artifact: interp(&d.artifact),
            version: d.version.as_deref().map(interp),
            scope: d.scope.as_deref().map(interp),
            classifier: d.classifier.as_deref().map(interp),
            typ: d.typ.as_deref().map(interp),
            optional: d.optional,
            exclusions: d.exclusions.clone(),
            system_path: d.system_path.as_deref().map(interp),
        };
        for remote in &merged.repositories {
            let mut remote = remote.clone();
            remote.repository.url = interp(&remote.repository.url);
            if !m.repositories.contains(&remote) {
                m.repositories.push(remote);
            }
        }
        // dependencyManagement: child entries override parent's; BOM imports
        // contribute entries that do not override explicit ones.
        let mut boms = Vec::new();
        for d in merged.dep_mgmt.iter().map(interp_dep) {
            if d.scope.as_deref() == Some("import") && d.typ.as_deref() == Some("pom") {
                if !boms.iter().any(|b: &Dep| b.group == d.group && b.artifact == d.artifact) {
                    boms.push(d);
                }
            } else {
                manage(&mut m.dep_mgmt, d);
            }
        }
        self.declared.truncate(declared);
        self.declare(&m.repositories, &props);
        for bom in boms {
            if let Some(v) = &bom.version {
                if let Some(bm) = self.artifact_model(&bom.group, &bom.artifact, v) {
                    for (_, d) in bm.dep_mgmt {
                        manage(&mut m.dep_mgmt, d);
                    }
                }
            }
        }
        self.declared.truncate(declared);
        // The child's own dependencies come before the inherited ones.
        for mut d in merged.deps.iter().map(interp_dep) {
            apply_management(&mut d, &m.dep_mgmt);
            if !m.deps.iter().any(|x| x.group == d.group && x.artifact == d.artifact
                && x.artifact_classifier() == d.artifact_classifier())
            {
                m.deps.push(d);
            }
        }
        m.processor_paths = merged.processor_paths.map(|paths| paths.iter().map(interp_dep).map(|mut d| {
            if d.version.is_none() {
                d.version = m.dep_mgmt.get(&d.management_key()).and_then(|x| x.version.clone());
            }
            d
        }).collect());
        let all = |dirs: Option<Vec<String>>, default: &str| -> Vec<String> {
            dirs.map_or_else(|| vec![default.to_owned()], |dirs| dirs.iter().map(|d| interp(d)).collect())
        };
        m.resources = all(merged.resources, "src/main/resources");
        m.test_resources = all(merged.test_resources, "src/test/resources");
        m.source_dir = interp(&m.source_dir);
        m.test_source_dir = interp(&m.test_source_dir);
        m.compiler = merged.compiler.iter().map(|(k, v)| (k.clone(), interp(v))).collect();
        m.compiler_args = merged.compiler_args.iter().map(|a| interp(a)).collect();
        m.extra_sources = chain[0].extra_sources.iter().map(|(s, t)| (interp(s), *t)).collect();
        m.relocation = raw.relocation.as_ref().map(|(g, a, v)| (
            g.as_deref().map(interp).unwrap_or_else(|| m.group.clone()),
            a.as_deref().map(interp).unwrap_or_else(|| m.artifact.clone()),
            v.as_deref().map(interp).unwrap_or_else(|| m.version.clone()),
        ));
        m.properties = props;
        Some(m)
    }

    fn declare(&mut self, repositories: &[Remote], properties: &BTreeMap<String, String>) {
        for remote in repositories {
            let mut remote = remote.clone();
            remote.repository.url = interpolate(&remote.repository.url, properties);
            if !remote.repository.url.contains("${") && !self.declared.contains(&remote) {
                self.declared.push(remote);
            }
        }
    }

    /// The jars of `<annotationProcessorPaths>` and what they depend on.
    fn processor_path(&mut self, model: &Model) -> Option<Vec<PathBuf>> {
        let paths = Model { deps: model.processor_paths.clone()?, repositories: model.repositories.clone(), ..Default::default() };
        let mut jars = Vec::new();
        for (dep, _) in self.resolve(&paths) {
            let Some(v) = dep.version.as_deref() else { continue };
            jars.extend(self.artifact_jar(&dep.group, &dep.artifact, v, dep.artifact_classifier())
                .or_else(|| self.download_artifact(&dep.group, &dep.artifact, v, dep.artifact_classifier(), "jar")));
        }
        Some(jars)
    }

    /// Transitively resolve dependencies of `model` (Maven "nearest wins").
    /// Returns `(dep, effective scope)` for every resolved artifact.
    pub fn resolve(&mut self, model: &Model) -> Vec<(Dep, String)> {
        struct Pending {
            dep: Dep,
            scope: String,
            exclusions: Vec<(String, String)>,
            direct: bool,
            relocations: u8,
        }
        self.declared = model.repositories.clone();
        let mut out: Vec<(Dep, String)> = Vec::new();
        // Artifact to its place in `out`, whether it is direct, and its exclusions.
        let mut seen: HashMap<(String, String, Option<String>), (usize, bool, Vec<(String, String)>)> = HashMap::new();
        let mut queue: VecDeque<Pending> = model.deps.iter().map(|d| Pending {
            dep: d.clone(),
            scope: d.scope.clone().unwrap_or_else(|| "compile".into()),
            exclusions: d.exclusions.clone(),
            direct: true,
            relocations: 0,
        }).collect();
        while let Some(Pending { mut dep, scope, mut exclusions, direct, relocations }) = queue.pop_front() {
            let key = |dep: &Dep| (dep.group.clone(), dep.artifact.clone(), dep.artifact_classifier().map(str::to_owned));
            if let Some((index, known_direct, known_exclusions)) = seen.get(&key(&dep)) {
                // The nearest version stays, in the widest scope that asks for
                // it; a scope the project itself declares is final.
                if *known_direct || scope_width(&scope) <= scope_width(&out[*index].1) {
                    continue;
                }
                out[*index].1 = scope.clone();
                dep = out[*index].0.clone();
                exclusions = known_exclusions.clone();
            } else {
                let Some(mut version) = dep.version.clone() else { continue };
                if is_range(&version) {
                    if let Some(chosen) = self.version_in_range(&dep.group, &dep.artifact, &version) {
                        version = chosen;
                        dep.version = Some(version.clone());
                    }
                }
                if scope != "system" {
                    let moved = self.artifact_model(&dep.group, &dep.artifact, &version).and_then(|m| m.relocation);
                    // Bounded, as two POMs may name each other.
                    if let Some((group, artifact, version)) = moved
                        .filter(|to| relocations < 8 && *to != (dep.group.clone(), dep.artifact.clone(), version.clone()))
                    {
                        dep.group = group;
                        dep.artifact = artifact;
                        dep.version = Some(version);
                        queue.push_front(Pending { dep, scope, exclusions, direct, relocations: relocations + 1 });
                        continue;
                    }
                }
                seen.insert(key(&dep), (out.len(), direct, exclusions.clone()));
                out.push((dep.clone(), scope.clone()));
            }
            if scope == "system" {
                continue;
            }
            let Some(version) = dep.version.as_deref() else { continue };
            let Some(dm) = self.artifact_model(&dep.group, &dep.artifact, version) else { continue };
            for remote in dm.repositories {
                if !self.declared.contains(&remote) {
                    self.declared.push(remote);
                }
            }
            for mut td in dm.deps {
                let declared = td.scope.as_deref().unwrap_or("compile");
                if td.optional || matches!(declared, "test" | "provided" | "system") {
                    continue;
                }
                if exclusions
                    .iter()
                    .any(|(g, a)| (g == "*" || *g == td.group) && (a == "*" || *a == td.artifact))
                {
                    continue;
                }
                // The root's dependencyManagement wins for transitive deps.
                if let Some(managed) = model.dep_mgmt.get(&td.management_key())
                {
                    if managed.version.is_some() {
                        td.version = managed.version.clone();
                    }
                    if managed.scope.is_some() {
                        td.scope = managed.scope.clone();
                    }
                    td.exclusions.extend(managed.exclusions.iter().cloned());
                }
                let ts = td.scope.clone().unwrap_or_else(|| "compile".into());
                let eff = match (scope.as_str(), ts.as_str()) {
                    (_, "test") => "test".to_owned(),
                    ("compile", s) => s.to_owned(),
                    (s, _) => s.to_owned(),
                };
                let mut ex = exclusions.clone();
                ex.extend(td.exclusions.iter().cloned());
                queue.push_back(Pending { dep: td, scope: eff, exclusions: ex, direct: false, relocations: 0 });
            }
        }
        // `declared` keeps the repositories that serve the artifacts' jars.
        out
    }
}

/// `JavaScopeSelector`: which of two scopes a shared dependency gets.
fn scope_width(scope: &str) -> u8 {
    match scope {
        "compile" => 4,
        "runtime" => 3,
        "provided" => 2,
        "system" => 1,
        _ => 0,
    }
}

/// Add a managed dependency: the first entry wins, but one for the plain jar
/// is preferred to one for a classified artifact.
fn manage(mgmt: &mut HashMap<ManagementKey, Dep>, d: Dep) {
    mgmt.entry(d.management_key()).or_insert(d);
}

impl Default for Resolver {
    fn default() -> Self {
        Self::new()
    }
}

fn apply_management(d: &mut Dep, mgmt: &HashMap<ManagementKey, Dep>) {
    if let Some(m) = mgmt.get(&d.management_key()) {
        if d.version.is_none() {
            d.version = m.version.clone();
        }
        if d.scope.is_none() {
            d.scope = m.scope.clone();
        }
        if d.exclusions.is_empty() {
            d.exclusions = m.exclusions.clone();
        }
    }
}

pub fn interpolate(s: &str, props: &BTreeMap<String, String>) -> String {
    let mut cur = s.to_owned();
    for _ in 0..10 {
        let mut out = String::with_capacity(cur.len());
        let mut rest = cur.as_str();
        let mut changed = false;
        while let Some(start) = rest.find("${") {
            out.push_str(&rest[..start]);
            let after = &rest[start + 2..];
            if let Some(end) = after.find('}') {
                let key = &after[..end];
                if let Some(v) = props.get(key) {
                    out.push_str(v);
                    changed = true;
                } else {
                    out.push_str(&rest[start..start + 3 + end]);
                }
                rest = &after[end + 1..];
            } else {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
        out.push_str(rest);
        cur = out;
        if !changed {
            break;
        }
    }
    cur
}

pub fn local_repository() -> PathBuf {
    let home = super::eclipse::dirs_home().unwrap_or_default();
    if let Ok(s) = std::fs::read_to_string(home.join(".m2").join("settings.xml")) {
        if let Ok(doc) = roxmltree::Document::parse(&s) {
            if let Some(repo) = doc
                .descendants()
                .find(|n| n.has_tag_name("localRepository"))
                .and_then(|n| n.text())
            {
                let repo = repo.trim().replace("${user.home}", &home.to_string_lossy());
                if !repo.is_empty() {
                    return PathBuf::from(repo);
                }
            }
        }
    }
    home.join(".m2").join("repository")
}

/// `sanitizeJavaVersion`: "5".."8" become "1.5".."1.8"; "1.9"+ lose the "1.".
pub fn sanitize_java_version(v: &str) -> String {
    match v {
        "5" | "6" | "7" | "8" => format!("1.{v}"),
        _ => {
            if let Some(sub) = v.strip_prefix("1.") {
                if sub.parse::<u32>().is_ok_and(|n| n > 8) {
                    return sub.to_owned();
                }
            }
            v.to_owned()
        }
    }
}

/// Highest Java version JDT knows (`JavaCore.getAllVersions()`), see `LATEST_JAVA_VERSION`.
pub const HIGHEST_JAVA_VERSION: u32 = 27;

/// `getCompilerLevel` with the supported versions: a version above the
/// highest known one becomes the highest; an unknown one is dropped.
fn supported_level(v: &str) -> Option<String> {
    let v = v.trim();
    let major: Option<u32> = match v.strip_prefix("1.") {
        Some(m) => m.parse().ok(),
        None => v.parse().ok(),
    };
    match major {
        Some(m) if m > HIGHEST_JAVA_VERSION => Some(HIGHEST_JAVA_VERSION.to_string()),
        Some(m) if (1..=HIGHEST_JAVA_VERSION).contains(&m) => Some(v.to_owned()),
        _ => None,
    }
}

/// `(release, source, target)` as m2e reads them from the
/// maven-compiler-plugin execution.
pub fn compiler_parameters(model: &Model) -> (Option<String>, Option<String>, Option<String>) {
    let param = |k: &str, prop: &str| -> Option<String> {
        model
            .compiler
            .get(k)
            .cloned()
            .or_else(|| model.properties.get(prop).cloned())
            .map(|v| interpolate(&v, &model.properties))
            .filter(|v| !v.trim().is_empty() && !v.contains("${"))
    };
    let release = param("release", "maven.compiler.release").and_then(|r| supported_level(&r));
    let source = param("source", "maven.compiler.source")
        .map(|v| sanitize_java_version(v.trim()))
        .and_then(|v| supported_level(&v));
    let target = param("target", "maven.compiler.target")
        .map(|v| sanitize_java_version(v.trim()))
        .and_then(|v| supported_level(&v));
    (release, source, target)
}

/// m2e's effective `(source, target)` (the release wins; the default level is 1.8).
pub fn compiler_levels(model: &Model) -> (String, String) {
    let (release, source, target) = compiler_parameters(model);
    match release {
        Some(r) => {
            let r = sanitize_java_version(&r);
            (r.clone(), r)
        }
        None => {
            let source = sanitize_java_version(&source.unwrap_or_else(|| "1.8".to_owned()));
            let target = sanitize_java_version(&target.unwrap_or_else(|| "1.8".to_owned()));
            (source, target)
        }
    }
}

/// `AbstractJavaProjectConfigurator.addJavaProjectOptions`, on top of the
/// project's existing `.settings` options.
pub fn compiler_options(model: &Model, dir: &Path, name: &str, _vm: Option<&str>) -> BTreeMap<String, String> {
    let mut options = super::project_prefs_of(dir, name);
    let (release, _, _) = compiler_parameters(model);
    let (source, target) = compiler_levels(model);
    let args = &model.compiler_args;
    let argument = model
        .compiler
        .get("compilerArgument")
        .cloned()
        .unwrap_or_default();
    let enable_preview = args.iter().any(|a| a == "--enable-preview")
        || argument.contains("--enable-preview")
        || model
            .compiler
            .get("enablePreview")
            .or_else(|| model.properties.get("maven.compiler.enablePreview"))
            .is_some_and(|v| v.trim() == "true");
    let parameters = model
        .compiler
        .get("parameters")
        .or_else(|| model.properties.get("maven.compiler.parameters"))
        .is_some_and(|v| v.trim() == "true")
        || args.iter().any(|a| a == "-parameters")
        || argument.contains("-parameters");
    for a in args {
        let (err, settings) = if let Some(s) = a.strip_prefix("-warn:") {
            (false, s)
        } else if let Some(s) = a.strip_prefix("-err:") {
            (true, s)
        } else {
            continue;
        };
        for cli in settings.split(',') {
            if cli.len() < 2 {
                continue;
            }
            let severity = if cli.starts_with('-') {
                "ignore"
            } else if err {
                "error"
            } else {
                "warning"
            };
            let name = if cli.chars().next().is_some_and(|c| c.is_alphabetic()) {
                cli
            } else {
                &cli[1..]
            };
            if name == "serial" {
                options.insert(
                    "org.eclipse.jdt.core.compiler.problem.missingSerialVersion".to_owned(),
                    severity.to_owned(),
                );
            }
        }
    }
    options.insert(super::SOURCE.to_owned(), source.clone());
    options.insert(super::COMPLIANCE.to_owned(), source);
    options.insert(super::TARGET.to_owned(), target);
    options.insert(
        super::RELEASE.to_owned(),
        if release.is_some() {
            "enabled"
        } else {
            "disabled"
        }
        .to_owned(),
    );
    if parameters {
        options.insert(
            "org.eclipse.jdt.core.compiler.codegen.methodParameters".to_owned(),
            "generate".to_owned(),
        );
    }
    options
        .entry("org.eclipse.jdt.core.compiler.problem.forbiddenReference".to_owned())
        .or_insert_with(|| "warning".to_owned());
    options.insert(
        super::ENABLE_PREVIEW.to_owned(),
        if enable_preview {
            "enabled"
        } else {
            "disabled"
        }
        .to_owned(),
    );
    options
        .entry(super::REPORT_PREVIEW.to_owned())
        .or_insert_with(|| "ignore".to_owned());
    options
}

/// Maven preferences (`java.import.maven.*`, `java.maven.*`).
#[derive(Debug, Clone, Default)]
pub struct MavenSettings {
    /// `java.import.maven.offline.enabled`.
    pub offline: bool,
    /// `java.maven.downloadSources`.
    pub download_sources: bool,
    /// `java.maven.updateSnapshots`.
    pub update_snapshots: bool,
    /// `java.configuration.maven.userSettings`.
    pub user_settings: Option<PathBuf>,
    /// `java.configuration.maven.globalSettings`.
    pub global_settings: Option<PathBuf>,
    /// The Java version profiles are activated for.
    pub jdk_version: Option<String>,
    /// `java.import.maven.projectNameTemplate`.
    pub project_name_template: Option<String>,
    /// `java.import.maven.projectNameTemplateByFolder`, by canonical folder.
    pub project_name_template_by_folder: BTreeMap<PathBuf, String>,
    /// `${maven.multiModuleProjectDirectory}`.
    pub multi_module_project_directory: Option<PathBuf>,
}

impl MavenSettings {
    /// `MavenProjectImporter.getProjectNameTemplate()`.
    fn project_name_template(&self, root: &Path) -> &str {
        self.project_name_template_by_folder
            .get(&super::canonicalize_lenient(root))
            .or(self.project_name_template.as_ref())
            .map(String::as_str)
            .filter(|t| !t.trim().is_empty())
            .unwrap_or(DEFAULT_PROJECT_NAME_TEMPLATE)
    }
}

/// `MavenProjectImporter.DEFAULT_PROJECT_NAME_TEMPLATE`.
const DEFAULT_PROJECT_NAME_TEMPLATE: &str = "[groupId]-[artifactId]";

/// m2e `ProjectImportConfiguration.getProjectName(Model)`.
fn project_name(template: &str, model: &Model) -> String {
    template
        .replace("[groupId]", &model.group)
        .replace("[artifactId]", &model.artifact)
        .replace("[version]", &model.version)
}

/// The modules of the effective model of `pom`, `<modules>` plus those of
/// the active profiles (`IMavenProjectFacade.getMavenProjectModules()`).
pub fn active_modules(pom: &Path, selected_profiles: &str) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(pom) else {
        return Vec::new();
    };
    let Ok(doc) = roxmltree::Document::parse(&text) else {
        return Vec::new();
    };
    let selected: Vec<&str> = selected_profiles
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    let modules_of = |node: roxmltree::Node| -> Vec<String> {
        node.children()
            .filter(|n| n.has_tag_name("modules"))
            .flat_map(|n| n.children().filter(|c| c.has_tag_name("module")))
            .filter_map(|c| c.text().map(|t| t.trim().to_owned()))
            .collect()
    };
    let root = doc.root_element();
    let mut modules = modules_of(root);
    let profiles: Vec<roxmltree::Node> = root
        .children()
        .filter(|n| n.has_tag_name("profiles"))
        .flat_map(|n| n.children().filter(|c| c.has_tag_name("profile")))
        .collect();
    let id_of = |p: &roxmltree::Node| child_text(*p, "id").unwrap_or_default();
    let explicitly_active = profiles.iter().any(|p| selected.contains(&id_of(p).as_str()));
    for profile in &profiles {
        let id = id_of(profile);
        let active_by_default = profile
            .children()
            .find(|n| n.has_tag_name("activation"))
            .and_then(|a| child_text(a, "activeByDefault"))
            .is_some_and(|v| v == "true");
        let active = if selected.iter().any(|s| s.strip_prefix('!') == Some(id.as_str())) {
            false
        } else {
            selected.contains(&id.as_str()) || (active_by_default && !explicitly_active)
        };
        if active {
            for module in modules_of(*profile) {
                if !modules.contains(&module) {
                    modules.push(module);
                }
            }
        }
    }
    modules
}

/// `MavenBuildSupport.collectProjects`: the names of `project` and, for a
/// `pom` packaging, of the open Maven projects at its modules.
pub fn collect_projects(ws: &Workspace, project: &Project) -> Vec<String> {
    let mut out = Vec::new();
    collect_into(ws, project, &mut Resolver::with_settings(&Default::default()), &mut out);
    out
}

fn collect_into(ws: &Workspace, project: &Project, resolver: &mut Resolver, out: &mut Vec<String>) {
    if !project.has_nature(super::MAVEN_NATURE) {
        return;
    }
    if !out.contains(&project.name) {
        out.push(project.name.clone());
    }
    let pom = project.location.join(POM_FILE);
    let Some(model) = resolver
        .model(&super::canonicalize_lenient(&pom))
        .filter(|m| m.unresolved_parent.is_none())
    else {
        return;
    };
    if model.packaging != "pom" {
        return;
    }
    for module in active_modules(&pom, &project.selected_profiles) {
        let location = super::canonicalize_lenient(&project.location.join(module));
        if let Some(p) = ws
            .projects
            .iter()
            .find(|p| super::canonicalize_lenient(&p.location) == location && p.location.join(POM_FILE).exists())
        {
            if p.has_nature(super::MAVEN_NATURE) && !out.contains(&p.name) {
                collect_into(ws, p, resolver, out);
            }
        }
    }
}

/// `pom.xml`.
pub const POM_FILE: &str = "pom.xml";

/// `MavenProjectImporter.applies` + `importToWorkspace` for `root`.
pub fn import(
    root: &Path,
    settings: &ImportSettings,
    ws: &Workspace,
    configs: Option<&[PathBuf]>,
) -> Vec<Project> {
    import_with_failures(root, settings, ws, configs).0
}

/// Like [`import`], with the POMs that were not imported because their project
/// name is taken (`MavenProjectImporter.logFailedImports`).
pub fn import_with_failures(
    root: &Path,
    settings: &ImportSettings,
    ws: &Workspace,
    configs: Option<&[PathBuf]>,
) -> (Vec<Project>, Vec<PathBuf>) {
    let non_maven: Vec<&Path> = ws
        .projects
        .iter()
        .filter(|p| !p.has_nature(super::MAVEN_NATURE))
        .map(|p| p.location.as_path())
        .collect();
    let roots: Vec<PathBuf> = match configs {
        Some(files) => super::importer_paths::find_project_path_by_configuration_name(
            files,
            &[POM_FILE],
            true,
        )
        .into_iter()
        .filter(|d| !non_maven.contains(&d.as_path()))
        .collect(),
        None => {
            let mut detector = FileDetector::new(root, &[POM_FILE])
                .include_nested(false)
                .add_exclusions(["**/target"])
                .add_exclusions(&settings.exclusions);
            for p in &non_maven {
                detector = detector.add_exclusions([super::detect::path_pattern(p)]);
            }
            detector.scan()
        }
    };
    // Already-imported Maven projects are kept as they are.
    let existing: Vec<&Path> = ws
        .projects
        .iter()
        .filter(|p| p.has_nature(super::MAVEN_NATURE))
        .map(|p| p.location.as_path())
        .collect();

    let mut maven = settings.maven.clone();
    maven.jdk_version = maven.jdk_version.or_else(|| settings.vm_version.clone());
    maven.multi_module_project_directory =
        multi_module_project_directory(&super::canonicalize_lenient(root), settings.data_dir.as_deref());
    let mut resolver = Resolver::with_settings(&maven);
    // LocalProjectScanner: every root pom plus its module tree.
    let mut pom_dirs: Vec<(PathBuf, Model)> = Vec::new();
    let mut seen = HashSet::new();
    let mut stack: Vec<PathBuf> = roots
        .iter()
        .rev()
        .map(|d| super::canonicalize_lenient(d))
        .collect();
    while let Some(dir) = stack.pop() {
        if !seen.insert(dir.clone()) {
            continue;
        }
        let pom = dir.join(POM_FILE);
        let Some(model) = resolver.model(&pom) else {
            continue;
        };
        for module in model.modules.iter().rev() {
            let mdir = dir.join(module);
            let mdir = if mdir.is_file() {
                mdir.parent().map(Path::to_path_buf).unwrap_or(mdir)
            } else {
                mdir
            };
            stack.push(super::canonicalize_lenient(&mdir));
        }
        if existing.contains(&dir.as_path()) {
            continue;
        }
        pom_dirs.push((dir, model));
    }

    let template = settings.maven.project_name_template(root);
    let mut names: HashSet<String> = ws.projects.iter().map(|p| p.name.clone()).collect();
    let mut failed = Vec::new();
    let pom_dirs: Vec<(PathBuf, String, Model)> = pom_dirs
        .into_iter()
        .filter_map(|(dir, model)| {
            let name = project_name(template, &model);
            if names.insert(name.clone()) {
                return Some((dir, name, model));
            }
            failed.push(dir.join(POM_FILE));
            None
        })
        .collect();

    let mut workspace_gas: HashMap<(String, String), (String, String)> = HashMap::new();
    for p in ws
        .projects
        .iter()
        .filter(|p| p.has_nature(super::MAVEN_NATURE))
    {
        if let Some(m) = resolver.model(&p.location.join(POM_FILE)) {
            let key = (m.group.clone(), m.artifact.clone());
            workspace_gas.insert(key.clone(), (p.name.clone(), m.version.clone()));
            resolver.workspace.insert(key, (m.version, p.location.join(POM_FILE)));
        }
    }
    for (dir, name, m) in &pom_dirs {
        let key = (m.group.clone(), m.artifact.clone());
        workspace_gas.insert(key.clone(), (name.clone(), m.version.clone()));
        resolver.workspace.insert(key, (m.version.clone(), dir.join(POM_FILE)));
    }

    let projects = pom_dirs
        .into_iter()
        .map(|(dir, name, model)| to_project(&dir, &name, &model, &mut resolver, &workspace_gas, settings))
        .collect();
    (projects, failed)
}

fn source_entry(
    project: &Project,
    location: &Path,
    output: Option<&Path>,
    test: bool,
    resources: bool,
) -> ClasspathEntry {
    let mut e = ClasspathEntry::new(EntryKind::Source, project.full_path(location));
    e.location = Some(location.to_path_buf());
    e.output = output.map(Path::to_path_buf);
    if resources {
        e.exclusions = vec!["**".to_owned()];
    }
    e.attributes.push(("optional".into(), "true".into()));
    e.attributes
        .push(("maven.pomderived".into(), "true".into()));
    if test {
        e.attributes.push(("test".into(), "true".into()));
    }
    e
}

fn apt_entry(
    project: &Project,
    location: &Path,
    output: Option<&Path>,
    test: bool,
) -> ClasspathEntry {
    let mut e = ClasspathEntry::new(EntryKind::Source, project.full_path(location));
    e.location = Some(location.to_path_buf());
    e.output = output.map(Path::to_path_buf);
    e.attributes = vec![
        ("ignore_optional_problems".into(), "true".into()),
        ("m2e-apt".into(), "true".into()),
        ("maven.pomderived".into(), "true".into()),
        ("optional".into(), "true".into()),
    ];
    if test {
        e.attributes.push(("test".into(), "true".into()));
    }
    e
}

/// m2e's project preferences (`ResolverConfiguration`).
const M2E_PREFS: &str = ".settings/org.eclipse.m2e.core.prefs";

/// The selected profiles of m2e's persisted `ResolverConfiguration`.
fn resolver_configuration(dir: &Path, name: &str) -> String {
    super::prefs::read_properties(&super::metadata::resolve(dir, name, M2E_PREFS))
        .and_then(|p| p.get("activeProfiles").cloned())
        .unwrap_or_default()
}

/// `IProjectConfigurationManager.setResolverConfiguration`: persist the
/// selected profiles (with `resolveWorkspaceProjects`).
pub fn write_resolver_configuration(dir: &Path, name: &str, selected_profiles: &str) -> std::io::Result<()> {
    let path = super::metadata::resolve(dir, name, M2E_PREFS);
    let mut prefs = super::prefs::read_properties(&path).unwrap_or_default();
    prefs.insert("activeProfiles".into(), selected_profiles.to_owned());
    prefs.insert("eclipse.preferences.version".into(), "1".into());
    prefs.insert("resolveWorkspaceProjects".into(), "true".into());
    prefs.insert("version".into(), "1".into());
    super::prefs::write_properties(&path, &prefs)
}

const MISSING_VERSION_MOJO: &str = include_str!("m2e_missing_version.txt");

/// The `<dependency>` of `group:artifact` in the pom `text`: the 0-based line
/// and 1-based column of its start tag.
fn dependency_position(text: &str, group: &str, artifact: &str) -> Option<(u32, u32)> {
    let repaired;
    let doc = match roxmltree::Document::parse(text) {
        Ok(doc) => doc,
        Err(_) => {
            repaired = repaired_xml(text)?;
            roxmltree::Document::parse(&repaired).ok()?
        }
    };
    let node = doc
        .root_element()
        .children()
        .filter(|n| n.has_tag_name("dependencies"))
        .flat_map(|n| n.children().filter(|c| c.has_tag_name("dependency")))
        .find(|n| {
            child_text(*n, "groupId").as_deref() == Some(group)
                && child_text(*n, "artifactId").as_deref() == Some(artifact)
        })?;
    let pos = doc.text_pos_at(node.range().start);
    Some((pos.row - 1, pos.col))
}

/// The line holding the end of the `<project>` start tag and its length.
fn root_tag_end_line(text: &str) -> (u32, u32) {
    let repaired;
    let text = match roxmltree::Document::parse(text) {
        Ok(_) => text,
        Err(_) => {
            repaired = repaired_xml(text).unwrap_or_else(|| text.to_owned());
            repaired.as_str()
        }
    };
    let start = text.find("<project").unwrap_or(0);
    let end = text[start..].find('>').map_or(start, |i| start + i);
    let line = text[..end].matches('\n').count();
    let line_text = text.lines().nth(line).unwrap_or("");
    (line as u32, line_text.chars().count() as u32)
}

/// The markers m2e puts on the `pom.xml` of a project whose dependencies
/// have no version or cannot be resolved.
fn pom_markers(pom: &Path, model: &Model, missing_artifacts: &[Dep]) -> Vec<Marker> {
    let Ok(text) = std::fs::read_to_string(pom) else {
        return Vec::new();
    };
    let marker = |message: String, range: (u32, u32, u32)| Marker {
        resource: Some(pom.to_path_buf()),
        message,
        severity: 1,
        code: "0".to_owned(),
        range: Some(range),
        derived: false,
    };
    let mut out = Vec::new();
    let missing_version: Vec<&Dep> = model
        .deps
        .iter()
        .filter(|d| d.version.is_none() && d.scope.as_deref() != Some("import"))
        .collect();
    for dep in &missing_version {
        let Some((line, column)) = dependency_position(&text, &dep.group, &dep.artifact) else {
            continue;
        };
        out.push(marker(
            format!(
                "Project build error: 'dependencies.dependency.version' for {}:{}:{} is missing.",
                dep.group,
                dep.artifact,
                dep.typ.as_deref().unwrap_or("jar")
            ),
            (line, 1, column + 11),
        ));
        let (root_line, root_length) = root_tag_end_line(&text);
        for (goal, execution, phase) in [
            ("resources", "default-resources", "process-resources"),
            ("testResources", "default-testResources", "process-test-resources"),
        ] {
            out.push(marker(
                MISSING_VERSION_MOJO
                    .replace("{GOAL}", goal)
                    .replace("{EXECUTION}", execution)
                    .replace("{PHASE}", phase)
                    .replace("{GROUP}", &dep.group)
                    .replace("{ARTIFACT}", &dep.artifact),
                (root_line, root_length.saturating_sub(8), root_length),
            ));
        }
    }
    for dep in missing_artifacts {
        let Some((line, column)) = dependency_position(&text, &dep.group, &dep.artifact) else {
            continue;
        };
        let classifier = match (dep.classifier.as_deref(), dep.typ.as_deref()) {
            (Some(c), _) => format!(":{c}"),
            (None, Some("test-jar")) => ":tests".to_owned(),
            _ => String::new(),
        };
        out.push(marker(
            format!(
                "Missing artifact {}:{}:jar{classifier}:{}",
                dep.group,
                dep.artifact,
                dep.version.as_deref().unwrap_or_default()
            ),
            (line, column, column + 11),
        ));
    }
    out
}

fn to_project(
    dir: &Path,
    name: &str,
    model: &Model,
    resolver: &mut Resolver,
    workspace: &HashMap<(String, String), (String, String)>,
    settings: &ImportSettings,
) -> Project {
    let mut project = Project::new(name, dir, ProjectKind::Maven);
    project.build_files = vec![dir.join(POM_FILE)];
    project.selected_profiles = resolver_configuration(dir, name);
    // m2e sets the project encoding from `project.build.sourceEncoding`.
    project.encoding = model.properties.get("project.build.sourceEncoding").cloned();
    if model.packaging == "pom" {
        project.natures = vec![super::MAVEN_NATURE.to_owned()];
        return project;
    }
    project.maven_compiler_configuration = Some(ConfiguredCompiler {
        configuration: CompilerConfiguration::from_model(model),
        settings: resolver.settings.clone(),
    });
    project.natures = vec![
        super::JAVA_NATURE.to_owned(),
        super::MAVEN_NATURE.to_owned(),
    ];
    let abs = |rel: &str| {
        if Path::new(rel).is_absolute() {
            PathBuf::from(rel)
        } else {
            dir.join(rel)
        }
    };
    let classes = abs(&model.output_dir);
    let test_classes = abs(&model.test_output_dir);
    let build_dir = abs(&model.build_dir);
    project.output = Some(classes.clone());

    let mut sources: Vec<ClasspathEntry> = Vec::new();
    let mut push = |e: ClasspathEntry| {
        if !sources.iter().any(|s| s.path == e.path) {
            sources.push(e);
        }
    };
    push(source_entry(
        &project,
        &abs(&model.source_dir),
        Some(&classes),
        false,
        false,
    ));
    for (s, t) in model.extra_sources.iter().filter(|(_, t)| !t) {
        push(source_entry(&project, &abs(s), Some(&classes), *t, false));
    }
    for resources in &model.resources {
        push(source_entry(&project, &abs(resources), Some(&classes), false, true));
    }
    push(source_entry(
        &project,
        &abs(&model.test_source_dir),
        Some(&test_classes),
        true,
        false,
    ));
    for (s, t) in model.extra_sources.iter().filter(|(_, t)| *t) {
        push(source_entry(
            &project,
            &abs(s),
            Some(&test_classes),
            *t,
            false,
        ));
    }
    for resources in &model.test_resources {
        push(source_entry(&project, &abs(resources), Some(&test_classes), true, true));
    }
    project.processors_disabled = model.compiler.get("proc").or_else(|| model.properties.get("maven.compiler.proc"))
        .is_some_and(|v| v == "none")
        || model.compiler_args.iter().any(|a| a == "-proc:none");
    if !project.processors_disabled {
    push(apt_entry(
        &project,
        &build_dir.join("generated-sources/annotations"),
        None,
        false,
    ));
    push(apt_entry(
        &project,
        &build_dir.join("generated-test-sources/test-annotations"),
        Some(&test_classes),
        true,
    ));
    }
    project.classpath = sources;

    let target = compiler_levels(model).1;
    // `addJREClasspathContainer`: the execution environment of the target
    // level when a compatible VM exists, else the workspace default JRE.
    let compatible = settings
        .vm_version
        .as_deref()
        .is_none_or(|vm| super::compare_java_versions(&target, vm) != std::cmp::Ordering::Greater);
    let jre_path = if compatible {
        format!(
            "{}/org.eclipse.jdt.internal.debug.ui.launcher.StandardVMType/JavaSE-{target}",
            super::JRE_CONTAINER
        )
    } else {
        super::JRE_CONTAINER.to_owned()
    };
    let mut jre = ClasspathEntry::new(EntryKind::Container, jre_path);
    jre.attributes
        .push(("maven.pomderived".into(), "true".into()));
    project.classpath.push(jre);

    let mut container = ClasspathEntry::new(EntryKind::Container, super::MAVEN_CONTAINER);
    container
        .attributes
        .push(("maven.pomderived".into(), "true".into()));
    let mut missing_artifacts: Vec<Dep> = Vec::new();
    for (dep, scope) in resolver.resolve(model) {
        let sibling = workspace.get(&(dep.group.clone(), dep.artifact.clone()))
            .filter(|(_, version)| dep.version.as_deref() == Some(version));
        if let Some((pname, _)) = sibling {
            let path = format!("/{pname}");
            if scope != "test" {
                // A module used by main code and as a test dependency is not test-only.
                for known in container.children.iter_mut().filter(|c| c.kind == EntryKind::Project && c.path == path) {
                    known.attributes.retain(|(key, _)| key != "test");
                }
            }
            if pname != name
                && !container
                    .children
                    .iter()
                    .any(|c| c.kind == EntryKind::Project && c.path == path)
            {
                let mut e = ClasspathEntry::new(EntryKind::Project, path);
                if scope == "test" {
                    e.attributes.push(("test".into(), "true".into()));
                }
                e.attributes
                    .push(("maven.pomderived".into(), "true".into()));
                container.children.push(e);
            }
            continue;
        }
        if dep.typ.as_deref().is_some_and(|t| matches!(t, "pom" | "war" | "ear" | "zip" | "tar.gz")) {
            continue;
        }
        let Some(v) = dep.version.as_deref() else {
            continue;
        };
        let classifier = dep.artifact_classifier();
        let system = dep.system_path.as_ref().filter(|_| scope == "system").map(PathBuf::from);
        let jar = match resolver.artifact_jar(&dep.group, &dep.artifact, v, classifier) {
            _ if system.is_some() => system.clone().filter(|jar| jar.is_file()),
            Some(j) => Some(j),
            None => resolver.download_artifact(&dep.group, &dep.artifact, v, classifier, "jar"),
        };
        let jar = match jar {
            Some(jar) => jar,
            None => {
                let expected = system.unwrap_or_else(|| resolver
                    .local_repo
                    .join(super::download::artifact_path(&dep.group, &dep.artifact, v, classifier, "jar")));
                if let Some(direct) = model
                    .deps
                    .iter()
                    .find(|d| d.group == dep.group && d.artifact == dep.artifact)
                {
                    missing_artifacts.push(direct.clone());
                }
                let mut e = ClasspathEntry::new(EntryKind::Library, expected.to_string_lossy().into_owned());
                e.attributes.push(("maven.groupId".into(), dep.group.clone()));
                e.attributes.push(("maven.artifactId".into(), dep.artifact.clone()));
                e.attributes.push(("maven.version".into(), v.to_owned()));
                e.attributes.push(("maven.scope".into(), scope.clone()));
                if scope == "test" {
                    e.attributes.push(("test".into(), "true".into()));
                }
                e.attributes.push(("maven.pomderived".into(), "true".into()));
                e.location = Some(expected);
                container.children.push(e);
                continue;
            }
        };
        let mut source = source_attachment(&jar);
        if source.is_none() && settings.maven.download_sources {
            source =
                resolver.download_artifact(&dep.group, &dep.artifact, v, Some("sources"), "jar");
        }
        let mut e = ClasspathEntry::new(EntryKind::Library, jar.to_string_lossy().into_owned());
        let javadoc = jar.with_file_name(format!("{}-{v}-javadoc.jar", dep.artifact));
        if javadoc.is_file() {
            e.attributes.push((
                "javadoc_location".into(),
                format!("jar:file:{}!/", javadoc.to_string_lossy()),
            ));
        }
        e.attributes
            .push(("maven.groupId".into(), dep.group.clone()));
        e.attributes
            .push(("maven.artifactId".into(), dep.artifact.clone()));
        e.attributes.push(("maven.version".into(), v.to_owned()));
        if let Some(c) = classifier {
            e.attributes.push(("maven.classifier".into(), c.to_owned()));
        }
        e.attributes.push(("maven.scope".into(), scope.clone()));
        if scope == "test" {
            e.attributes.push(("test".into(), "true".into()));
        }
        e.attributes
            .push(("maven.pomderived".into(), "true".into()));
        e.location = Some(jar);
        e.source_attachment = source;
        container.children.push(e);
    }
    project.classpath.push(container);
    project
        .markers
        .extend(pom_markers(&dir.join(POM_FILE), model, &missing_artifacts));

    project.annotation_processor_path = resolver.processor_path(model);
    project.options = compiler_options(model, dir, name, settings.vm_version.as_deref());
    let processing = super::metadata::processes_annotations(&project);
    project.options.insert(
        "org.eclipse.jdt.core.compiler.processAnnotations".into(),
        if processing { "enabled" } else { "disabled" }.into(),
    );
    // Explicit raw libraries retained by m2e have authoritative attachments.
    if let Ok(xml) = std::fs::read_to_string(super::metadata::resolve(dir, name, ".classpath")) {
        let mut raw = project.clone();
        raw.classpath.clear();
        super::eclipse::apply_classpath(&mut raw, &xml);
        for entry in raw
            .classpath
            .into_iter()
            .filter(|e| e.kind == EntryKind::Library)
        {
            for container in &mut project.classpath {
                container.children.retain(|e| e.location != entry.location);
            }
            project.classpath.push(entry);
        }
    }
    project
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpolates_nested_properties() {
        let mut p = BTreeMap::new();
        p.insert("a".into(), "${b}-x".into());
        p.insert("b".into(), "1".into());
        assert_eq!(interpolate("v${a}", &p), "v1-x");
        assert_eq!(interpolate("${missing}", &p), "${missing}");
    }

    #[test]
    fn parses_compiler_config() {
        let pom = parse_pom(
            r#"<project><artifactId>x</artifactId><build><plugins><plugin>
            <artifactId>maven-compiler-plugin</artifactId>
            <configuration><source>1.8</source></configuration></plugin></plugins></build></project>"#,
        )
        .unwrap();
        assert_eq!(pom.compiler["source"], "1.8");
    }
}
