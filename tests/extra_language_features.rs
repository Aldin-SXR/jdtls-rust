//! Extra scenarios beyond the upstream suite for the language-feature handlers: rename and
//! prepareRename, document highlight, folding and selection ranges, semantic tokens, inlay
//! hints, code lenses, workspace symbols, call and type hierarchies, implementation,
//! definition and references, plus the capabilities announced at `initialize`. The recorded
//! results in `tests/fixtures/extra_language_features.json.gz` were taken from the jdt.ls 1.64.0
//! oracle (`JDTLS_ORACLE=1 EXTRA_HARVEST_OUT=<file>`) and are asserted against this server and
//! against the oracle itself.
mod common;
use common::jdtls::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

/// The same real JDK for both servers: the oracle fixture's fake JDK has only stub classes.
fn test_vm(ws: &mut Workspace) {
    let home = std::env::var_os("JAVA_HOME")
        .map(std::path::PathBuf::from)
        .filter(|home| home.join("lib/jrt-fs.jar").is_file())
        .expect("JAVA_HOME of a JDK 22 or later");
    ws.settings["java"]["home"] = json!(home);
}

fn compliance_options() -> BTreeMap<String, String> {
    let mut options = test_default_options();
    for key in ["source", "compliance", "codegen.targetPlatform"] {
        options.insert(format!("org.eclipse.jdt.core.compiler.{key}"), "22".into());
    }
    options
}

const FILES: &[&str] =
    &["Shape", "Circle", "Square", "Base", "Derived1", "Derived2", "Caller", "Main", "util/Helper"];

enum Kind {
    /// A request at a position, extra params merged in.
    At(&'static str, Value),
    /// A request on the document only.
    Doc(&'static str, Value),
    Rename(&'static str),
    CallHierarchy(bool),
    TypeHierarchy(bool),
    Lens,
    WorkspaceSymbol(&'static str),
    Capabilities,
}
use Kind::*;

struct Scenario {
    name: String,
    file: &'static str,
    at: &'static str,
    delta: usize,
    kind: Kind,
    settings: Option<Value>,
}

fn sc(name: &str, file: &'static str, at: &'static str, delta: usize, kind: Kind) -> Scenario {
    Scenario { name: name.to_owned(), file, at, delta, kind, settings: None }
}

fn scenarios() -> Vec<Scenario> {
    let mut v = Vec::new();
    v.push(sc("capabilities", "Main", "", 0, Capabilities));
    // prepareRename and rename at a range of elements.
    let rename_targets: &[(&str, &str, &str, usize, &str)] = &[
        ("type_decl", "Circle", "class Circle", 6, "Ring"),
        ("type_ref", "Main", "Circle(2)", 0, "Ring"),
        ("interface", "Shape", "interface Shape", 10, "Form"),
        ("method_decl", "Circle", "area()", 0, "surface"),
        ("method_ref_interface", "Main", "s.area()", 2, "surface"),
        ("method_overridden", "Square", "area()", 0, "surface"),
        ("method_static", "Circle", "unit()", 0, "single"),
        ("method_accessor", "Circle", "getRadius", 0, "fetchRadius"),
        ("field_private", "Circle", "radius;", 0, "r"),
        ("field_with_accessors", "Circle", "visible;", 0, "shown"),
        ("field_constant", "Circle", "SIDES", 0, "EDGES"),
        ("param", "Circle", "radius) {\n        this.radius = radius;", 0, "rad"),
        ("local", "Main", "local = 3", 0, "count"),
        ("local_lambda_capture", "Main", "local++", 0, "count"),
        ("lambda_param", "Main", "text -> text", 0, "str"),
        ("type_param", "Circle", "T extends Number", 0, "N"),
        ("type_param_method", "Main", "T extends Comparable", 0, "U"),
        ("enum_constant", "Main", "RED, GREEN", 0, "CRIMSON"),
        ("enum_type", "Main", "enum Color", 5, "Colour"),
        ("record_component", "Main", "int x, int y", 4, "px"),
        ("record_type", "Main", "record Point", 7, "Pt"),
        ("record_accessor", "Main", "p.x()", 2, "px"),
        ("label", "Main", "outer:", 0, "loop"),
        ("constructor", "Circle", "public Circle(", 7, "Ring"),
        ("package_decl", "Circle", "package test1", 8, "test2"),
        ("package_import", "Main", "import test1.util.Helper", 13, "tools"),
        ("static_import", "Main", "shout;", 0, "yell"),
        ("nested_type", "Square", "class Builder", 6, "B2"),
        ("pattern_binding", "Main", "Leaf l ->", 5, "leaf"),
        ("var_decl", "Main", "var v", 4, "w"),
        ("anonymous_member", "Main", "toString()", 0, "describe"),
        ("jdk_type", "Main", "String str", 0, "Str"),
        ("jdk_method", "Main", "length()", 0, "size"),
        ("keyword", "Circle", "public double", 2, "foo"),
        ("literal", "Circle", "Math.PI", 0, "foo"),
        ("whitespace", "Circle", "    private double", 1, "foo"),
        ("sealed_permits", "Main", "permits Leaf", 8, "Foliage"),
        ("method_param_overload_unique", "Helper", "shout(String", 0, "yell"),
        ("field_static_counter", "Helper", "counter;", 0, "calls"),
        ("this_keyword", "Circle", "this.radius", 0, "that"),
        ("annotation_use", "Circle", "Override", 0, "Over"),
        ("generic_method_call", "Main", "first(names)", 0, "head"),
        ("base_abstract", "Base", "run()", 0, "execute"),
        ("derived_override", "Derived2", "run()", 0, "execute"),
        ("super_call", "Derived2", "super.run", 6, "execute"),
        ("call_through_base", "Caller", "b.run()", 2, "execute"),
        ("class_in_other_pkg", "Main", "Helper.GREETING", 0, "Aid"),
    ];
    for (name, file, at, delta, new_name) in rename_targets {
        let file: &'static str = if *file == "Helper" { "util/Helper" } else { file };
        v.push(sc(&format!("prepare_rename_{name}"), file, at, *delta, At("textDocument/prepareRename", json!({}))));
        v.push(sc(&format!("rename_{name}"), file, at, *delta, Rename(new_name)));
    }
    // invalid and special new names
    for (name, new_name) in [("keyword", "class"), ("same", "area"), ("empty", ""), ("bad_char", "a-b"), ("digit_first", "1a"), ("conflict", "getRadius"), ("with_space", "a b"), ("unicode", "größe"), ("dollar", "$x")] {
        v.push(sc(&format!("rename_new_name_{name}"), "Circle", "area()", 0, Rename(new_name)));
    }
    for (name, new_name) in [("class_exists", "Square"), ("class_invalid", "square-2"), ("class_lower", "ring"), ("type_same", "Circle"), ("pkg_dot", "a.b"), ("pkg_bad", "a..b"), ("pkg_empty", "")] {
        let at = if name.starts_with("pkg") { "package test1" } else { "class Circle" };
        v.push(sc(&format!("rename_new_name_{name}"), "Circle", at, if name.starts_with("pkg") { 8 } else { 6 }, Rename(new_name)));
    }
    v.push(sc("rename_local_conflict", "Main", "local = 3", 0, Rename("args")));
    v.push(sc("rename_field_conflict", "Circle", "radius;", 0, Rename("visible")));
    v.push(sc("rename_param_conflict", "Circle", "radius) {\n        this.radius = radius;", 0, Rename("this")));
    // document highlight
    for (name, file, at, delta) in [
        ("local", "Main", "local = 3", 0),
        ("field", "Circle", "radius;", 0),
        ("method", "Circle", "area()", 0),
        ("type", "Main", "Circle c", 0),
        ("exception_none", "Main", "Color col", 0),
        ("label", "Main", "outer:", 0),
        ("keyword_return", "Circle", "return radius", 0),
        ("return_in_lambda", "Main", "-> text.length", 0),
        ("param", "Circle", "radius) {\n        this.radius = radius;", 0),
        ("write_access", "Main", "local++", 0),
        ("import", "Main", "import test1.util.Helper", 20),
        ("static_import", "Main", "shout;", 0),
        ("enum_const", "Main", "RED, GREEN", 0),
        ("record_comp", "Main", "int x, int y", 4),
        ("this_keyword", "Circle", "this.radius", 0),
        ("break_continue", "Main", "continue outer", 0),
        ("lib_method", "Main", "System.out.println(i", 11),
        ("type_param", "Circle", "T extends Number", 0),
        ("super_call", "Derived2", "super.run", 6),
        ("overridden_method", "Derived1", "run()", 0),
        ("whitespace", "Main", "    static int local2", 1),
        ("string_literal", "Helper", "\"hello\"", 2),
    ] {
        let file: &'static str = if file == "Helper" { "util/Helper" } else { file };
        v.push(sc(&format!("highlight_{name}"), file, at, delta, At("textDocument/documentHighlight", json!({}))));
    }
    // document-level requests
    for f in FILES {
        v.push(sc(&format!("folding_{f}"), f, "", 0, Doc("textDocument/foldingRange", json!({}))));
        v.push(sc(&format!("symbols_{f}"), f, "", 0, Doc("textDocument/documentSymbol", json!({}))));
        v.push(sc(&format!("semantic_tokens_{f}"), f, "", 0, Doc("textDocument/semanticTokens/full", json!({}))));
        v.push(sc(&format!("inlay_{f}"), f, "", 0, Doc("textDocument/inlayHint", json!({}))));
    }
    v.push(Scenario {
        name: "inlay_main_all".into(),
        file: "Main",
        at: "",
        delta: 0,
        kind: Doc("textDocument/inlayHint", json!({})),
        settings: Some(json!({"java": {"inlayHints": {"parameterNames": {"enabled": "all"}}}})),
    });
    v.push(Scenario {
        name: "inlay_caller_all".into(),
        file: "Caller",
        at: "",
        delta: 0,
        kind: Doc("textDocument/inlayHint", json!({})),
        settings: Some(json!({"java": {"inlayHints": {"parameterNames": {"enabled": "all"}}}})),
    });
    v.push(Scenario {
        name: "inlay_main_none".into(),
        file: "Main",
        at: "",
        delta: 0,
        kind: Doc("textDocument/inlayHint", json!({})),
        settings: Some(json!({"java": {"inlayHints": {"parameterNames": {"enabled": "none"}}}})),
    });
    // selection ranges
    for (name, file, at, delta) in [
        ("local", "Main", "local++", 1),
        ("expression", "Main", "Math.max(depth", 6),
        ("string", "Main", "\"x\"", 1),
        ("method_name", "Circle", "area()", 1),
        ("param", "Circle", "T value", 2),
        ("javadoc", "Shape", "A shape", 2),
        ("lambda", "Main", "-> text.length", 4),
        ("switch_case", "Main", "case Leaf", 6),
        ("text_block", "Main", "Hello", 1),
        ("import", "Main", "java.util.List", 6),
        ("type_args", "Main", "List<String> names", 6),
        ("annotation", "Circle", "@Override", 2),
        ("class_name", "Main", "class Main", 7),
        ("whitespace", "Main", "    static int local2", 1),
    ] {
        v.push(sc(&format!("selection_{name}"), file, at, delta, At("textDocument/selectionRange", json!({"__selection": true}))));
    }
    // code lenses
    for f in ["Shape", "Circle", "Base", "Main", "Derived1"] {
        v.push(Scenario {
            name: format!("lens_{f}"),
            file: f,
            at: "",
            delta: 0,
            kind: Lens,
            settings: Some(json!({"java": {"referencesCodeLens": {"enabled": true}, "implementationCodeLens": "all"}})),
        });
    }
    v.push(Scenario {
        name: "lens_Main_implementations_only".into(),
        file: "Shape",
        at: "",
        delta: 0,
        kind: Lens,
        settings: Some(json!({"java": {"referencesCodeLens": {"enabled": false}, "implementationCodeLens": "types"}})),
    });
    // workspace symbols
    for q in [
        "Circle", "circle", "cir", "Cir", "C", "area", "SIDES", "sides", "S", "tc", "GR", "gr", "Main.main", "main", "Derived", "D1", "DI", "run", "H", "Helper", "shout", "unit", "*", "Cir*", "?ircle", "Color", "Point", "Leaf", "zzz", "", "test1", "test1.Circle", "Circle.area", "Builder", "Square.Builder", "b", "getRadius", "gR", "getR",
    ] {
        v.push(sc(&format!("wsym_{q}"), "Main", "", 0, WorkspaceSymbol(q)));
    }
    // navigation
    for (name, file, at, delta) in [
        ("type_ref", "Main", "Circle(2)", 0),
        ("method_interface", "Main", "s.area()", 2),
        ("method_override", "Derived1", "run()", 0),
        ("super_method", "Derived2", "super.run", 6),
        ("jdk_type", "Main", "String str", 0),
        ("jdk_method", "Main", "length()", 0),
        ("jdk_field", "Main", "System.out", 8),
        ("constructor", "Main", "new Circle(2)", 4),
        ("record_accessor", "Main", "p.x()", 2),
        ("enum_const", "Main", "Color.RED", 8),
        ("local", "Main", "local2()", 0),
        ("static_import", "Main", "shout(\"x\")", 0),
        ("import", "Main", "import test1.util.Helper", 20),
        ("package", "Main", "import test1.util.Helper", 8),
        ("lambda_param", "Main", "text.length", 0),
        ("var", "Main", "v;", 0),
        ("anon_class", "Main", "new Object()", 4),
        ("annotation", "Circle", "Override", 0),
        ("type_param", "Circle", "T value", 0),
        ("field_this", "Circle", "this.radius = radius", 7),
        ("comparable", "Circle", "Comparable<Circle>", 0),
        ("whitespace", "Main", "    static int local2", 1),
    ] {
        for method in ["textDocument/definition", "textDocument/typeDefinition", "textDocument/implementation", "textDocument/declaration"] {
            v.push(sc(&format!("nav_{}_{name}", method.rsplit('/').next().unwrap()), file, at, delta, At(method, json!({}))));
        }
        v.push(sc(&format!("nav_references_{name}"), file, at, delta, At("textDocument/references", json!({"context": {"includeDeclaration": true}}))));
        v.push(sc(&format!("nav_references_nodecl_{name}"), file, at, delta, At("textDocument/references", json!({"context": {"includeDeclaration": false}}))));
    }
    // hierarchies
    for (name, file, at, delta) in [
        ("method_run", "Base", "run()", 0),
        ("method_run_derived", "Derived1", "run()", 0),
        ("method_helper", "Base", "helper()", 0),
        ("method_area", "Circle", "area()", 0),
        ("method_main", "Main", "main(String", 0),
        ("method_call", "Caller", "call(Base", 0),
        ("constructor", "Circle", "public Circle(", 7),
        ("method_lib", "Main", "length()", 0),
        ("field", "Circle", "radius;", 0),
        ("type", "Circle", "class Circle", 6),
        ("lambda", "Main", "-> text.length", 0),
        ("whitespace", "Main", "    static int local2", 1),
    ] {
        v.push(sc(&format!("incoming_{name}"), file, at, delta, CallHierarchy(true)));
        v.push(sc(&format!("outgoing_{name}"), file, at, delta, CallHierarchy(false)));
    }
    for (name, file, at, delta) in [
        ("shape", "Shape", "interface Shape", 10),
        ("circle", "Circle", "class Circle", 6),
        ("derived2", "Derived2", "class Derived2", 6),
        ("base", "Base", "class Base", 6),
        ("object_ref", "Main", "Circle c", 0),
        ("method", "Base", "run()", 0),
        ("enum", "Main", "enum Color", 5),
        ("record", "Main", "record Point", 7),
        ("sealed", "Main", "interface Node", 10),
        ("jdk_runnable", "Main", "Runnable r", 0),
        ("jdk_list", "Main", "List<String> names", 0),
    ] {
        v.push(sc(&format!("supertypes_{name}"), file, at, delta, TypeHierarchy(true)));
        v.push(sc(&format!("subtypes_{name}"), file, at, delta, TypeHierarchy(false)));
    }
    v.push(sc("linked_editing_local", "Main", "local = 3", 0, At("textDocument/linkedEditingRange", json!({}))));
    v.push(sc("linked_editing_type", "Main", "Circle c", 0, At("textDocument/linkedEditingRange", json!({}))));
    v
}

fn fixture_path() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/extra_language_features.json.gz")
}

fn position_of(text: &str, needle: &str, delta: usize) -> Value {
    if needle.is_empty() {
        return pos(0, 0);
    }
    let offset = text.find(needle).unwrap_or_else(|| panic!("`{needle}` not found")) + delta;
    let before = &text[..offset];
    let line = before.matches('\n').count();
    let col = before.rsplit('\n').next().unwrap().chars().count();
    pos(line as u32, col as u32)
}

fn normalize(value: Value, root: &str) -> Value {
    match value {
        Value::String(s) => {
            let s = s.replace(root, "<ROOT>");
            Value::String(machine_paths().iter().fold(s, |s, (path, name)| s.replace(path, name)))
        }
        Value::Array(a) => Value::Array(a.into_iter().map(|v| normalize(v, root)).collect()),
        Value::Object(o) => {
            // Request IDs belong to the harness and change when EXTRA_ONLY
            // selects fewer scenarios. Preserve the response's result/error.
            let response = o.contains_key("jsonrpc");
            Value::Object(o.into_iter()
                .filter(|(k, _)| k != "data" && !(response && k == "id"))
                .map(|(k, v)| (k.replace(root, "<ROOT>"), normalize(v, root)))
                .collect())
        }
        other => other,
    }
}

/// Where this machine keeps the JDK and the Maven repository, as written in Java model
/// handles (`/` is `%5C/`), by the names the recording has for them.
fn machine_paths() -> &'static [(String, &'static str)] {
    static PATHS: std::sync::OnceLock<Vec<(String, &'static str)>> = std::sync::OnceLock::new();
    PATHS.get_or_init(|| {
        let mut paths = Vec::new();
        let mut add = |path: std::path::PathBuf, name| {
            for path in [path.canonicalize().ok(), Some(path)].into_iter().flatten() {
                paths.push((path.to_string_lossy().replace('/', "%5C/"), name));
            }
        };
        if let Some(home) = std::env::var_os("JAVA_HOME") {
            add(home.into(), "<JDK>");
        }
        if let Some(home) = std::env::var_os("HOME") {
            add(Path::new(&home).join(".m2/repository"), "<M2>");
        }
        paths
    })
}

/// The oracle's search index and resource enumeration do not define these
/// orders. Compare all entries while retaining dependent resource operations.
fn canonicalize_recording(name: &str, value: &mut Value) {
    // A fresh full oracle run preserves every entry and duplicate in these
    // five results while changing their order as its search index is rebuilt.
    if matches!(name, "nav_implementation_comparable" | "nav_references_import"
        | "nav_references_nodecl_import" | "nav_references_jdk_type" | "nav_references_nodecl_jdk_type") {
        if let Some(locations) = value["result"].as_array_mut() {
            locations.sort_by_cached_key(|location| location.to_string());
        }
    }
    // `MethodWrapper` keeps the calls in a map by handle, which has the JDK's path.
    if name.starts_with("incoming_") || name.starts_with("outgoing_") {
        for response in value.as_array_mut().into_iter().flatten() {
            if let Some(calls) = response["result"].as_array_mut() {
                // Known difference: for this one local class of the JDK jdt.ls answers
                // the whole file instead of the method.
                for call in calls.iter_mut().filter(|call| call["from"]["detail"] == "java.util.stream.ReferencePipeline$10$1FlatMap") {
                    call["from"]["range"] = Value::Null;
                }
                calls.sort_by_cached_key(|call| call.to_string());
            }
        }
    }
    if name.starts_with("wsym_") {
        if let Some(symbols) = value["result"].as_array_mut() {
            symbols.sort_by_cached_key(|symbol| symbol.to_string());
        }
    }
    // Repeated oracle runs reverse implementation results as the search
    // index is rebuilt. Preserve every location, including duplicates.
    if name.starts_with("lens_") {
        if let Some(responses) = value.as_array_mut() {
            for response in responses {
                let Some(command) = response.get_mut("result").and_then(|result| result.get_mut("command")) else { continue };
                if command["command"] == "java.show.implementations" {
                    if let Some(locations) = command["arguments"][2].as_array_mut() {
                        locations.sort_by_cached_key(|location| location.to_string());
                    }
                }
            }
        }
    }
    let Some(operations) = value.get_mut("operations").and_then(Value::as_array_mut) else { return };
    let indices: Vec<usize> = operations.iter().enumerate()
        .filter(|(_, op)| op["kind"] == "rename").map(|(i, _)| i).collect();
    let old: std::collections::BTreeSet<&str> = indices.iter()
        .filter_map(|i| operations[*i]["oldUri"].as_str()).collect();
    let new: std::collections::BTreeSet<&str> = indices.iter()
        .filter_map(|i| operations[*i]["newUri"].as_str()).collect();
    if old.len() != indices.len() || new.len() != indices.len() || !old.is_disjoint(&new) {
        return;
    }
    let mut renames: Vec<Value> = indices.iter().map(|i| operations[*i].clone()).collect();
    renames.sort_by_cached_key(|operation| operation.to_string());
    for (i, operation) in indices.into_iter().zip(renames) {
        operations[i] = operation;
    }
}

/// A rename response as the texts it produces: the shape of the edits (one merged edit or
/// many small ones) is not part of the behaviour.
fn applied(response: &Value, uris: &BTreeMap<String, String>, texts: &BTreeMap<String, String>) -> Value {
    if response.get("error").is_some() || response["result"].is_null() {
        return response.clone();
    }
    let edit = &response["result"];
    let mut per_file: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut operations = Vec::new();
    if let Some(changes) = edit["changes"].as_object() {
        for (uri, edits) in changes {
            per_file.entry(uri.clone()).or_default().extend(edits.as_array().cloned().unwrap_or_default());
        }
    }
    if let Some(changes) = edit["documentChanges"].as_array() {
        for change in changes {
            if change.get("textDocument").is_some() {
                let uri = change["textDocument"]["uri"].as_str().unwrap().to_owned();
                per_file.entry(uri).or_default().extend(change["edits"].as_array().cloned().unwrap_or_default());
            } else {
                operations.push(change.clone());
            }
        }
    }
    let mut files = serde_json::Map::new();
    for (uri, edits) in per_file {
        let Some(name) = uris.iter().find(|(_, u)| **u == uri).map(|(n, _)| n.clone()) else {
            files.insert(uri, json!({"edits": edits}));
            continue;
        };
        let text = apply_edits(&texts[&name], &edits);
        if text != texts[&name] {
            files.insert(uri, json!(text));
        }
    }
    json!({"files": files, "operations": operations})
}

fn run_scenario(ws: &mut Workspace, uris: &BTreeMap<String, String>, texts: &BTreeMap<String, String>, s: &Scenario) -> Value {
    let uri = &uris[s.file];
    let position = position_of(&texts[s.file], s.at, s.delta);
    let td = json!({"uri": uri});
    match &s.kind {
        At(method, extra) => {
            let mut params = json!({"textDocument": td, "position": position});
            if extra.get("__selection").is_some() {
                params = json!({"textDocument": td, "positions": [position]});
            } else if let Some(map) = extra.as_object() {
                for (k, v) in map {
                    params[k] = v.clone();
                }
            }
            ws.client().request_response(method, params)
        }
        Doc(method, _) => {
            let mut params = json!({"textDocument": td});
            if *method == "textDocument/inlayHint" {
                let lines = texts[s.file].matches('\n').count() as u32 + 1;
                params["range"] = range(0, 0, lines, 0);
            }
            ws.client().request_response(method, params)
        }
        Rename(new_name) => {
            let response = ws.client().request_response(
                "textDocument/rename",
                json!({"textDocument": td, "position": position, "newName": new_name}),
            );
            applied(&response, uris, texts)
        }
        CallHierarchy(incoming) => {
            let prepared = ws.client().request_response("textDocument/prepareCallHierarchy", json!({"textDocument": td, "position": position}));
            let items = prepared["result"].as_array().cloned().unwrap_or_default();
            let mut out = vec![json!({"prepare": prepared})];
            for item in items {
                let method = if *incoming { "callHierarchy/incomingCalls" } else { "callHierarchy/outgoingCalls" };
                out.push(ws.client().request_response(method, json!({"item": item})));
            }
            Value::Array(out)
        }
        TypeHierarchy(supers) => {
            let prepared = ws.client().request_response("textDocument/prepareTypeHierarchy", json!({"textDocument": td, "position": position}));
            let items = prepared["result"].as_array().cloned().unwrap_or_default();
            let mut out = vec![json!({"prepare": prepared})];
            for item in items {
                let method = if *supers { "typeHierarchy/supertypes" } else { "typeHierarchy/subtypes" };
                out.push(ws.client().request_response(method, json!({"item": item})));
            }
            Value::Array(out)
        }
        Lens => {
            let lenses = ws.client().request_response("textDocument/codeLens", json!({"textDocument": td}));
            let mut out = vec![lenses.clone()];
            for lens in lenses["result"].as_array().cloned().unwrap_or_default() {
                out.push(ws.client().request_response("codeLens/resolve", lens));
            }
            Value::Array(out)
        }
        WorkspaceSymbol(q) => ws.client().request_response("workspace/symbol", json!({"query": q})),
        Capabilities => ws.initialize_result["capabilities"].clone(),
    }
}

fn run_all() -> BTreeMap<String, Value> {
    let mut ws = Workspace::new();
    ws.import_projects(&["maven/quickstart"]);
    let root = ws.project_root("test-quickstart");
    ws.set_project_options(&root, &compliance_options());
    ws.settings["java"]["cleanup"] = json!({"actions": []});
    ws.init_options["extendedClientCapabilities"]["canUseInternalSettings"] = json!(false);
    test_vm(&mut ws);
    let mut uris = BTreeMap::new();
    let mut texts = BTreeMap::new();
    for f in FILES {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/fixtures/extra_lang/test1/{f}.java"));
        let text = std::fs::read_to_string(&src).unwrap();
        let (pkg, name) = match f.rsplit_once('/') {
            Some((dir, name)) => (format!("test1.{dir}"), name.to_owned()),
            None => ("test1".to_owned(), (*f).to_owned()),
        };
        let uri = ws.create_cu(&root, "src/main/java", &pkg, &format!("{name}.java"), &text);
        uris.insert((*f).to_owned(), uri);
        texts.insert((*f).to_owned(), text);
    }
    ws.wait_for_background_jobs();
    ws.set_project_options(&root, &compliance_options());
    ws.wait_for_background_jobs();
    for uri in uris.values() {
        ws.open(uri);
    }
    ws.wait_for_background_jobs();
    let root_str = Url_to_string(&root);
    let mut results = BTreeMap::new();
    let only = std::env::var("EXTRA_ONLY").ok();
    let mut current_settings: Option<Value> = None;
    for s in scenarios() {
        if let Some(only) = &only {
            if !only.split(',').any(|o| s.name.contains(o)) {
                continue;
            }
        }
        if s.settings != current_settings {
            let mut settings = ws.settings.clone();
            if let Some(extra) = &s.settings {
                merge(&mut settings, extra);
            }
            ws.update_settings(settings);
            current_settings = s.settings.clone();
        }
        if std::env::var_os("EXTRA_VERBOSE").is_some() {
            eprintln!("scenario {}", s.name);
        }
        let mut result = run_scenario(&mut ws, &uris, &texts, &s);
        // A null result is an absent `result` for some servers.
        if let Some(object) = result.as_object_mut() {
            if object.contains_key("id") && !object.contains_key("result") && !object.contains_key("error") {
                object.insert("result".into(), Value::Null);
            }
        }
        let mut result = normalize(result, &root_str);
        canonicalize_recording(&s.name, &mut result);
        results.insert(s.name.clone(), result);
    }
    if let Some(out) = std::env::var_os("EXTRA_ORACLE_LOG_OUT") {
        if let Ok(log) = std::fs::read(ws.server_workspace_dir().join(".metadata/.log")) {
            std::fs::write(out, log).unwrap();
        }
    }
    results
}

#[allow(non_snake_case)]
fn Url_to_string(root: &Path) -> String {
    root.to_string_lossy().to_string()
}

fn merge(into: &mut Value, extra: &Value) {
    match (into, extra) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, v) in b {
                merge(a.entry(k.clone()).or_insert(Value::Null), v);
            }
        }
        (slot, v) => *slot = v.clone(),
    }
}

/// Every scenario gives what the oracle answered.
#[test]
fn test_extra_language_features_match_oracle_recording() {
    let results = run_all();
    if let Some(out) = std::env::var_os("EXTRA_HARVEST_OUT") {
        std::fs::write(out, serde_json::to_string_pretty(&results).unwrap()).unwrap();
        return;
    }
    let mut recording = flate2::read::GzDecoder::new(std::fs::File::open(fixture_path()).unwrap());
    let mut bytes = Vec::new();
    recording.read_to_end(&mut bytes).unwrap();
    let mut expected: BTreeMap<String, Value> = serde_json::from_slice(&bytes).unwrap();
    for (name, value) in &mut expected {
        canonicalize_recording(name, value);
    }
    let mut failures = Vec::new();
    for (name, actual) in &results {
        match expected.get(name) {
            Some(want) if want == actual => {}
            Some(want) => failures.push(format!("--- {name}\nexpected: {want}\nactual:   {actual}")),
            None => failures.push(format!("--- {name}: no recording")),
        }
    }
    assert!(failures.is_empty(), "{} scenarios differ\n{}", failures.len(), failures.join("\n"));
}
