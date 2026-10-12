//! Exact module documentation recorded from jdt.ls 1.58.0 with the real JDK 25.
//! Only the machine-specific JDK home is normalized in the snapshot.

mod common;
use common::completion::*;
use serde_json::{json, Value};

#[test]
fn module_documentation_matches_native_rendering() {
    let mut result = json!({});
    for markdown in [false, true] {
        let mut t = setup_with(settings_with(false, false));
        t.ws.oracle_java_options
            .push("-Djava.lsp.joinOnCompletion=true".into());
        t.ws.use_upstream_test_jdk("hello");
        t.ws.import_projects(&["eclipse/java25"]);
        t.ws.use_default_runtime("25");
        let runtime_home = t.ws.settings["java"]["configuration"]["runtimes"][0]["path"]
            .as_str()
            .unwrap()
            .replace('/', "%5C/");
        t.caps = Caps {
            resolve_documentation: true,
            markdown,
            ..Default::default()
        };
        let uri = url::Url::from_file_path(
            t.ws.project_root("java25")
                .join("src/main/java/org/sample/ImportModule.java"),
        )
        .unwrap()
        .to_string();
        let unit = t.get_working_copy_uri(
            &uri,
            "package org.sample;\n\nimport module java.\n\npublic class ImportModule {}\n",
        );
        let list = t.request_completions(&unit, "java.");
        for module in ["java.base", "java.sql", "java.compiler"] {
            let item = items(&list)
                .into_iter()
                .find(|item| item["kind"] == KIND_MODULE && item["label"] == module)
                .unwrap();
            let mut documentation = t.resolve(&item)["documentation"].clone();
            assert!(!documentation.is_null(), "{module}");
            let text = if markdown {
                &mut documentation["value"]
            } else {
                &mut documentation
            };
            *text = Value::String(text.as_str().unwrap().replace(&runtime_home, "${JDK25}"));
            result[if markdown { "markdown" } else { "plain" }][module] = documentation;
        }
    }
    let expected: Value =
        serde_json::from_str(include_str!("module_documentation_native.json")).unwrap();
    assert_eq!(expected, result);
}
