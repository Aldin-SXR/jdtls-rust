//! Shared external-library indexes (`IndexUtils`). Native JDT writes the index
//! format; Rust selects the libraries and publishes fresh files atomically.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};

use crate::analysis::dispatcher::{Dispatcher, RequestContext};
use crate::project::Workspace;

pub async fn copy_indexes_to_shared_location(dispatcher: &Dispatcher, workspace: &Workspace) {
    let Some(location) = super::environment::get_property(Some("jdt.core.sharedIndexLocation"))
        .filter(|location| !location.trim().is_empty())
    else {
        return;
    };
    let context = RequestContext {
        files: Default::default(),
        classpath: Default::default(),
        source_level: "25".into(),
        options: Default::default(),
    };
    let result = publish_indexes(dispatcher, &context, workspace, Path::new(&location)).await;
    if let Err(error) = result {
        tracing::warn!("shared library index: {error:#}");
    }
}

async fn native(dispatcher: &Dispatcher, context: &RequestContext, query: Value) -> Result<Value> {
    let result = dispatcher.semantic_search(context, query).await?;
    if let Some(error) = result.get("error").and_then(Value::as_str) {
        return Err(anyhow!("{error}"));
    }
    Ok(result)
}

async fn publish_indexes(
    dispatcher: &Dispatcher,
    context: &RequestContext,
    workspace: &Workspace,
    location: &Path,
) -> Result<()> {
    let info = native(dispatcher, context, json!({"op": "libraryIndexInfo"})).await?;
    let version = info
        .get("version")
        .and_then(Value::as_str)
        .context("missing native index version")?;
    let directory = location.join(version);
    let running_vm = super::environment::get_property(Some("java.home")).map(|home| {
        crate::project::runtime::VmInstall::from_home(
            Path::new(&home),
            "running".into(),
            "Running VM".into(),
        )
    });
    let libraries: BTreeSet<_> = workspace
        .all_projects()
        .into_iter()
        .filter(|project| project.is_java())
        .flat_map(|project| {
            // An unresolved JRE container uses the bridge's running VM for
            // analysis, just as INCLUDE_RUNNING_VM does in Dispatcher.
            let fallback = if project.runtime.is_none()
                && project
                    .classpath
                    .iter()
                    .any(|entry| entry.is_jre_container())
            {
                running_vm
                    .as_ref()
                    .map(|vm| {
                        vm.libraries
                            .iter()
                            .map(|library| library.path.clone())
                            .collect()
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            project
                .libraries
                .into_iter()
                .map(|library| library.path)
                .chain(fallback)
        })
        .filter(|path| path.is_file() && !workspace.roots.iter().any(|root| path.starts_with(root)))
        .collect();
    if libraries.is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(&directory)?;
    for library in libraries {
        let modified = std::fs::metadata(&library)?.modified()?;
        let path = library.to_string_lossy().replace('\\', "/");
        let output = directory.join(format!("{}.index", crc32(path.as_bytes())));
        if std::fs::metadata(&output)
            .and_then(|metadata| metadata.modified())
            .ok()
            == Some(modified)
            && native(
                dispatcher,
                context,
                json!({
                    "op": "libraryIndexInfo", "archive": path, "output": output,
                }),
            )
            .await
            .is_ok()
        {
            continue;
        }
        // The final filename is visible only after native indexing and validation finish.
        let temporary = tempfile::NamedTempFile::new_in(&directory)?.into_temp_path();
        native(
            dispatcher,
            context,
            json!({
                "op": "writeLibraryIndex", "archive": path, "output": &*temporary,
            }),
        )
        .await?;
        std::fs::File::options()
            .write(true)
            .open(&temporary)?
            .set_modified(modified)?;
        temporary.persist(&output)?;
    }
    Ok(())
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ if crc & 1 == 1 { 0xEDB8_8320 } else { 0 };
        }
    }
    !crc
}
