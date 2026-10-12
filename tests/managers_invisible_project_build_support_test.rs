//! Port of `org.eclipse.jdt.ls.core.internal.managers.InvisibleProjectBuildSupportTest`.
//!
//! `projectsManager.fileChanged` is a `workspace/didChangeWatchedFiles`
//! notification, `UpdateClasspathJob.updateClasspath(project, libraries)` a
//! `java.project.referencedLibraries` settings change; the raw classpath is
//! read from `java.project.getSettings` (which leaves the JRE container out)
//! and source attachments from `java.project.resolveSourceAttachment`.
//! `Preferences.createFrom`/`ReferencedLibraries` are checked on the Rust
//! port (`project::ReferencedLibraries`).
//!
//! `Job.getJobManager().addJobChangeListener(..)` counting the scheduled
//! `UpdateClasspathJob`s has no LSP counterpart. Each job that changes the
//! classpath ends in a `language/eventNotification` of type `ClasspathUpdated`
//! (100), so the number of those notifications stands in for the number of
//! job invocations.

mod common;

#[path = "../src/project/mod.rs"]
#[allow(dead_code, unused_imports)]
mod project;

use common::jdtls::*;
use common::projects::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const CREATED: u32 = 1;
const DELETED: u32 = 3;

fn workspace() -> Workspace {
    let mut ws = Workspace::new();
    ws.settings = json!({ "java": { "maven": { "downloadSources": true } } });
    ws
}

fn create_source_folder_with_missing_libs(ws: &Workspace, name: &str) -> PathBuf {
    let project_folder = ws
        .dir
        .parent()
        .unwrap()
        .join(format!("{name}{}", std::process::id()));
    std::fs::create_dir_all(&project_folder).unwrap();
    copy_dir(
        &fixtures_dir().join("projects/eclipse/source-attachment/src"),
        &project_folder,
    );
    canonical(&project_folder)
}

fn add_libs(project: &Path) {
    let lib = project.join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    for jar in ["foo.jar", "foo-sources.jar"] {
        std::fs::copy(
            fixtures_dir()
                .join("projects/eclipse/source-attachment")
                .join(jar),
            lib.join(jar),
        )
        .unwrap();
    }
}

/// The library entries of the project at `root`.
fn libraries(ws: &mut Workspace, root: &Path) -> Vec<Value> {
    ws.classpath_entries(root)
        .into_iter()
        .filter(|e| e["kind"] == json!(CPE_LIBRARY))
        .collect()
}

fn last_segment(v: &Value) -> String {
    Path::new(v.as_str().unwrap_or(""))
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `getSourceAttachmentPath()` of the library holding `fqn`.
fn source_attachment(ws: &mut Workspace, root: &Path, fqn: &str) -> Option<String> {
    ws.wait_for_background_jobs();
    let project = invisible_project_name(root);
    let class_file = ws.class_file_uri(&project, fqn);
    let r = ws.execute(
        "java.project.resolveSourceAttachment",
        vec![json!(json!({ "classFileUri": class_file }).to_string())],
    );
    r["attributes"]["sourceAttachmentPath"]
        .as_str()
        .map(str::to_owned)
}

fn set_referenced_libraries(ws: &mut Workspace, libraries: Value) {
    let mut settings = ws.settings.clone();
    settings["java"]["project"]["referencedLibraries"] = libraries;
    ws.update_settings(settings);
    ws.wait_for_background_jobs();
}

#[test]
fn test_dynamic_lib_detection() {
    let mut ws = workspace();
    let project_folder = create_source_folder_with_missing_libs(&ws, "dynamicLibDetection");
    ws.import_root_folder(&project_folder, Some("Test.java"));
    let errors = ws.error_markers(&project_folder);
    assert_eq!(
        2,
        errors.len(),
        "Unexpected errors {}",
        markers_to_string(&errors)
    );

    //Add jars to fix compilation errors
    add_libs(&project_folder);
    let lib_path = project_folder.join("lib");
    let jar = lib_path.join("foo.jar");
    ws.files_changed(&[(&jar, CREATED)]);
    {
        // raw classpath: [JRE container, source, foo.jar]
        ws.wait_for_background_jobs();
        let classpath = ws.classpath_entries(&project_folder);
        assert_eq!(2, classpath.len(), "Unexpected classpath:\n{classpath:#?}");
        assert_eq!("foo.jar", last_segment(&classpath[1]["path"]));
        assert_eq!(
            Some("foo-sources.jar".to_owned()),
            source_attachment(&mut ws, &project_folder, "foo.bar").map(|s| last_segment(&json!(s)))
        );
    }

    //remove sources
    let sources = lib_path.join("foo-sources.jar");
    std::fs::remove_file(&sources).ok();
    ws.files_changed(&[(&sources, DELETED)]);
    {
        let classpath = ws.classpath_entries(&project_folder);
        assert_eq!(2, classpath.len(), "Unexpected classpath:\n{classpath:#?}");
        assert_eq!("foo.jar", last_segment(&classpath[1]["path"]));
        assert_eq!(None, source_attachment(&mut ws, &project_folder, "foo.bar"));
    }
    ws.assert_no_errors(&project_folder);

    //remove lib folder
    std::fs::remove_file(&jar).ok(); //lib needs to be empty
    std::fs::remove_dir(&lib_path).ok();
    ws.files_changed(&[(&lib_path, DELETED)]);
    {
        let classpath = ws.classpath_entries(&project_folder);
        assert_eq!(1, classpath.len(), "Unexpected classpath:\n{classpath:#?}");
    }
    //back to square 1
    let errors = ws.error_markers(&project_folder);
    assert_eq!(
        2,
        errors.len(),
        "Unexpected errors {}",
        markers_to_string(&errors)
    );
}

#[test]
fn test_variable_reference_libraries() {
    let home = std::env::var("HOME").unwrap();
    let libraries = project::ReferencedLibraries::from_setting(&json!({
        "include": ["~/lib/foo.jar"],
        "exclude": ["~/lib/bar.jar"],
        "sources": { "~/library/bar.jar": "~/library/sources/bar-src.jar" }
    }))
    .unwrap();
    assert!(libraries.include[0].starts_with(&home));
    assert!(libraries.exclude[0].starts_with(&home));
    for (k, v) in &libraries.sources {
        assert!(k.starts_with(&home));
        assert!(v.starts_with(&home));
    }
    // `${java.home}` is the java.home system property of the server's JVM.
    std::env::set_var("JDTLS_JAVA_HOME", java_home());
    let jh = java_home();
    let libraries = project::ReferencedLibraries::from_setting(&json!({
        "include": ["${java.home}/lib/foo.jar"],
        "exclude": ["${java.home}/lib/bar.jar"],
        "sources": { "${java.home}/library/bar.jar": "${java.home}/library/sources/bar-src.jar" }
    }))
    .unwrap();
    assert!(libraries.include[0].starts_with(&jh));
    assert!(libraries.exclude[0].starts_with(&jh));
    for (k, v) in &libraries.sources {
        assert!(k.starts_with(&jh));
        assert!(v.starts_with(&jh));
    }
    let libraries =
        project::ReferencedLibraries::from_setting(&json!({ "include": ["${foo}"] })).unwrap();
    assert_eq!("${foo}", libraries.include[0]);
}

fn libs(
    include: &[&str],
    exclude: &[&str],
    sources: &[(&str, &str)],
) -> project::ReferencedLibraries {
    let set = |v: &[&str]| -> Vec<String> {
        let mut out: Vec<String> = v.iter().map(|s| s.to_string()).collect();
        out.sort();
        out.dedup();
        out
    };
    project::ReferencedLibraries {
        include: set(include),
        exclude: set(exclude),
        sources: sources
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect::<BTreeMap<_, _>>(),
    }
}

fn preferences(configuration: Value) -> project::ReferencedLibraries {
    let mut r = project::ImportSettings::from_settings(Some(&configuration)).referenced_libraries;
    r.include.sort();
    r.exclude.sort();
    r
}

#[test]
fn test_import_referenced_libraries_configuration() {
    {
        // Test import of configuration without specifying referenced libraries
        let libraries = project::ReferencedLibraries::jdtls_default();
        assert_eq!(
            libraries,
            preferences(json!({})),
            "Configuration with no corresponding field"
        );
    }
    let key = |v: Value| json!({ "java.project.referencedLibraries": v });
    {
        // Test import of referenced libraries with a shortcut list
        assert_eq!(
            libs(&["libraries/**/*.jar"], &[], &[]),
            preferences(key(json!(["libraries/**/*.jar"]))),
            "Configuration with shortcut include array"
        );
    }
    {
        // Test import of referenced libraries object with include
        assert_eq!(
            libs(&["libraries/**/*.jar"], &[], &[]),
            preferences(key(json!({ "include": ["libraries/**/*.jar"] }))),
            "Configuration with include"
        );
    }
    {
        // Test import of referenced libraries object with include and exclude
        assert_eq!(
            libs(&["libraries/**/*.jar"], &["libraries/sources/**"], &[]),
            preferences(key(
                json!({ "include": ["libraries/**/*.jar"], "exclude": ["libraries/sources/**"] })
            )),
            "Configuration with include and exclude"
        );
    }
    let sources = [("libraries/foo.jar", "libraries/foo-src.jar")];
    {
        // Test import of referenced libraries object with include and sources
        assert_eq!(
            libs(&["libraries/**/*.jar"], &[], &sources),
            preferences(key(
                json!({ "include": ["libraries/**/*.jar"], "sources": { "libraries/foo.jar": "libraries/foo-src.jar" } })
            )),
            "Configuration with include and sources"
        );
    }
    {
        // Test import of referenced libraries object with include, exclude and sources
        assert_eq!(
            libs(&["libraries/**/*.jar"], &["libraries/sources/**"], &sources),
            preferences(key(json!({
                "include": ["libraries/**/*.jar"],
                "exclude": ["libraries/sources/**"],
                "sources": { "libraries/foo.jar": "libraries/foo-src.jar" }
            }))),
            "Configuration with include, exclude and sources"
        );
    }
    {
        // Test import of referenced libraries with exclude and sources
        assert_eq!(
            libs(&[], &["libraries/sources/**"], &sources),
            preferences(key(
                json!({ "exclude": ["libraries/sources/**"], "sources": { "libraries/foo.jar": "libraries/foo-src.jar" } })
            )),
            "Configuration with exclude and sources"
        );
    }
    {
        // Test import of referenced libraries with only exclude
        assert_eq!(
            libs(&[], &["libraries/sources/**"], &[]),
            preferences(key(json!({ "exclude": ["libraries/sources/**"] }))),
            "Configuration with exclude"
        );
    }
    {
        // Test import of referenced libraries with only sources
        assert_eq!(
            libs(&[], &[], &sources),
            preferences(key(
                json!({ "sources": { "libraries/foo.jar": "libraries/foo-src.jar" } })
            )),
            "Configuration with sources"
        );
    }
}

#[test]
fn test_update_referenced_libraries() {
    let mut ws = workspace();
    let root = ws.copy_and_import_folder("singlefile/simple", Some("src/App.java"));
    let uri = file_uri(&root.join("src/App.java"));
    ws.open(&uri);
    let definitions = ws.request(
        "textDocument/definition",
        json!({ "textDocument": { "uri": uri }, "position": pos(0, 13) }),
    );

    // The original mylib.jar is an empty jar, so the GTD is not available
    assert_eq!(0, definitions.as_array().map_or(0, |a| a.len()));

    // replace it which contains the class 'mylib.A'
    let project_real_path = canonical(&root);
    let new_lib_path = project_real_path.join("mylib.jar");
    let referenced_library_path = project_real_path.join("lib/mylib.jar");
    std::fs::copy(&new_lib_path, &referenced_library_path).unwrap();

    set_referenced_libraries(&mut ws, json!(["lib/**/*.jar"]));

    let definitions = ws.request(
        "textDocument/definition",
        json!({ "textDocument": { "uri": uri }, "position": pos(0, 13) }),
    );
    assert_eq!(
        1,
        definitions.as_array().map_or(0, |a| a.len()),
        "{definitions}"
    );
}

/// `EventType.ClasspathUpdated`.
const CLASSPATH_UPDATED: u64 = 100;

fn is_classpath_updated(m: &Value) -> bool {
    m["method"] == "language/eventNotification" && m["params"]["eventType"] == json!(CLASSPATH_UPDATED)
}

/// Forget the `ClasspathUpdated` events received so far (the listener is added).
fn start_counting_classpath_updates(ws: &mut Workspace) {
    ws.wait_for_background_jobs();
    ws.client().notifications.retain(|m| !is_classpath_updated(m));
}

/// The number of `UpdateClasspathJob` invocations since
/// [`start_counting_classpath_updates`]: waits for the jobs to finish first.
fn classpath_updates(ws: &mut Workspace) -> usize {
    ws.wait_for_background_jobs();
    ws.client()
        .settle(Duration::from_millis(1500), Duration::from_secs(30));
    ws.client()
        .notifications
        .iter()
        .filter(|m| is_classpath_updated(m))
        .count()
}

/// The raw classpath entry (JRE container left out) for the library `name`.
fn library_entry(ws: &mut Workspace, root: &Path, name: &str) -> Option<Value> {
    libraries(ws, root)
        .into_iter()
        .find(|e| last_segment(&e["path"]) == name)
}

/// `getSourceAttachmentPath()` of the library `jar` (a path relative to the
/// project) that holds `foo.bar`, taken from the class file URI of whichever
/// jar the server finds first.
fn source_attachment_of(ws: &mut Workspace, root: &Path, jar: &str) -> Option<String> {
    ws.wait_for_background_jobs();
    let project = invisible_project_name(root);
    let found = ws.class_file_uri(&project, "foo.bar");
    let (dir, name) = jar.rsplit_once('/').unwrap_or(("", jar));
    let relative = if dir.is_empty() {
        name.to_owned()
    } else {
        format!("{dir}%5C/{name}")
    };
    let uri = found
        .replace("jdt://contents/foo.jar/", &format!("jdt://contents/{name}/"))
        .replace("lib%5C/foo.jar", &relative);
    let r = ws.execute(
        "java.project.resolveSourceAttachment",
        vec![json!(json!({ "classFileUri": uri }).to_string())],
    );
    r["attributes"]["sourceAttachmentPath"]
        .as_str()
        .map(str::to_owned)
}

#[test]
fn test_debounce_jar_detection() {
    let mut ws = workspace();
    let project_folder = create_source_folder_with_missing_libs(&ws, "dynamicLibDetection");
    ws.import_root_folder(&project_folder, Some("Test.java"));
    let errors = ws.error_markers(&project_folder);
    assert_eq!(
        2,
        errors.len(),
        "Unexpected errors {}",
        markers_to_string(&errors)
    );

    //Add jars to fix compilation errors
    add_libs(&project_folder);
    let lib_path = project_folder.join("lib");

    start_counting_classpath_updates(&mut ws);
    //Spam the service
    for _ in 0..50 {
        for jar in ["foo.jar", "foo-sources.jar"] {
            ws.client().notify(
                "workspace/didChangeWatchedFiles",
                json!({ "changes": [{ "uri": file_uri(&lib_path.join(jar)), "type": CREATED }] }),
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let invocations = classpath_updates(&mut ws);
    assert_eq!(
        1, invocations,
        "Update classpath job should have been invoked once"
    );

    // raw classpath: [JRE container, source, foo.jar]
    let classpath = ws.classpath_entries(&project_folder);
    assert_eq!(2, classpath.len(), "Unexpected classpath:\n{classpath:#?}");
    assert_eq!("foo.jar", last_segment(&classpath[1]["path"]));
    assert_eq!(
        Some("foo-sources.jar".to_owned()),
        source_attachment_of(&mut ws, &project_folder, "lib/foo.jar")
            .map(|s| last_segment(&json!(s)))
    );
}

#[test]
fn test_manually_reference_libraries() {
    let mut ws = workspace();
    let project_folder = create_source_folder_with_missing_libs(&ws, "dynamicLibDetection");
    ws.import_root_folder(&project_folder, Some("Test.java"));
    let errors = ws.error_markers(&project_folder);
    assert_eq!(
        2,
        errors.len(),
        "Unexpected errors {}",
        markers_to_string(&errors)
    );

    let source_attachment = fixtures_dir().join("projects/eclipse/source-attachment");
    let origin_binary = source_attachment.join("foo.jar");
    let origin_source = source_attachment.join("foo-sources.jar");

    let mut include: Vec<String> = Vec::new();
    let mut exclude: Vec<String> = Vec::new();
    let mut sources = serde_json::Map::new();

    // Include following jars (by lib/** detection)
    // - /lib/foo.jar
    // - /lib/foo-sources.jar
    let lib_folder = project_folder.join("lib");
    std::fs::create_dir_all(&lib_folder).unwrap();
    let foo_binary = lib_folder.join("foo.jar");
    let foo_source = lib_folder.join("foo-sources.jar");
    std::fs::copy(&origin_binary, &foo_binary).unwrap();
    std::fs::copy(&origin_source, &foo_source).unwrap();

    // Include following jars (by manually add include)
    // - /bar.jar
    // - /library/bar-src.jar
    let library_folder = project_folder.join("library");
    std::fs::create_dir_all(&library_folder).unwrap();
    let bar_binary = project_folder.join("bar.jar");
    let bar_source = library_folder.join("bar-src.jar");
    std::fs::copy(&origin_binary, &bar_binary).unwrap();
    std::fs::copy(&origin_source, &bar_source).unwrap();
    include.push(bar_binary.display().to_string());
    sources.insert(
        bar_binary.display().to_string(),
        json!(bar_source.display().to_string()),
    );

    // Exclude following jars (by manually add exclude)
    // - /lib/foo.jar
    exclude.push(foo_binary.display().to_string());

    // Before sending requests
    start_counting_classpath_updates(&mut ws);

    // Send two update request concurrently
    // Request sent by jdt.ls's lib detection
    ws.client().notify(
        "workspace/didChangeWatchedFiles",
        json!({ "changes": [{ "uri": file_uri(&foo_binary), "type": CREATED }] }),
    );
    // Request sent by third-party client
    let mut settings = ws.settings.clone();
    settings["java"]["project"]["referencedLibraries"] =
        json!({ "include": include, "exclude": exclude, "sources": sources });
    ws.update_settings(settings);
    let invocations = classpath_updates(&mut ws);
    assert_eq!(
        1, invocations,
        "Update classpath job should have been invoked once"
    );

    // The requests sent by `fileChanged` and `updateClasspath` is merged in queue,
    // So latter's `exclude: lib/foo.jar` comes into effect to block former's `include: lib/foo.jar`
    // raw classpath: [JRE container, source, bar.jar]
    let classpath = ws.classpath_entries(&project_folder);
    // Check only one jar file is added to classpath (foo.jar is excluded)
    assert_eq!(2, classpath.len(), "Unexpected classpath:\n{classpath:#?}");
    // Check the only added jar is bar.jar
    assert_eq!("bar.jar", last_segment(&classpath[1]["path"]));
    let attachment =
        source_attachment_of(&mut ws, &project_folder, "bar.jar").expect("source attachment");
    assert_eq!("bar-src.jar", last_segment(&json!(attachment)));
    // Check the source of bar.jar is in /library folder
    assert_eq!(
        "library",
        Path::new(&attachment)
            .parent()
            .and_then(Path::file_name)
            .unwrap()
            .to_string_lossy()
    );
}

#[test]
fn test_dynamic_reference_libraries() {
    let mut ws = workspace();
    let project_folder = create_source_folder_with_missing_libs(&ws, "dynamicLibDetection");
    ws.import_root_folder(&project_folder, Some("Test.java"));
    let errors = ws.error_markers(&project_folder);
    assert_eq!(
        2,
        errors.len(),
        "Unexpected errors {}",
        markers_to_string(&errors)
    );

    set_referenced_libraries(
        &mut ws,
        json!({
            "include": ["lib/foo.jar", "library/**/*.jar"],
            "exclude": ["library/sources/**"],
            "sources": { "library/bar.jar": "library/sources/bar-src.jar" }
        }),
    );

    let source_attachment = fixtures_dir().join("projects/eclipse/source-attachment");
    let origin_binary = source_attachment.join("foo.jar");
    let origin_source = source_attachment.join("foo-sources.jar");
    let lib_folder = project_folder.join("lib");
    std::fs::create_dir_all(&lib_folder).unwrap();
    let library_folder = project_folder.join("library");
    std::fs::create_dir_all(&library_folder).unwrap();
    let sources_folder = library_folder.join("sources");
    std::fs::create_dir_all(&sources_folder).unwrap();

    start_counting_classpath_updates(&mut ws);

    {
        // Include following jars (with detected source jar)
        // - /lib/foo.jar
        // - /lib/foo-sources.jar
        let foo_binary = lib_folder.join("foo.jar");
        let foo_source = lib_folder.join("foo-sources.jar");
        std::fs::copy(&origin_binary, &foo_binary).unwrap();
        std::fs::copy(&origin_source, &foo_source).unwrap();
        ws.files_changed(&[(&foo_binary, CREATED)]);
        let invocations = classpath_updates(&mut ws);
        // raw classpath: [JRE container, source, foo.jar]
        let classpath = ws.classpath_entries(&project_folder);
        let foo_entry = library_entry(&mut ws, &project_folder, "foo.jar");
        assert!(foo_entry.is_some(), "Cannot find foo binary");
        assert_eq!(
            1, invocations,
            "Update classpath job should have been invoked 1 times"
        );
        assert_eq!(2, classpath.len(), "Unexpected classpath:\n{classpath:#?}");
        assert_eq!(
            Some("foo-sources.jar".to_owned()),
            source_attachment_of(&mut ws, &project_folder, "lib/foo.jar")
                .map(|s| last_segment(&json!(s)))
        );
    }

    {
        // Include following jars (with manually addding source map):
        // - /library/bar.jar
        // - /library/sources/bar-src.jar
        let bar_binary = library_folder.join("bar.jar");
        let bar_source = sources_folder.join("bar-src.jar");
        std::fs::copy(&origin_binary, &bar_binary).unwrap();
        std::fs::copy(&origin_source, &bar_source).unwrap();
        ws.files_changed(&[(&bar_binary, CREATED)]);
        let invocations = classpath_updates(&mut ws);
        let classpath = ws.classpath_entries(&project_folder);
        let bar_entry = library_entry(&mut ws, &project_folder, "bar.jar");
        assert!(bar_entry.is_some(), "Cannot find bar binary");
        assert_eq!(
            2, invocations,
            "Update classpath job should have been invoked 2 times"
        );
        assert_eq!(3, classpath.len(), "Unexpected classpath:\n{classpath:#?}");
        assert_eq!(
            Some("bar-src.jar".to_owned()),
            source_attachment_of(&mut ws, &project_folder, "library/bar.jar")
                .map(|s| last_segment(&json!(s)))
        );
    }

    {
        // Include following jars (will be excluded):
        // - /library/sources/exclude.jar
        // - /library/sources/exclude-sources.jar
        let exclude_binary = sources_folder.join("exclude.jar");
        let exclude_source = sources_folder.join("exclude-sources.jar");
        std::fs::copy(&origin_binary, &exclude_binary).unwrap();
        std::fs::copy(&origin_source, &exclude_source).unwrap();
        ws.files_changed(&[(&exclude_binary, CREATED)]); // won't send update request
        let invocations = classpath_updates(&mut ws);
        assert_eq!(
            2, invocations,
            "Update classpath job should still have been invoked 2 times"
        );
        assert_eq!(
            3,
            ws.classpath_entries(&project_folder).len(),
            "Classpath length should still be 4"
        );
    }
}

/// `DependencyUtil.getArtifact(group, artifact, version, null)`: the jar in
/// the local Maven repository, resolved with `mvn dependency:get` when absent.
fn get_artifact(group: &str, artifact: &str, version: &str) -> PathBuf {
    let m2 = std::env::var("HOME").unwrap() + "/.m2/repository";
    let jar = PathBuf::from(m2)
        .join(group.replace('.', "/"))
        .join(artifact)
        .join(version)
        .join(format!("{artifact}-{version}.jar"));
    if !jar.exists() {
        let status = Command::new("mvn")
            .args(["-q", "dependency:get"])
            .arg(format!("-Dartifact={group}:{artifact}:{version}"))
            .status()
            .expect("run mvn");
        assert!(status.success(), "cannot resolve {group}:{artifact}:{version}");
    }
    jar
}

/// Hover at (line, character) of `uri`.
fn hover(ws: &mut Workspace, uri: &str, line: u32, character: u32) -> Value {
    ws.request(
        "textDocument/hover",
        json!({ "textDocument": { "uri": uri }, "position": pos(line, character) }),
    )
}

fn hover_contents(hover: &Value) -> Vec<Value> {
    hover["contents"].as_array().cloned().unwrap_or_default()
}

#[test]
fn test_dynamic_source_lookups() {
    let mut ws = workspace();
    let project = ws.copy_and_import_folder("singlefile/downloadSources", Some("UsingRemark.java"));
    let project_real_path = canonical(&project);

    // place remark artifact in lib folder
    let remark_file = get_artifact("com.kotcrab.remark", "remark", "1.2.0");
    std::fs::create_dir_all(project_real_path.join("lib")).unwrap();
    std::fs::copy(&remark_file, project_real_path.join("lib/remark.jar")).unwrap();

    // update classpath
    set_referenced_libraries(&mut ws, json!(["lib/**/*.jar"]));

    let errors = ws.error_markers(&project_real_path);
    assert_eq!(
        0,
        errors.len(),
        "Unexpected errors {}",
        markers_to_string(&errors)
    );

    assert!(
        library_entry(&mut ws, &project_real_path, "remark.jar").is_some(),
        "remark.jar is not on the classpath"
    );

    // construct hover request
    let standalone = file_uri(&project_real_path.join("UsingRemark.java"));
    ws.open(&standalone);

    let remark_attached = |ws: &mut Workspace| -> bool {
        let project = invisible_project_name(&project_real_path);
        ws.try_class_file_uri(&project, "com.overzealous.remark.Remark")
            .map(|uri| {
                let r = ws.execute(
                    "java.project.resolveSourceAttachment",
                    vec![json!(json!({ "classFileUri": uri }).to_string())],
                );
                r["attributes"]["sourceAttachmentPath"].is_string()
            })
            .unwrap_or(false)
    };

    // perform hover
    let mut retries = 0;
    let mut hover_result = Value::Null;
    while !remark_attached(&mut ws) && retries < 3 {
        retries += 1;
        let last_updated = remark_file.parent().unwrap().join("m2e-lastUpdated.properties");
        if last_updated.exists() {
            std::fs::remove_file(&last_updated).unwrap();
        }
        hover_result = hover(&mut ws, &standalone, 2, 3);
        if hover_contents(&hover_result).len() < 2 {
            ws.wait_for_background_jobs();
            ws.client().settle(Duration::from_secs(3), Duration::from_secs(60));
            hover_result = hover(&mut ws, &standalone, 2, 3);
        }
    }
    // verify library has source attachment
    assert!(remark_attached(&mut ws), "remark.jar has no source attachment");
    assert!(!hover_result.is_null());
    let javadoc = hover_contents(&hover_result)[1].as_str().unwrap_or("").to_owned();
    assert!(
        javadoc.contains("The class that manages converting HTML to Markdown"),
        "Unexpected Javadoc:{javadoc}"
    );

    // add another artifact to lib folder
    let jsoup_file = get_artifact("org.jsoup", "jsoup", "1.9.2");
    std::fs::copy(&jsoup_file, project_real_path.join("lib/jsoup.jar")).unwrap();

    // update classpath
    set_referenced_libraries(&mut ws, json!(["lib/**/*.jar"]));

    // perform hover
    let mut hover_result = hover(&mut ws, &standalone, 2, 3);
    if hover_contents(&hover_result).len() < 2 {
        ws.wait_for_background_jobs();
        ws.client().settle(Duration::from_secs(3), Duration::from_secs(60));
        hover_result = hover(&mut ws, &standalone, 2, 3);
    }

    // verify original library source attachment persists
    assert!(remark_attached(&mut ws), "remark.jar lost its source attachment");
    assert!(!hover_result.is_null());
    let javadoc = hover_contents(&hover_result)[1].as_str().unwrap_or("").to_owned();
    assert!(
        javadoc.contains("The class that manages converting HTML to Markdown"),
        "Unexpected Javadoc:{javadoc}"
    );
}
