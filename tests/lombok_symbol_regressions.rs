//! Exact native symbols for the unchanged upstream Lombok @Data fixture.
mod common;
use common::jdtls::*;
use serde_json::{json, Value};

fn symbols(show_generated: bool, agent: bool) -> Value {
    let mut workspace = Workspace::new();
    workspace.capabilities["textDocument"]["documentSymbol"]["hierarchicalDocumentSymbolSupport"] = json!(false);
    if agent {
        let home = std::env::var("HOME").unwrap();
        workspace.oracle_java_options.push(format!("-javaagent:{home}/.m2/repository/org/projectlombok/lombok/1.18.32/lombok-1.18.32.jar"));
    }
    workspace.settings = json!({"java":{"symbols":{"includeGeneratedCode":show_generated},
        // Without an agent from the client, the server would load the project's Lombok itself.
        "jdt":{"ls":{"lombokSupport":{"enabled":agent}}}}});
    workspace.import_projects(&["maven/mavenlombok"]);
    let uri = workspace.class_uri("org.sample-mavenlombok", "org.sample.Test");
    let mut symbols = workspace.request("textDocument/documentSymbol", json!({"textDocument":{"uri":uri}}));
    for symbol in symbols.as_array_mut().expect("flat symbols") {
        symbol["location"]["uri"] = json!("Test.java");
    }
    symbols
}

#[test]
fn generated_methods_match_native_names_ranges_kinds_and_order() {
    let expected: Value = serde_json::from_str(include_str!("lombok_symbols_native.json")).unwrap();
    assert_eq!(expected, symbols(true, true));
}

#[test]
fn hiding_generated_methods_preserves_native_field_ranges() {
    let expected: Vec<Value> = serde_json::from_str::<Vec<Value>>(include_str!("lombok_symbols_native.json"))
        .unwrap().into_iter().filter(|symbol| !matches!(symbol["kind"].as_u64(), Some(6|9))).collect();
    assert_eq!(json!(expected), symbols(false, true));
}

#[test]
fn requesting_generated_symbols_without_an_agent_adds_no_methods() {
    let expected: Vec<Value> = serde_json::from_str::<Vec<Value>>(include_str!("lombok_symbols_native.json"))
        .unwrap().into_iter().filter(|symbol| !matches!(symbol["kind"].as_u64(), Some(6|9))).collect();
    assert_eq!(json!(expected), symbols(true, false));
}
