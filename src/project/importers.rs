//! Project importers registered in extension order and used by workspace import.
use super::{ImportSettings, Workspace};
use std::{path::{Path, PathBuf}, sync::Arc};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImporterInfo {
    pub id: String,
    pub order: u32,
    pub class: String,
}

/// Rust counterpart of IProjectImporter. Registered implementations participate
/// in the same pipeline as the standard importers.
pub trait ProjectImporter: std::fmt::Debug + Send + Sync {
    fn info(&self) -> ImporterInfo;
    fn applies(&self, root: &Path, settings: &ImportSettings) -> bool;
    fn import_to_workspace(&self, root: &Path, settings: &ImportSettings, workspace: &mut Workspace,
        previous: Option<&Workspace>, configurations: Option<&[PathBuf]>);
}

#[derive(Debug, Clone)]
pub struct ImporterRegistry {
    entries: Vec<Arc<dyn ProjectImporter>>,
}
impl Default for ImporterRegistry {
    fn default() -> Self {
        Self { entries: [Builtin::Gradle, Builtin::Maven, Builtin::Eclipse, Builtin::Invisible]
            .into_iter().map(|importer| Arc::new(importer) as Arc<dyn ProjectImporter>).collect() }
    }
}
impl ImporterRegistry {
    pub fn register(&mut self, importer: Arc<dyn ProjectImporter>) {
        let id = importer.info().id;
        self.entries.retain(|entry| entry.info().id != id);
        self.entries.push(importer);
    }
    pub fn ordered(&self) -> Vec<Arc<dyn ProjectImporter>> {
        let mut entries = self.entries.clone();
        entries.sort_by_key(|entry| entry.info().order);
        entries
    }
    pub fn importers(&self) -> Vec<ImporterInfo> {
        self.ordered().iter().map(|entry| entry.info()).collect()
    }
}

#[derive(Debug)]
enum Builtin { Gradle, Maven, Eclipse, Invisible }
impl ProjectImporter for Builtin {
    fn info(&self) -> ImporterInfo {
        let (id, order, class) = match self {
            Self::Gradle => ("gradleProjectImporter", 300, "GradleProjectImporter"),
            Self::Maven => ("mavenProjectImporter", 400, "MavenProjectImporter"),
            Self::Eclipse => ("eclipseProjectImporter", 1000, "EclipseProjectImporter"),
            Self::Invisible => ("invisibleProjectImporter", 1500, "InvisibleProjectImporter"),
        };
        ImporterInfo { id: id.into(), order, class: class.into() }
    }
    fn applies(&self, _: &Path, settings: &ImportSettings) -> bool {
        match self { Self::Gradle => settings.gradle_enabled, Self::Maven => settings.maven_enabled, _ => true }
    }
    fn import_to_workspace(&self, root: &Path, settings: &ImportSettings, workspace: &mut Workspace,
        previous: Option<&Workspace>, configurations: Option<&[PathBuf]>) {
        let projects = match self {
            Self::Gradle => super::gradle::import(root, settings, workspace, configurations),
            Self::Maven => {
                let (projects, failed) = super::maven::import_with_failures(root, settings, workspace, configurations);
                workspace.failed_poms.extend(failed);
                projects
            }
            Self::Eclipse => super::eclipse::import(root, settings, workspace, configurations),
            Self::Invisible => { workspace.import_invisible(root, settings, previous, configurations); return; }
        };
        for project in projects { workspace.add(project); }
    }
}

pub fn importers() -> Vec<ImporterInfo> { ImporterRegistry::default().importers() }

#[cfg(test)]
mod projects_manager_test {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Exact behavior of the NoopImporter contributed by the upstream test bundle.
    #[derive(Debug)]
    struct NoopImporter { info: ImporterInfo, calls: Arc<AtomicUsize> }
    impl ProjectImporter for NoopImporter {
        fn info(&self) -> ImporterInfo { self.info.clone() }
        fn applies(&self, _: &Path, _: &ImportSettings) -> bool {
            self.calls.fetch_add(1, Ordering::SeqCst);
            false
        }
        fn import_to_workspace(&self, _: &Path, _: &ImportSettings, _: &mut Workspace,
            _: Option<&Workspace>, _: Option<&[PathBuf]>) {
            panic!("NoopImporter.applies is false");
        }
    }

    #[test]
    fn test_importers() {
        let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("eclipse.jdt.ls/org.eclipse.jdt.ls.tests/plugin.xml");
        let xml = std::fs::read_to_string(source).unwrap();
        let document = roxmltree::Document::parse(&xml).unwrap();
        let extension = document.descendants().find(|node| node.attribute("point") == Some("org.eclipse.jdt.ls.core.importers")).unwrap();
        let contribution = extension.children().find(|node| node.has_tag_name("importer")).unwrap();
        let info = ImporterInfo { id: contribution.attribute("id").unwrap().into(),
            order: contribution.attribute("order").unwrap().parse().unwrap(),
            class: contribution.attribute("class").unwrap().rsplit('.').next().unwrap().into() };
        let calls = Arc::new(AtomicUsize::new(0));
        let mut settings = ImportSettings::jdtls_defaults();
        settings.importers.register(Arc::new(NoopImporter { info, calls: calls.clone() }));
        let importers = settings.importers.importers();
        let count = importers.iter().filter(|importer| importer.class == "NoopImporter" || importer.class == "GradleProjectImporter").count();
        assert_eq!(2, count);
        let temporary = tempfile::tempdir().unwrap();
        let workspace = Workspace::import(&[temporary.path().to_owned()], &settings);
        assert_eq!(1, calls.load(Ordering::SeqCst));
        assert!(workspace.projects.is_empty());
    }
}
