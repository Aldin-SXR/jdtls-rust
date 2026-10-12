//! Port of `org.eclipse.jdt.ls.core.internal.syntaxserver.SyntaxServerTest`
//! (`org.eclipse.jdt.ls.tests.syntaxserver`).
//!
//! Upstream drives a `SyntaxLanguageServer` in process (system property
//! `syntaxserver=true`, no project import, the workspace folder becomes a
//! workspace-invisible project). Here the server is started over stdio with
//! the same fixture (`tests/fixtures/syntaxserver/projects/maven/salut4`, a
//! verbatim copy of the syntaxserver module's `projects/`). The oracle gets
//! `-Dsyntaxserver=true`; it reports `LightWeightServiceReady` instead of
//! `ServiceReady`, so the server is started by [`start`] rather than
//! `Workspace::client`.
//!
//! The upstream test modifies the open compilation unit's buffer directly
//! (`cu.getBuffer().setContents`); the equivalent over the wire is
//! `textDocument/didChange` with the full text.
//!
//! The upstream `ClientPreferences` is a Mockito mock that answers `false` for
//! everything but the stubbed methods, so the completion tests use the
//! capabilities of `Caps::default()` (no snippets, no label details, plain
//! text documentation).

mod common;
use common::completion::Caps;
use common::jdtls::*;
use serde_json::{json, Value};
use std::time::Duration;
use tower_lsp::lsp_types::Url;

const PROJECT: &str = "maven/salut4";

struct S {
    ws: Workspace,
    /// Every `textDocument/publishDiagnostics` params received so far
    /// (upstream: `clientRequests.get("publishDiagnostics")`).
    diagnostics: Vec<Value>,
}

fn setup() -> S {
    setup_with(default_client_capabilities())
}

fn setup_with(capabilities: Value) -> S {
    // System.setProperty(JDTEnvironmentUtils.SYNTAX_SERVER_ID, "true"): the jdt.ls JVM reads
    // the system property, our server reads the same `-Dsyntaxserver=true` option.
    std::env::set_var("JAVA_TOOL_OPTIONS", "-Dsyntaxserver=true");
    let mut ws = Workspace::new();
    ws.capabilities = capabilities;
    // importProjects("maven/salut4")
    let to = ws.dir.join(PROJECT);
    copy_dir(&fixtures_dir().join("syntaxserver/projects").join(PROJECT), &to);
    ws.add_root(to);
    start(&mut ws);
    S { ws, diagnostics: Vec::new() }
}

/// The syntax server reports `LightWeightServiceReady` (status `Started`)
/// instead of `ServiceReady`, so `Workspace::client()` cannot be used.
fn start(ws: &mut Workspace) {
    let mut c = LspClient::spawn_in(Some(&ws.dir.parent().unwrap().join("oracle-data")));
    let uri = Url::from_file_path(ws.dir.join(PROJECT)).unwrap().to_string();
    let mut init = ws.init_options.clone();
    init["javaHome"] = json!(java_home());
    init["settings"] = ws.settings.clone();
    init["workspaceFolders"] = json!([uri]);
    ws.initialize_result = c.request(
        "initialize",
        json!({
            "processId": null,
            "rootUri": uri,
            "workspaceFolders": [{ "uri": uri, "name": "salut4" }],
            "capabilities": ws.capabilities,
            "initializationOptions": init,
        }),
    );
    c.notify("initialized", json!({}));
    c.recv_until(Duration::from_secs(120), |m| {
        m["method"] == "language/status"
            && (m["params"]["type"] == "ServiceReady" || m["params"]["message"] == "LightWeightServiceReady")
    })
    .expect("server never reported ready");
    ws.client = Some(c);
}

impl S {
    fn file_uri(&self, rel: &str) -> String {
        Url::from_file_path(self.ws.dir.join(PROJECT).join(rel)).unwrap().to_string()
    }

    /// `openFile` + `Job.getJobManager().join(DOCUMENT_LIFE_CYCLE_JOBS)`:
    /// opens the file and waits for the server to go quiet.
    fn open_file(&mut self, rel: &str) -> String {
        let uri = self.file_uri(rel);
        self.ws.open(&uri);
        self.pump();
        uri
    }

    /// Waits for the server to go quiet and collects the published diagnostics.
    fn pump(&mut self) {
        let c = self.ws.client();
        c.settle(Duration::from_secs(3), Duration::from_secs(60));
        self.diagnostics.extend(c.take_notifications("textDocument/publishDiagnostics").into_iter().map(|m| m["params"].clone()));
    }

    /// Waits (the validation job is debounced and the machine may be loaded)
    /// until `min` reports were published for `uri`, then lets the server go
    /// quiet to catch surplus reports.
    fn wait_reports(&mut self, uri: &str, min: usize) {
        let deadline = std::time::Instant::now() + Duration::from_secs(90);
        while self.reports(uri).len() < min && std::time::Instant::now() < deadline {
            self.pump();
        }
        self.pump();
    }

    /// `getClientRequests("publishDiagnostics")` for one document.
    fn reports(&self, uri: &str) -> Vec<&Value> {
        self.diagnostics.iter().filter(|p| p["uri"] == uri).collect()
    }

    /// `cu.getBuffer().setContents(text)`.
    fn set_contents(&mut self, uri: &str, text: &str) {
        self.ws.change(uri, text);
        self.ws.client().settle(Duration::from_secs(1), Duration::from_secs(10));
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.ws.request(method, params)
    }

    fn position_request(&mut self, method: &str, uri: &str, line: u32, character: u32) -> Value {
        self.request(method, json!({ "textDocument": { "uri": uri }, "position": pos(line, character) }))
    }
}

/// `findLocation`: the position after the last occurrence of `target`.
fn find_location(text: &str, target: &str) -> (u32, u32) {
    let offset = text.rfind(target).expect("target not found") + target.len();
    let before = &text[..offset];
    let line = before.matches('\n').count() as u32;
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    (line, before[line_start..].encode_utf16().count() as u32)
}

/// `ProjectUtils.getWorkspaceInvisibleProjectName(rootPath)`.
fn invisible_project_name(root: &std::path::Path) -> String {
    let portable = root.to_string_lossy().into_owned();
    let hash = portable.encode_utf16().fold(0i32, |h, c| h.wrapping_mul(31).wrapping_add(c as i32));
    format!("{}_{:x}", root.file_name().unwrap().to_string_lossy(), hash as u32)
}

fn items(result: &Value) -> Vec<Value> {
    match result {
        Value::Array(a) => a.clone(),
        other => other["items"].as_array().cloned().unwrap_or_default(),
    }
}

fn not_blank(v: &Value) -> bool {
    v.as_str().is_some_and(|s| !s.trim().is_empty())
}

/// Hover `contents` as `List<Either<String, MarkedString>>`.
fn hover_contents(result: &Value) -> Vec<Value> {
    assert!(!result.is_null(), "no hover");
    result["contents"].as_array().cloned().expect("hover contents is not a list of marked strings")
}

#[test]
fn test_did_open() {
    let mut s = setup();
    let uri = s.open_file("src/main/java/java/Foo.java");

    // `JDTUtils.resolveCompilationUnit(fileURI)` is not null.
    let symbols = s.request("textDocument/documentSymbol", json!({ "textDocument": { "uri": uri } }));
    assert!(symbols.as_array().is_some_and(|a| !a.is_empty()), "the opened file is not resolved: {symbols}");

    // The compilation unit belongs to the workspace-invisible project of the root.
    let root = s.ws.dir.join(PROJECT);
    let project_name = invisible_project_name(&root);
    let hover = hover_contents(&s.position_request("textDocument/hover", &uri, 11, 9));
    let source = hover.last().and_then(Value::as_str).unwrap_or_default().to_owned();
    assert!(source.starts_with(&format!("Source: *[{project_name}]")), "project name {project_name}, hover {hover:?}");

    // `ProjectUtils.listSourcePaths`: src/main/java and src/test/java (in that order).
    // Types of both source folders resolve in the project.
    s.set_contents(&uri, "package java;\n\npublic class Foo {\n\ttest.AppTest a;\n\tBar b;\n}\n");
    let hover = hover_contents(&s.position_request("textDocument/hover", &uri, 3, 8));
    let source = hover.last().and_then(Value::as_str).unwrap_or_default().to_owned();
    assert!(source.contains("src/test/java/test/AppTest.java"), "{hover:?}");
    assert!(source.starts_with(&format!("Source: *[{project_name}]")), "{hover:?}");
    let hover = hover_contents(&s.position_request("textDocument/hover", &uri, 4, 2));
    let source = hover.last().and_then(Value::as_str).unwrap_or_default().to_owned();
    assert!(source.contains("src/main/java/java/Bar.java"), "{hover:?}");
}

#[test]
fn test_did_close() {
    let mut s = setup();
    let uri = s.open_file("src/main/java/java/TestSyntaxError.java");

    s.wait_reports(&uri, 1);
    s.ws.close(&uri);
    s.wait_reports(&uri, 2);

    let reports = s.reports(&uri);
    assert_eq!(2, reports.len(), "{reports:#?}");
    let params = reports[1];
    assert_eq!(uri, params["uri"].as_str().unwrap());
    assert!(params["diagnostics"].is_array());
    assert!(params["diagnostics"].as_array().unwrap().is_empty());
}

#[test]
fn test_syntax_diagnostics() {
    let mut s = setup();
    let uri = s.open_file("src/main/java/java/TestSyntaxError.java");
    s.wait_reports(&uri, 1);

    let reports = s.reports(&uri);
    assert_eq!(1, reports.len(), "{reports:#?}");
    let params = reports[0];
    assert_eq!(uri, params["uri"].as_str().unwrap());
    let diagnostics = params["diagnostics"].as_array().expect("diagnostics");
    assert_eq!(1, diagnostics.len(), "{diagnostics:#?}");
    assert_eq!("Syntax error, insert \";\" to complete FieldDeclaration", diagnostics[0]["message"]);
}

#[test]
fn test_document_symbol() {
    // when(clientPreferences.isHierarchicalDocumentSymbolSupported()).thenReturn(TRUE)
    let mut s = setup();
    let uri = s.open_file("src/main/java/java/Foo.java");
    let result = s.request("textDocument/documentSymbol", json!({ "textDocument": { "uri": uri } }));
    let result = result.as_array().expect("symbols");
    assert_eq!(2, result.len());
    let symbol = &result[0];
    // `isRight`: a DocumentSymbol (hierarchical), not a SymbolInformation.
    assert!(symbol.get("location").is_none(), "{symbol}");
    assert_eq!("java", symbol["name"]);
    assert_eq!(4, symbol["kind"]); // SymbolKind.Package
    let symbol = &result[1];
    assert!(symbol.get("location").is_none(), "{symbol}");
    assert_eq!("Foo", symbol["name"]);
    assert_eq!(5, symbol["kind"]); // SymbolKind.Class
    let children = symbol["children"].as_array().expect("children");
    assert_eq!(1, children.len());
    assert_eq!("main(String[])", children[0]["name"]);
    assert_eq!(6, children[0]["kind"]); // SymbolKind.Method
}

// test_definition exercises the in-process production API in src/.

#[test]
fn test_type_definition() {
    let mut s = setup();
    let uri = s.open_file("src/main/java/java/Foo.java");
    let result = s.position_request("textDocument/typeDefinition", &uri, 11, 24);
    let locations = result.as_array().expect("locations");
    assert_eq!(1, locations.len(), "{result}");
    assert!(locations[0].get("targetUri").is_none(), "{result}");
    let target_uri = locations[0]["uri"].as_str().unwrap();
    assert_eq!(s.file_uri("src/main/java/java/Bar.java"), target_uri);
}

#[test]
fn test_hover() {
    let mut s = setup();
    let uri = s.open_file("src/main/java/java/TestJavadoc.java");
    let result = s.position_request("textDocument/hover", &uri, 8, 23);
    let list = hover_contents(&result);
    assert_eq!(3, list.len(), "{result}");
    assert!(list[1].is_string());
    assert_eq!("Test", list[1]);
}

#[test]
fn test_hover_type() {
    let mut s = setup();
    let uri = s.open_file("src/main/java/java/Foo.java");
    let result = s.position_request("textDocument/hover", &uri, 11, 9);
    let list = hover_contents(&result);
    assert_eq!(3, list.len(), "{result}");
    assert!(list[1].is_string());
    assert_eq!("This is Bar.", list[1]);
}

#[test]
fn test_hover_unresolved_type() {
    let mut s = setup();
    let uri = s.open_file("src/main/java/java/Foo.java");
    let result = s.position_request("textDocument/hover", &uri, 7, 30);
    let list = hover_contents(&result);
    assert_eq!(3, list.len(), "{result}");
    assert!(list[1].is_string());
    assert_eq!("This is interface IFoo.", list[1]);
}

// https://github.com/redhat-developer/vscode-java/issues/1931
#[test]
fn test_parameter_mismatch() {
    let mut s = setup();
    let uri = s.open_file("src/main/java/pack/TestSyntax.java");
    s.wait_reports(&uri, 1);
    let reports = s.reports(&uri);
    assert_eq!(1, reports.len(), "{reports:#?}");
    let params = reports[0];
    assert_eq!(0, params["diagnostics"].as_array().expect("diagnostics").len(), "{params:#}");
}

fn completion_setup() -> S {
    setup_with(Caps::default().to_json())
}

#[test]
fn test_completion_on_single_name() {
    let mut s = completion_setup();
    let uri = s.open_file("src/main/java/java/Completion.java");
    let text = "package java;\n\n\
        public class Completion {\n\
        \tvoid foo() {\n\
        \t\tObjec\n\
        \t}\n\
        }\n";
    s.set_contents(&uri, text);

    let (line, character) = find_location(text, "Objec");
    let result = s.position_request("textDocument/completion", &uri, line, character);
    assert!(!result.is_null());
    let items = items(&result);
    assert!(!items.is_empty(), "No proposals were found");

    for item in &items {
        assert!(not_blank(&item["label"]), "{item}");
        assert!(!item["kind"].is_null(), "{item}");
        assert!(not_blank(&item["sortText"]), "{item}");
        // text edits are set during calls to "completion"
        assert!(!item["textEdit"].is_null(), "{item}");
        assert!(not_blank(&item["insertText"]), "{item}");
        assert!(!item["filterText"].is_null(), "{item}");
        let label = item["label"].as_str().unwrap();
        let insert_text = item["insertText"].as_str().unwrap();
        let filter_text = item["filterText"].as_str().unwrap();
        assert!(!filter_text.contains(' '), "{item}");
        assert!(label.starts_with(insert_text), "{item}");
        assert!(filter_text.starts_with("Objec"), "{item}");
        // Check contains data used for completionItem resolution
        let data = item["data"].as_object().unwrap_or_else(|| panic!("no data: {item}"));
        assert!(data.get("pid").is_some_and(not_blank), "{item}"); // DATA_FIELD_PROPOSAL_ID
        assert!(data.get("rid").is_some_and(not_blank), "{item}"); // DATA_FIELD_REQUEST_ID
    }
}

#[test]
fn test_completion_on_qualified_name() {
    let mut s = completion_setup();
    let uri = s.open_file("src/main/java/java/Completion.java");
    let text = "package java;\n\n\
        public class Completion {\n\
        \tvoid foo() {\n\
        \t\tString str = new String(\"hello\");\n\
        \t\tstr.starts\
        \t}\n\
        }\n";
    s.set_contents(&uri, text);

    let (line, character) = find_location(text, "str.starts");
    let result = s.position_request("textDocument/completion", &uri, line, character);
    assert!(!result.is_null());
    let items = items(&result);
    assert!(!items.is_empty(), "No proposals were found");

    for item in &items {
        assert!(not_blank(&item["label"]), "{item}");
        assert!(item["label"].as_str().unwrap().starts_with("starts"), "{item}");
        assert_eq!(2, item["kind"], "{item}"); // CompletionItemKind.Method
        assert!(not_blank(&item["sortText"]), "{item}");
    }
}

#[test]
fn test_document_formatting() {
    let mut s = setup();
    let uri = s.open_file("src/main/java/java/Completion.java");
    let text = "package java;\n\n\n        \t\tpublic class Completion{  String name  ;\n  }";
    s.set_contents(&uri, text);

    // FormattingOptions(4, true): 4 spaces
    let edits = s.request(
        "textDocument/formatting",
        json!({ "textDocument": { "uri": uri }, "options": { "tabSize": 4, "insertSpaces": true } }),
    );
    let edits = edits.as_array().expect("edits");

    let expected_text = "package java;\n\npublic class Completion {\n    String name;\n}";
    let new_text = apply_edits(text, edits);
    assert_eq!(expected_text, new_text);
}

#[test]
fn test_resolve_completion() {
    // isCompletionResolveDocumentSupport() -> true; everything else false.
    let caps = Caps { resolve_documentation: true, ..Default::default() };
    let mut s = setup_with(caps.to_json());
    let uri = s.open_file("src/main/java/java/Completion.java");
    let text = "package java;\n\n\
        public class Completion {\n\
        \tpublic static void main(String[] args) {\n\
        \t\tfo\n\
        \t\tSystem.out.println(\"Hello World!\");\n\
        \t}\n\n\
        \t/**\n\
        \t* This method has Javadoc\n\
        \t*/\n\
        \tpublic static void foo(String bar) {\n\
        \t}\n\
        \t/**\n\
        \t* Another Javadoc\n\
        \t*/\n\
        \tpublic static void foo() {\n\
        \t}\n\
        }\n";
    s.set_contents(&uri, text);

    let (line, character) = find_location(text, "\t\tfo");
    let result = s.position_request("textDocument/completion", &uri, line, character);
    assert!(!result.is_null());
    let items = items(&result);
    let find = |prefix: &str| items.iter().find(|i| i["label"].as_str().is_some_and(|l| l.starts_with(prefix))).cloned();

    let ci = find("foo(String bar) : void").expect("foo(String bar) : void");
    let resolved = s.request("completionItem/resolve", ci);
    assert!(!resolved.is_null());
    let javadoc = resolved["documentation"].as_str().unwrap_or_else(|| panic!("no plain text documentation: {resolved}"));
    assert_eq!(" This method has Javadoc ", javadoc);

    let ci = find("foo() : void").expect("foo() : void");
    let resolved = s.request("completionItem/resolve", ci);
    assert!(!resolved.is_null());
    let javadoc = resolved["documentation"].as_str().unwrap_or_else(|| panic!("no plain text documentation: {resolved}"));
    assert_eq!(" Another Javadoc ", javadoc);
}
