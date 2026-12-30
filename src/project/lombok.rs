//! Lombok changes the compiler through a Java agent, so its jar must be known
//! when the JVM starts. jdt.ls leaves passing `-javaagent` to the client;
//! this finds the jar the imported projects use, as the VS Code extension does.

use super::maven_support::compare_versions;
use super::Workspace;
use std::path::{Path, PathBuf};

/// The client setting that turns Lombok support off (the VS Code name).
pub const ENABLED: &str = "java.jdt.ls.lombokSupport.enabled";

/// Earlier versions cannot read the class files of current compilers.
const OLDEST: &str = "1.18.20";
const REPLACEMENT: &str = "1.18.42";

fn version(jar: &Path) -> Option<&str> {
    let version = jar.file_name()?.to_str()?.strip_prefix("lombok-")?.strip_suffix(".jar")?;
    // Not `lombok-mapstruct-binding-…`, nor a `-sources` jar.
    (version.starts_with(|c: char| c.is_ascii_digit()) && !version.ends_with("-sources") && !version.ends_with("-javadoc"))
        .then_some(version)
}

/// Whether the client passed a Lombok agent itself.
pub fn given_by_client() -> bool {
    std::env::args().any(|argument| argument.strip_prefix("-javaagent:")
        .is_some_and(|agent| agent.to_ascii_lowercase().contains("lombok")))
}

/// The Lombok agent for the projects in `ws`: the newest Lombok jar on a
/// classpath or processor path, as one compiler JVM serves every project.
pub fn agent(ws: &Workspace, maven: &super::maven::MavenSettings) -> Option<PathBuf> {
    let jar = project_jar(ws)?;
    if compare_versions(version(&jar)?, OLDEST).is_ge() {
        return Some(jar);
    }
    // As the VS Code extension does, use a newer Lombok than the project's.
    let resolver = super::maven::Resolver::with_settings(maven);
    let cached = resolver.local_repo.join(super::download::artifact_path("org.projectlombok", "lombok", REPLACEMENT, None, "jar"));
    let newer = if cached.is_file() { Some(cached) } else {
        resolver.download_artifact("org.projectlombok", "lombok", REPLACEMENT, None, "jar")
    };
    if newer.is_none() {
        tracing::error!("Lombok support is off: {} is older than {OLDEST} and {REPLACEMENT} cannot be downloaded", jar.display());
    }
    newer
}

fn project_jar(ws: &Workspace) -> Option<PathBuf> {
    ws.projects.iter()
        .flat_map(|p| p.libraries.iter().map(|library| &library.path).chain(p.annotation_processor_path.iter().flatten()))
        .filter(|jar| version(jar).is_some())
        .max_by(|a, b| compare_versions(version(a).unwrap(), version(b).unwrap()))
        .filter(|jar| super::jar::entry_names(jar).is_some_and(|names| names.iter().any(|n| n == "lombok/launch/Agent.class")))
        .cloned()
}

/// Whether a build file below `roots` names Lombok. Only a hint to start the
/// JVM after the import rather than twice: what is imported decides.
pub fn mentioned(roots: &[PathBuf]) -> bool {
    const MAX_DEPTH: usize = 6;
    let mut budget = 20_000usize;
    let mut pending: Vec<(PathBuf, usize)> = roots.iter().map(|root| (root.clone(), 0)).collect();
    while let Some((dir, depth)) = pending.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            budget -= 1;
            if budget == 0 {
                return false;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                let skipped = matches!(name.as_str(), "src" | "target" | "build" | "node_modules" | "bin" | "out")
                    || (name.starts_with('.') && name != ".mvn");
                if depth < MAX_DEPTH && !skipped {
                    pending.push((entry.path(), depth + 1));
                }
            } else if (matches!(name.as_str(), "pom.xml" | ".classpath") || name.ends_with(".gradle")
                || name.ends_with(".gradle.kts") || name.ends_with(".versions.toml") || version(Path::new(&name)).is_some())
                && (version(Path::new(&name)).is_some()
                    || std::fs::read(entry.path()).is_ok_and(|text| text.windows(6).any(|w| w == b"lombok")))
            {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_lombok_jar_itself_has_a_version() {
        assert_eq!(Some("1.18.42"), version(Path::new("/r/lombok-1.18.42.jar")));
        for other in ["lombok-1.18.42-sources.jar", "lombok-mapstruct-binding-0.2.0.jar", "lombok.jar"] {
            assert_eq!(None, version(Path::new(other)), "{other}");
        }
    }

    #[test]
    fn build_files_that_name_lombok_are_found_below_the_root() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("a/b/src")).unwrap();
        std::fs::write(root.path().join("a/b/src/pom.xml"), "lombok").unwrap();
        assert!(!mentioned(&[root.path().to_path_buf()]));
        std::fs::write(root.path().join("a/b/build.gradle"), "compileOnly 'org.projectlombok:lombok:1.18.42'").unwrap();
        assert!(mentioned(&[root.path().to_path_buf()]));
    }
}
