//! Port of `org.eclipse.jdt.ls.core.internal.handlers.SharedIndexTest`.
//!
//! Upstream sets the `jdt.core.sharedIndexLocation` system property and the
//! `ClasspathEntry.SHARED_INDEX_LOCATION` field by reflection, then asserts
//! through `ClasspathEntry.getLibraryIndexLocation()` that the index of every
//! library entry of the project exists under that location. Here the property
//! is a JVM argument of the server (`oracle_java_options`), and the library
//! index location is computed the way JDT does: `<location>/<version>/<crc32 of
//! the library path>.index`. The only library of an empty project is the JRE's
//! `lib/jrt-fs.jar`.

mod common;
use common::jdtls::{java_home, test_default_options, Workspace};
use std::path::{Path, PathBuf};

fn find_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            find_files(&path, out);
        } else {
            out.push(path);
        }
    }
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

#[test]
fn test_shared_index() {
    let mut ws = Workspace::new();
    // `getWorkingProjectDirectory()/.index`
    let new_index_path = ws.dir.join(".index");
    ws.oracle_java_options.push(format!("-Djdt.core.sharedIndexLocation={}", new_index_path.display()));

    let _java_project = ws.new_empty_project(&test_default_options());
    // `IndexUtils.copyIndexesToSharedLocation()` runs when the server starts the projects.
    ws.wait_projects_built();

    // The resolved classpath library entries: the JRE system library.
    let library = PathBuf::from(java_home()).join("lib").join("jrt-fs.jar");
    assert!(library.exists(), "{}", library.display());
    let crc = crc32(library.to_string_lossy().as_bytes());
    let prefix = format!("{crc}.index");

    // Indexing of the library is asynchronous; `waitUntilIndexesReady`.
    let mut shared_index_file = None;
    for _ in 0..60 {
        let mut files = Vec::new();
        find_files(&new_index_path, &mut files);
        shared_index_file = files
            .into_iter()
            .find(|f| f.file_name().is_some_and(|n| n.to_string_lossy().starts_with(&prefix)));
        if shared_index_file.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    let shared_index_file = shared_index_file.expect("shared index file should exist");
    assert!(shared_index_file.exists(), "shared index file should exist");
    assert!(shared_index_file.starts_with(&new_index_path), "library index should be generated in shared location");
    // The shared file must be a JDT disk index, rather than a placeholder.
    let bytes = std::fs::read(&shared_index_file).unwrap();
    let length = usize::from(u16::from_be_bytes(bytes[..2].try_into().unwrap()));
    let version = shared_index_file.parent().unwrap().file_name().unwrap().to_str().unwrap();
    assert_eq!(format!("INDEX VERSION {version}").as_bytes(), &bytes[2..2 + length]);
    assert!(bytes.len() > 2 + length, "the native index has no document table");
    assert_eq!(
        std::fs::metadata(&library).unwrap().modified().unwrap(),
        std::fs::metadata(&shared_index_file).unwrap().modified().unwrap(),
        "shared index freshness must track its library",
    );
}
