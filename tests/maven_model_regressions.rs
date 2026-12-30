//! Maven features real projects rely on, resolved from a `file://` repository
//! in a temporary folder. Regressions, not upstream ports; the expected
//! results were compared with jdt.ls 1.58.0 on equivalent projects.
#[path = "../src/project/mod.rs"]
#[allow(dead_code, unused_imports)]
mod project;

use project::maven::{MavenSettings, Resolver};
use project::{EntryKind, ImportSettings, Project, Workspace};
use std::path::{Path, PathBuf};

struct Fixture {
    dir: tempfile::TempDir,
}

fn dep(artifact: &str, version: &str, more: &str) -> String {
    format!("<dependency><groupId>t</groupId><artifactId>{artifact}</artifactId><version>{version}</version>{more}</dependency>")
}

impl Fixture {
    fn new() -> Self {
        Self { dir: tempfile::tempdir().unwrap() }
    }
    fn path(&self, path: &str) -> PathBuf {
        self.dir.path().canonicalize().unwrap().join(path)
    }
    fn write(&self, path: &str, text: &str) -> PathBuf {
        let path = self.path(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }
    /// Publish `t:artifact:version` with `body` in its POM.
    fn publish(&self, artifact: &str, version: &str, body: &str) {
        let base = format!("remote/t/{artifact}/{version}/{artifact}-{version}");
        self.write(&format!("{base}.pom"),
            &format!("<project><groupId>t</groupId><artifactId>{artifact}</artifactId><version>{version}</version>{body}</project>"));
        self.write(&format!("{base}.jar"), "jar");
    }
    fn repositories(&self) -> String {
        format!("<repositories><repository><id>own</id><url>file://{}</url></repository></repositories>", self.path("remote").display())
    }
    fn pom(&self, path: &str, artifact: &str, body: &str) -> PathBuf {
        self.write(path, &format!("<project><groupId>t</groupId><artifactId>{artifact}</artifactId><version>1</version>{body}</project>"))
    }
    fn resolver(&self) -> Resolver {
        let settings = MavenSettings {
            jdk_version: Some("21".into()),
            user_settings: Some(self.path("settings.xml")),
            ..Default::default()
        };
        let mut resolver = Resolver::with_settings(&settings);
        resolver.local_repo = self.path("local");
        resolver.repositories.clear();
        resolver
    }
    /// `artifact:version:scope` of what the POM at `pom` resolves to.
    fn resolve(&self, pom: &Path) -> Vec<String> {
        let mut resolver = self.resolver();
        let model = resolver.model(pom).unwrap();
        resolver.resolve(&model).iter()
            .map(|(d, scope)| format!("{}:{}:{scope}", d.artifact, d.version.as_deref().unwrap_or(""))).collect()
    }
    fn import(&self) -> Vec<Project> {
        self.write("settings.xml", &format!("<settings><offline>true</offline><localRepository>{}</localRepository></settings>", self.path("local").display()));
        let mut settings = ImportSettings::default();
        settings.maven.user_settings = Some(self.path("settings.xml"));
        project::maven::import(&self.path("ws"), &settings, &Workspace::default(), None)
    }
}

fn sources(project: &Project) -> Vec<String> {
    project.classpath.iter().filter(|e| e.kind == EntryKind::Source).filter_map(|e| e.location.as_ref())
        .map(|l| l.strip_prefix(&project.location).unwrap_or(l).to_string_lossy().into_owned()).collect()
}

fn dependencies(project: &Project) -> Vec<String> {
    project.classpath.iter().flat_map(|e| &e.children).map(|e| e.path.rsplit('/').next().unwrap().to_owned()).collect()
}

#[test]
fn a_repository_of_the_pom_serves_poms_and_jars() {
    let f = Fixture::new();
    f.publish("lib", "1.0", "");
    let pom = f.pom("ws/pom.xml", "app", &format!("{}<dependencies>{}</dependencies>", f.repositories(), dep("lib", "1.0", "")));
    let mut resolver = f.resolver();
    let model = resolver.model(&pom).unwrap();
    resolver.resolve(&model);
    let jar = resolver.download_artifact("t", "lib", "1.0", None, "jar").unwrap();
    assert_eq!(f.path("local/t/lib/1.0/lib-1.0.jar"), jar);
}

#[test]
fn a_mirror_replaces_the_repository() {
    let f = Fixture::new();
    f.publish("lib", "1.0", "<dependencies><dependency><groupId>t</groupId><artifactId>leaf</artifactId><version>2</version></dependency></dependencies>");
    f.write("settings.xml", &format!("<settings><mirrors><mirror><id>m</id><mirrorOf>*</mirrorOf><url>file://{}</url></mirror></mirrors></settings>", f.path("remote").display()));
    let pom = f.pom("ws/pom.xml", "app", &format!(
        "<repositories><repository><id>gone</id><url>file:///surely/absent</url></repository></repositories><dependencies>{}</dependencies>", dep("lib", "1.0", "")));
    assert_eq!(vec!["lib:1.0:compile", "leaf:2:compile"], f.resolve(&pom));
}

#[test]
fn a_version_range_takes_the_highest_version_inside_it() {
    let f = Fixture::new();
    f.publish("lib", "1.9", "");
    f.publish("lib", "1.10", "");
    f.write("remote/t/lib/maven-metadata.xml",
        "<metadata><versioning><versions><version>1.9</version><version>1.10</version><version>2.0</version></versions></versioning></metadata>");
    let pom = f.pom("ws/pom.xml", "app", &format!("{}<dependencies>{}</dependencies>", f.repositories(), dep("lib", "[1.0,2.0)", "")));
    assert_eq!(vec!["lib:1.10:compile"], f.resolve(&pom));
}

#[test]
fn a_child_property_changes_what_the_parent_manages() {
    let f = Fixture::new();
    f.pom("ws/pom.xml", "parent", &format!("<packaging>pom</packaging><properties><v>1</v></properties><dependencyManagement><dependencies>{}</dependencies></dependencyManagement>", dep("lib", "${v}", "")));
    let child = f.write("ws/kid/pom.xml", "<project><parent><groupId>t</groupId><artifactId>parent</artifactId><version>1</version></parent><artifactId>kid</artifactId><properties><v>2</v></properties><dependencies><dependency><groupId>t</groupId><artifactId>lib</artifactId></dependency></dependencies></project>");
    assert_eq!(vec!["lib:2:compile"], f.resolve(&child));
}

#[test]
fn management_applies_to_the_same_type_only() {
    let f = Fixture::new();
    let pom = f.pom("ws/pom.xml", "app", &format!("<dependencyManagement><dependencies>{}</dependencies></dependencyManagement><dependencies>{}</dependencies>",
        dep("lib", "2", "<type>pom</type>"), dep("lib", "1", "")));
    assert_eq!(vec!["lib:1:compile"], f.resolve(&pom));
    f.publish("user", "1", &format!("<dependencies>{}</dependencies>", dep("lib", "1", "")));
    let pom = f.pom("b/pom.xml", "b", &format!("{}<dependencyManagement><dependencies>{}</dependencies></dependencyManagement><dependencies>{}</dependencies>",
        f.repositories(), dep("lib", "2", "<type>pom</type>"), dep("user", "1", "")));
    assert_eq!(vec!["user:1:compile", "lib:1:compile"], f.resolve(&pom));
}

#[test]
fn active_profiles_contribute_dependencies() {
    let f = Fixture::new();
    let profile = |id: &str, activation: &str| format!("<profile><id>{id}</id><activation>{activation}</activation><dependencies>{}</dependencies></profile>", dep(id, "1", ""));
    let pom = f.pom("a/pom.xml", "a", &format!("<profiles>{}{}{}</profiles>",
        profile("new", "<jdk>[17,)</jdk>"), profile("old", "<jdk>1.8</jdk>"), profile("default", "<activeByDefault>true</activeByDefault>")));
    assert_eq!(vec!["new:1:compile"], f.resolve(&pom), "an active profile turns the default ones off");
    let pom = f.pom("b/pom.xml", "b", &format!("<profiles>{}{}</profiles>",
        profile("old", "<jdk>1.8</jdk>"), profile("default", "<activeByDefault>true</activeByDefault>")));
    assert_eq!(vec!["default:1:compile"], f.resolve(&pom));
}

#[test]
fn a_shared_dependency_gets_the_widest_scope() {
    let f = Fixture::new();
    let shared = format!("<dependencies>{}</dependencies>", dep("shared", "1", ""));
    f.publish("testing", "1", &shared);
    f.publish("main", "1", &shared);
    f.publish("shared", "1", &format!("<dependencies>{}</dependencies>", dep("leaf", "1", "")));
    let pom = f.pom("ws/pom.xml", "app", &format!("{}<dependencies>{}{}</dependencies>",
        f.repositories(), dep("testing", "1", "<scope>test</scope>"), dep("main", "1", "")));
    assert_eq!(vec!["testing:1:test", "main:1:compile", "shared:1:compile", "leaf:1:compile"], f.resolve(&pom));
}

#[test]
fn a_relocated_artifact_is_replaced_and_a_cycle_ends() {
    let f = Fixture::new();
    let moved = |to: &str| format!("<distributionManagement><relocation><artifactId>{to}</artifactId></relocation></distributionManagement>");
    f.publish("old", "1", &moved("new"));
    f.publish("new", "1", "");
    f.publish("ping", "1", &moved("pong"));
    f.publish("pong", "1", &moved("ping"));
    let pom = f.pom("ws/pom.xml", "app", &format!("{}<dependencies>{}{}</dependencies>", f.repositories(), dep("old", "1", ""), dep("ping", "1", "")));
    let resolved = f.resolve(&pom);
    assert_eq!("new:1:compile", resolved[0]);
    assert_eq!(2, resolved.len());
}

#[test]
fn source_and_resource_folders_of_the_build_are_used_and_inherited() {
    let f = Fixture::new();
    f.pom("ws/pom.xml", "parent", "<packaging>pom</packaging><modules><module>kid</module></modules><build><directory>out</directory><sourceDirectory>java</sourceDirectory><resources><resource><directory>${project.basedir}/cfg</directory></resource></resources></build>");
    f.write("ws/kid/pom.xml", "<project><parent><groupId>t</groupId><artifactId>parent</artifactId><version>1</version></parent><artifactId>kid</artifactId></project>");
    let projects = f.import();
    let kid = projects.iter().find(|p| p.name == "t-kid").unwrap();
    assert_eq!(vec!["java", "cfg", "src/test/java", "src/test/resources", "out/generated-sources/annotations", "out/generated-test-sources/test-annotations"], sources(kid));
    assert_eq!(Some(f.path("ws/kid/out/classes")), kid.output);
}

#[test]
fn a_system_dependency_is_its_system_path() {
    let f = Fixture::new();
    let jar = f.write("ws/lib/vendor.jar", "jar");
    f.pom("ws/pom.xml", "app", &format!("<dependencies>{}</dependencies>", dep("vendor", "1", "<scope>system</scope><systemPath>${project.basedir}/lib/vendor.jar</systemPath>")));
    let app = f.import().remove(0);
    assert_eq!(Some(&jar), app.classpath.iter().flat_map(|e| &e.children).next().unwrap().location.as_ref());
    assert!(app.markers.is_empty());
}

#[test]
fn a_module_brings_its_dependencies_and_only_its_own_version_is_a_project() {
    let f = Fixture::new();
    f.pom("ws/pom.xml", "parent", "<packaging>pom</packaging><modules><module>core</module><module>app</module><module>other</module></modules>");
    f.pom("ws/core/pom.xml", "core", &format!("<dependencies>{}</dependencies>", dep("lib", "1", "")));
    f.pom("ws/app/pom.xml", "app", &format!("<dependencies>{}</dependencies>", dep("core", "1", "")));
    f.pom("ws/other/pom.xml", "other", &format!("<dependencies>{}</dependencies>", dep("core", "7", "")));
    let projects = f.import();
    let of = |name: &str| dependencies(projects.iter().find(|p| p.name == format!("t-{name}")).unwrap());
    assert_eq!(vec!["t-core", "lib-1.jar"], of("app"));
    assert_eq!(vec!["core-7.jar"], of("other"));
}

#[test]
fn proc_none_leaves_out_the_generated_source_folders() {
    let f = Fixture::new();
    f.pom("ws/pom.xml", "app", "<properties><maven.compiler.proc>none</maven.compiler.proc></properties>");
    assert_eq!(vec!["src/main/java", "src/main/resources", "src/test/java", "src/test/resources"], sources(&f.import()[0]));
}
