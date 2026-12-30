//! Gradle project import (`GradleProjectImporter` and Buildship's
//! synchronization). The build is run through the Tooling API ([`model`]) and
//! its `EclipseProject` model becomes the Java project model. Where Gradle
//! cannot be run, the build scripts are read statically ([`fallback`]).

pub mod checksums;
pub mod config;
pub mod diagnostics;
mod fallback;
pub mod model;
pub mod persistence;
pub(crate) mod sha256;
pub mod util;

use super::detect::FileDetector;
use super::metadata;
use super::{
    compliance_options, normalize_java_version, ClasspathEntry, EntryKind, ImportSettings,
    Project, ProjectKind, Workspace,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub(crate) const BUILD_FILES: &[&str] = &[
    "build.gradle",
    "settings.gradle",
    "build.gradle.kts",
    "settings.gradle.kts",
];

pub fn import(
    root: &Path,
    settings: &ImportSettings,
    ws: &Workspace,
    configs: Option<&[PathBuf]>,
) -> Vec<Project> {
    let dirs: Vec<PathBuf> = match configs {
        Some(files) => {
            let non_gradle: Vec<&PathBuf> = ws
                .projects
                .iter()
                .filter(|p| !p.has_nature(super::GRADLE_NATURE))
                .map(|p| &p.location)
                .collect();
            let files: Vec<&PathBuf> = files
                .iter()
                .filter(|f| f.parent().is_none_or(|d| !non_gradle.iter().any(|p| *p == d)))
                .collect();
            super::importer_paths::find_project_path_by_configuration_name(
                &files,
                BUILD_FILES,
                false,
            )
        }
        None => {
            let mut detector = FileDetector::new(root, BUILD_FILES)
                .include_nested(false)
                .add_exclusions(["**/build", "**/bin"])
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
    let mut out = Vec::new();
    for dir in dirs {
        let dir = super::canonicalize_lenient(&dir);
        out.extend(import_dir(&dir, settings));
    }
    out
}

/// `GradleBuild.withConnection(c -> c.newBuild().forTasks(tasks).run())` on
/// the Gradle build rooted at `root`. `Ok(Some(message))` is a failing build.
pub fn run_tasks(
    root: &Path,
    settings: &ImportSettings,
    tasks: &[&str],
) -> Result<Option<String>, model::FetchError> {
    let mut config = config::get_build_configuration(root, &settings.gradle);
    infer_gradle_java_home(&mut config, settings);
    model::run_tasks(&config, &settings.gradle, tasks)
}

/// `GradleProjectImporter.upgradeGradleVersion`: point the wrapper of the build of the project at
/// `project_uri` to `gradle_version` and run the `wrapper` task. Returns the absolute path of
/// `gradle-wrapper.properties`; `None` when it can't be read or written.
pub fn upgrade_gradle_version(ws: &Workspace, settings: &ImportSettings, project_uri: &str, gradle_version: &str) -> Option<String> {
    let new_url = format!("https://services.gradle.org/distributions/gradle-{gradle_version}-bin.zip");
    let url = url::Url::parse(project_uri).ok();
    let project_folder = url.as_ref().and_then(crate::project::uri_to_path);
    let project = url.as_ref().and_then(|u| ws.project_for_uri(u)).filter(|p| p.has_nature(super::GRADLE_NATURE));
    let folder = match (&project, project_folder) {
        (Some(project), _) => build_root(project),
        (None, Some(folder)) => folder,
        (None, None) => return None,
    };
    let properties_file = folder.join("gradle/wrapper/gradle-wrapper.properties");
    let value_line = format!("distributionUrl={}", new_url.replace(':', "\\:"));
    let content = if properties_file.exists() {
        // `Properties.load` + `setProperty` + `store`: the other entries stay, the URL changes.
        let text = std::fs::read_to_string(&properties_file).ok()?;
        let mut replaced = false;
        let mut lines: Vec<String> = text
            .lines()
            .map(|line| {
                if line.trim_start().starts_with("distributionUrl") && !line.trim_start().starts_with('#') {
                    replaced = true;
                    value_line.clone()
                } else {
                    line.to_owned()
                }
            })
            .collect();
        if !replaced {
            lines.push(value_line);
        }
        lines.join("\n") + "\n"
    } else {
        std::fs::create_dir_all(properties_file.parent()?).ok()?;
        format!(
            "distributionBase=GRADLE_USER_HOME\ndistributionPath=wrapper/dists\n{value_line}\nzipStoreBase=GRADLE_USER_HOME\nzipStorePath=wrapper/dists\n"
        )
    };
    std::fs::write(&properties_file, content).ok()?;
    // The `wrapper` task refreshes the wrapper scripts and jar; its failure is ignored.
    if let Err(e) = run_tasks(&folder, settings, &["wrapper"]) {
        tracing::warn!("gradle wrapper task failed in {}: {e}", folder.display());
    }
    Some(properties_file.to_string_lossy().into_owned())
}

/// The root directory of the Gradle build that `project` belongs to
/// (`GradleCore.getWorkspace().getBuild(project)`): the project itself, or
/// the `connection.project.dir` of its Buildship preferences.
pub fn build_root(project: &Project) -> PathBuf {
    let prefs = metadata::resolve(&project.location, &project.name, ".settings/org.eclipse.buildship.core.prefs");
    let dir = super::prefs::read_properties(&prefs)
        .and_then(|p| p.get("connection.project.dir").cloned())
        .filter(|d| !d.is_empty());
    match dir {
        Some(rel) => super::canonicalize_lenient(&project.location.join(rel)),
        None => project.location.clone(),
    }
}

/// `GradleProjectImporter.inferGradleJavaHome`: a Gradle that cannot run on
/// the default JDK is launched with the newest JDK it supports.
fn infer_gradle_java_home(config: &mut config::BuildConfiguration, settings: &ImportSettings) {
    let gs = &settings.gradle;
    if gs.java_home.as_deref().is_some_and(|h| !h.trim().is_empty()) {
        return;
    }
    let java_version = match config::get_java_home(gs) {
        Some(home) => super::vm_version(&home),
        None => settings.vm_version.clone(),
    };
    let Some(gradle_version) = model::requested_version(config) else {
        return;
    };
    if util::is_incompatible(Some(&gradle_version), java_version.as_deref()) {
        let highest = util::get_highest_supported_java(&gradle_version);
        let installs = util::get_all_vm_installs(settings.runtime_registry.as_ref(), &gs.runtimes);
        if let Some(home) = util::get_jdk_to_launch_daemon(&installs, highest) {
            config.java_home = Some(home);
        }
    }
}

fn import_dir(dir: &Path, settings: &ImportSettings) -> Vec<Project> {
    let mut config = config::get_build_configuration(dir, &settings.gradle);
    infer_gradle_java_home(&mut config, settings);
    match model::fetch(&config, &settings.gradle) {
        Ok(m) => {
            let projects: Vec<Project> = m
                .project
                .flatten()
                .into_iter()
                .map(|p| project_from_model(p, settings))
                .collect();
            let mut projects = projects;
            compile_other_languages(&config, settings, dir, &mut projects);
            sync_annotation_processing(&config, settings, &projects);
            write_metadata(&m, &projects, &config, settings);
            projects
        }
        Err(model::FetchError::Unavailable(reason)) => {
            tracing::warn!(
                "Gradle is not available, reading {} statically: {reason}",
                dir.display()
            );
            fallback::import_build(dir)
        }
        Err(model::FetchError::Failed { message, causes }) => {
            tracing::error!("Gradle synchronization of {} failed: {message} {}", dir.display(), causes.join("; "));
            failed_import(dir, &message)
        }
    }
}

/// `GradleBuildSupport.compile`: build the Kotlin, Groovy, AspectJ and Scala
/// sources with Gradle and report the compilers' diagnostics.
fn compile_other_languages(
    config: &config::BuildConfiguration,
    settings: &ImportSettings,
    dir: &Path,
    projects: &mut [Project],
) {
    let gs = &settings.gradle;
    if !(gs.kotlin_support || gs.groovy_support || gs.aspectj_support || gs.scala_support) {
        return;
    }
    let output = match model::compile(config, gs) {
        Ok(o) if !o.tasks.is_empty() => o,
        Ok(_) => return,
        Err(e) => {
            tracing::warn!("Gradle compile of {} failed: {e}", dir.display());
            return;
        }
    };
    let options = diagnostics::ParseOptions::for_tasks(&output.tasks);
    for marker in diagnostics::parse(&output.stderr, options, dir) {
        let file = marker.resource.clone().unwrap_or_default();
        if let Some(p) = projects
            .iter_mut()
            .filter(|p| file.starts_with(&p.location))
            .max_by_key(|p| p.location.components().count())
        {
            p.markers.push(marker);
        }
    }
}

const GENERATED_SOURCES_PATH: &str = "bin/generated-sources/annotations";
const GENERATED_TEST_SOURCES_PATH: &str = "bin/generated-test-sources/annotations";
const APT_CORE_PREFS: &str = ".settings/org.eclipse.jdt.apt.core.prefs";

/// `-Akey=value` compiler arguments (`GradleUtils.parseProcessorOptions`).
pub fn parse_processor_options(compiler_args: &[String]) -> BTreeMap<String, Option<String>> {
    let mut options = BTreeMap::new();
    for arg in compiler_args {
        let Some(argument) = arg.strip_prefix("-A").filter(|a| !a.trim().is_empty()) else {
            continue;
        };
        match argument.find('=') {
            None => {
                options.insert(argument.to_owned(), None);
            }
            Some(0) => {}
            Some(i) => {
                let key = &argument[..i];
                if !key.chars().any(char::is_whitespace) {
                    options.insert(key.to_owned(), Some(argument[i + 1..].to_owned()));
                }
            }
        }
    }
    options
}

/// `GradleBuildSupport.syncAnnotationProcessingConfiguration`.
fn sync_annotation_processing(
    config: &config::BuildConfiguration,
    settings: &ImportSettings,
    projects: &[Project],
) {
    if !settings.gradle.annotation_processing || !projects.iter().any(Project::is_java) {
        return;
    }
    let apt = match model::annotation_processing(config, &settings.gradle) {
        Ok(apt) => apt,
        Err(e) => {
            tracing::warn!("Cannot read the annotation processing configuration: {e}");
            return;
        }
    };
    for project in projects.iter().filter(|p| p.is_java()) {
        let Some(info) = apt.get(&project.location) else {
            continue;
        };
        let apt_prefs = metadata::resolve(&project.location, &project.name, APT_CORE_PREFS);
        if info.processors.is_empty() {
            if super::prefs::read_properties(&apt_prefs)
                .is_some_and(|p| p.get("org.eclipse.jdt.apt.aptEnabled").is_some_and(|v| v == "true"))
            {
                let _ = metadata::write_prefs(
                    project,
                    APT_CORE_PREFS,
                    BTreeMap::from([("org.eclipse.jdt.apt.aptEnabled".to_owned(), "false".to_owned())]),
                );
            }
            continue;
        }
        let mut updates: BTreeMap<String, String> = BTreeMap::from([
            ("org.eclipse.jdt.apt.aptEnabled".to_owned(), "true".to_owned()),
            ("org.eclipse.jdt.apt.genSrcDir".to_owned(), GENERATED_SOURCES_PATH.to_owned()),
            (
                "org.eclipse.jdt.apt.genTestSrcDir".to_owned(),
                GENERATED_TEST_SOURCES_PATH.to_owned(),
            ),
        ]);
        for (key, value) in parse_processor_options(&info.compiler_args) {
            updates.insert(
                format!("org.eclipse.jdt.apt.processorOptions/{key}"),
                value.unwrap_or_default(),
            );
        }
        let mut factory_path = String::from("<factorypath>\n");
        for jar in &info.processors {
            factory_path.push_str(&format!(
                "    <factorypathentry kind=\"EXTJAR\" id=\"{}\" enabled=\"true\" runInBatchMode=\"false\"/>\n",
                jar.display()
            ));
        }
        factory_path.push_str("</factorypath>\n");
        let result = metadata::write_prefs(project, APT_CORE_PREFS, updates).and_then(|_| {
            metadata::write_if_changed(
                &metadata::resolve(&project.location, &project.name, ".factorypath"),
                &factory_path,
            )
        });
        if let Err(e) = result {
            tracing::warn!("Cannot write the annotation processing settings of {}: {e}", project.name);
        }
    }
}

/// A build that could not be synchronized keeps its Gradle project, with the
/// failure reported on it.
fn failed_import(dir: &Path, message: &str) -> Vec<Project> {
    let name = dir
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let mut p = Project::new(name, dir, ProjectKind::Gradle);
    p.natures = vec![super::GRADLE_NATURE.to_owned()];
    p.build_files = existing_build_files(dir);
    p.markers.push(super::Marker::project(message, 1, "0"));
    vec![p]
}

fn existing_build_files(dir: &Path) -> Vec<PathBuf> {
    BUILD_FILES
        .iter()
        .map(|f| dir.join(f))
        .filter(|f| f.is_file())
        .collect()
}

fn project_from_model(p: &model::ModelProject, settings: &ImportSettings) -> Project {
    let dir = super::canonicalize_lenient(&p.dir);
    let mut project = Project::new(&p.name, &dir, ProjectKind::Gradle);
    project.natures = p.natures.clone();
    if settings.gradle.scala_support {
        // `ScalaGradleSupport.cleanScalaProjects`: natures Eclipse does not know.
        project
            .natures
            .retain(|n| n == super::JAVA_NATURE || n == super::GRADLE_NATURE);
    }
    if !project.has_nature(super::GRADLE_NATURE) {
        project.natures.push(super::GRADLE_NATURE.to_owned());
    }
    project.build_files = existing_build_files(&dir);
    if project.is_java() {
        let mut options = super::prefs::read_properties(&metadata::resolve(
            &dir,
            &project.name,
            &format!(".settings/{}", metadata::JDT_CORE_PREFS_FILE),
        ))
        .unwrap_or_default();
        options.remove("eclipse.preferences.version");
        if let Some(java) = &p.java {
            if let Some(source) = java.source.as_deref().and_then(normalize_java_version) {
                let target = java
                    .target
                    .as_deref()
                    .and_then(normalize_java_version)
                    .unwrap_or_else(|| source.clone());
                options.extend(compliance_options(&source));
                options.insert(super::TARGET.to_owned(), target);
            }
        }
        project.options = options;
        project.classpath = classpath_from_model(&project, p, &dir);
        if settings.gradle.scala_support {
            project.classpath.retain(|e| {
                e.kind != EntryKind::Container
                    || e.is_jre_container()
                    || e.path == super::GRADLE_CONTAINER
            });
            // `ScalaGradleSupport.addDefaultScalaOutputPaths`
            for source_set in ["main", "test"] {
                let output = dir.join("build/classes/scala").join(source_set);
                let scala = dir.join("src").join(source_set).join("scala").is_dir() || output.exists();
                if scala && !project.classpath.iter().any(|e| e.location.as_deref() == Some(&output)) {
                    let mut entry = ClasspathEntry::new(EntryKind::Library, output.to_string_lossy().into_owned());
                    entry.location = Some(output);
                    project.classpath.push(entry);
                }
            }
        }
        project.output = Some(dir.join(default_output(p)));
    }
    project
}

/// Buildship keeps the default output folder apart from the source output folders.
fn default_output(p: &model::ModelProject) -> String {
    let output = p.output.clone().unwrap_or_else(|| "bin/default".to_owned());
    let nested = p.sources.iter().any(|s| {
        s.output
            .as_deref()
            .is_some_and(|o| o == output || o.starts_with(&format!("{output}/")))
    });
    if nested {
        format!("{output}-default")
    } else {
        output
    }
}

fn classpath_from_model(project: &Project, p: &model::ModelProject, dir: &Path) -> Vec<ClasspathEntry> {
    let mut classpath: Vec<ClasspathEntry> = Vec::new();
    for s in &p.sources {
        let location = if s.dir.as_os_str().is_empty() {
            dir.join(&s.path)
        } else {
            super::canonicalize_lenient(&s.dir)
        };
        let mut e = ClasspathEntry::new(EntryKind::Source, project.full_path(&location));
        e.output = s.output.as_deref().map(|o| dir.join(o));
        e.attributes = s.attributes.clone();
        e.inclusions = s.includes.clone();
        e.exclusions = s.excludes.clone();
        e.location = Some(location);
        // Buildship keeps one entry per folder: the last one (the init scripts
        // add generated folders that Gradle may already list).
        match classpath.iter_mut().find(|known| known.path == e.path) {
            Some(known) => *known = e,
            None => classpath.push(e),
        }
    }
    let jre = p
        .containers
        .iter()
        .find(|c| c.starts_with(super::JRE_CONTAINER))
        .map(|c| c.trim_end_matches('/').to_owned())
        .unwrap_or_else(|| super::JRE_CONTAINER.to_owned());
    classpath.push(ClasspathEntry::new(EntryKind::Container, jre));
    let mut container = ClasspathEntry::new(EntryKind::Container, super::GRADLE_CONTAINER);
    for d in &p.classpath {
        let mut e = ClasspathEntry::new(EntryKind::Library, d.file.to_string_lossy().into_owned());
        e.attributes = d.attributes.clone();
        e.exported = d.exported;
        e.source_attachment = d.source.clone();
        e.location = Some(d.file.clone());
        container.children.push(e);
    }
    for d in &p.project_dependencies {
        let mut e = ClasspathEntry::new(EntryKind::Project, format!("/{}", d.path.trim_start_matches('/')));
        e.attributes = d.attributes.clone();
        e.exported = d.exported;
        container.children.push(e);
    }
    classpath.push(container);
    classpath
}

/// `GradleBuildSupport.isBuildFile(resource)`: a Gradle script or
/// `gradle.properties` of a Gradle project, outside the output folder.
pub fn is_build_file(project: &Project, file: &Path) -> bool {
    let Some(name) = file.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let build_like = name == "gradle.properties"
        || name.ends_with(".gradle")
        || name.ends_with(".gradle.kts");
    if !(build_like && project.has_nature(super::GRADLE_NATURE) && file.starts_with(&project.location)) {
        return false;
    }
    if !project.is_java() {
        return true;
    }
    project.output.as_ref().is_none_or(|output| !file.starts_with(output))
}

fn relative_path(from: &Path, to: &Path) -> String {
    let from: Vec<_> = from.components().collect();
    let to_components: Vec<_> = to.components().collect();
    let common = from
        .iter()
        .zip(&to_components)
        .take_while(|(a, b)| a == b)
        .count();
    let mut parts: Vec<String> = vec!["..".to_owned(); from.len() - common];
    parts.extend(
        to_components[common..]
            .iter()
            .map(|c| c.as_os_str().to_string_lossy().into_owned()),
    );
    parts.join("/")
}

fn distribution_value(d: &config::GradleDistribution) -> String {
    match d {
        config::GradleDistribution::Wrapper => "GRADLE_DISTRIBUTION(WRAPPER)".to_owned(),
        config::GradleDistribution::FixedVersion(v) => format!("GRADLE_DISTRIBUTION(VERSION({v}))"),
        config::GradleDistribution::Local(p) => {
            format!("GRADLE_DISTRIBUTION(LOCAL_INSTALLATION({}))", p.display())
        }
    }
}

/// The files Buildship writes for the imported projects.
fn write_metadata(
    m: &model::GradleModel,
    projects: &[Project],
    config: &config::BuildConfiguration,
    settings: &ImportSettings,
) {
    let root = projects.first().map(|p| p.location.clone());
    for (p, project) in m.project.flatten().into_iter().zip(projects) {
        let mut builders: Vec<&str> = p
            .build_commands
            .iter()
            .map(String::as_str)
            .filter(|b| !settings.gradle.scala_support || *b == "org.eclipse.jdt.core.javabuilder")
            .collect();
        builders.push("org.eclipse.buildship.core.gradleprojectbuilder");
        let comment = format!("Project {} created by Buildship.", project.name);
        let result = (|| -> std::io::Result<()> {
            metadata::write_if_changed(
                &metadata::resolve(&project.location, &project.name, ".project"),
                &metadata::description(project, &comment, &builders, &settings.resource_filters),
            )?;
            if project.is_java() {
                metadata::write_if_changed(
                    &metadata::resolve(&project.location, &project.name, ".classpath"),
                    &super::classpath::formatted_classpath(project),
                )?;
                write_compliance(project, settings)?;
            }
            let mut prefs: BTreeMap<String, String> = BTreeMap::new();
            if Some(&project.location) == root.as_ref() {
                prefs.insert("arguments".into(), config.arguments.join(" "));
                prefs.insert("auto.sync".into(), config.auto_sync.to_string());
                prefs.insert("build.scans.enabled".into(), "false".into());
                prefs.insert(
                    "connection.gradle.distribution".into(),
                    distribution_value(&config.distribution),
                );
                prefs.insert("connection.project.dir".into(), String::new());
                prefs.insert(
                    "gradle.user.home".into(),
                    config
                        .gradle_user_home
                        .as_ref()
                        .map(|h| h.display().to_string())
                        .unwrap_or_default(),
                );
                prefs.insert(
                    "java.home".into(),
                    config
                        .java_home
                        .as_ref()
                        .map(|h| h.display().to_string())
                        .unwrap_or_default(),
                );
                prefs.insert("jvm.arguments".into(), config.jvm_arguments.join(" "));
                prefs.insert("offline.mode".into(), config.offline_mode.to_string());
                prefs.insert(
                    "override.workspace.settings".into(),
                    config.override_workspace_settings.to_string(),
                );
                prefs.insert("show.console.view".into(), "true".into());
                prefs.insert("show.executions.view".into(), "true".into());
            } else if let Some(root) = &root {
                prefs.insert(
                    "connection.project.dir".into(),
                    relative_path(&project.location, root),
                );
            }
            metadata::write_prefs(project, ".settings/org.eclipse.buildship.core.prefs", prefs)
        })();
        if let Err(e) = result {
            tracing::warn!("Cannot write the metadata of {}: {e}", project.name);
        }
    }
}

/// The compliance settings that differ from the workspace default.
fn write_compliance(project: &Project, settings: &ImportSettings) -> std::io::Result<()> {
    let default = settings.vm_version.clone().unwrap_or_else(|| settings.default_compliance());
    let updates: BTreeMap<String, String> = [super::COMPLIANCE, super::SOURCE, super::TARGET]
        .into_iter()
        .filter_map(|key| project.options.get(key).map(|v| (key, v)))
        .filter(|(_, v)| **v != default)
        .map(|(k, v)| (k.to_owned(), v.clone()))
        .collect();
    if updates.is_empty() {
        return Ok(());
    }
    metadata::write_prefs(
        project,
        &format!(".settings/{}", metadata::JDT_CORE_PREFS_FILE),
        updates,
    )
}
