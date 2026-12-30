//! "Extract interface" and `java/extendedDocumentSymbol`, which jdt.ls 1.58.0
//! has no tests for; the expected results were compared with it.
mod common;
use common::jdtls::*;
use serde_json::{json, Value};

const SHAPE: &str = "package a;\n\nimport java.util.List;\n\npublic class Shape<T extends Number> {\n\tpublic static final int MAX = 1, MIN = 0;\n\tprivate int hidden;\n\n\t/** Doc. */\n\tpublic final List<T> parts(final List<? extends T> from, String... names) {\n\t\treturn null;\n\t}\n\n\tpublic static void helper() {\n\t}\n}\n";

fn workspace(settings: Value, files: &[(&str, &str)]) -> (Workspace, Vec<String>) {
    let mut ws = Workspace::new();
    ws.init_options["extendedClientCapabilities"]["advancedExtractRefactoringSupport"] = json!(true);
    ws.init_options["extendedClientCapabilities"]["extractInterfaceSupport"] = json!(true);
    ws.settings = json!({"java": settings});
    let mut options = test_default_options();
    options.insert("org.eclipse.jdt.core.formatter.tabulation.char".into(), "tab".into());
    let root = ws.new_empty_project(&options);
    for (path, text) in files {
        let path = root.join("src").join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    std::fs::create_dir_all(root.join("src/other")).unwrap();
    let uris: Vec<String> = files.iter().map(|(path, _)| url(&root.join("src").join(path))).collect();
    for uri in &uris {
        ws.open(uri);
    }
    ws.wait_projects_built();
    (ws, uris)
}

fn url(path: &std::path::Path) -> String {
    format!("file://{}", path.display())
}

fn context(uri: &str) -> Value {
    json!({"textDocument": {"uri": uri}, "range": range(0, 0, 0, 0), "context": {"diagnostics": []}})
}

fn status(ws: &mut Workspace, uri: &str) -> Value {
    ws.request("java/checkExtractInterfaceStatus", context(uri))
}

/// The files after extracting the members with these `names` to `package`.
fn extract(ws: &mut Workspace, uri: &str, names: &[&str], interface: &str, package: &str) -> Option<Vec<(String, String)>> {
    let status = status(ws, uri);
    let members: Vec<&Value> = status["members"].as_array().unwrap().iter().filter(|m| names.contains(&m["name"].as_str().unwrap())).map(|m| &m["handleIdentifier"]).collect();
    let destination = status["destinationResponse"]["destinations"].as_array().unwrap().iter().find(|d| d["displayName"] == package).unwrap();
    let result = ws.request("java/getRefactorEdit", json!({"command": "extractInterface", "commandArguments": [members, interface, destination], "context": context(uri)}));
    let changes = result["edit"]["documentChanges"].as_array()?;
    let mut out = Vec::new();
    for change in changes.iter().filter(|c| c["edits"].is_array()) {
        let uri = change["textDocument"]["uri"].as_str().unwrap();
        let old = url::Url::parse(uri).unwrap().to_file_path().ok().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        out.push((uri.rsplit('/').next().unwrap().to_owned(), apply_edits(&old, change["edits"].as_array().unwrap())));
    }
    assert!(changes.iter().any(|c| c["kind"] == "create" && c["uri"].as_str().unwrap().ends_with(&format!("{interface}.java"))));
    Some(out)
}

#[test]
fn status_lists_the_members_an_interface_can_have() {
    let (mut ws, uris) = workspace(json!({}), &[("a/Shape.java", SHAPE)]);
    let status = status(&mut ws, &uris[0]);
    assert_eq!("Shape", status["subTypeName"]);
    let members: Vec<Value> = status["members"].as_array().unwrap().iter().map(|m| json!([m["name"], m["typeName"], m["parameters"]])).collect();
    assert_eq!(vec![json!(["MAX", "int", null]), json!(["MIN", "int", null]), json!(["parts", "List<T>", ["List<? extends T>", "String[]"]])], members);
    let actions = ws.request("textDocument/codeAction", context(&uris[0]));
    let action = actions.as_array().unwrap().iter().find(|a| a["title"] == "Extract interface...").unwrap();
    assert_eq!("refactor.extract.interface", action["kind"]);
    assert_eq!("extractInterface", action["command"]["arguments"][0]);
}

#[test]
fn members_move_to_a_new_interface() {
    let (mut ws, uris) = workspace(json!({}), &[("a/Shape.java", SHAPE)]);
    let files = extract(&mut ws, &uris[0], &["MAX", "parts"], "IShape", "a").unwrap();
    let shape = SHAPE.replace("Number> {", "Number> implements IShape<T> {").replace("MAX = 1, ", "").replace("\tpublic final List", "\t@Override\n\tpublic final List");
    assert_eq!(("Shape.java".to_owned(), shape), files[0]);
    assert_eq!(("IShape.java".to_owned(), "package a;\n\nimport java.util.List;\n\npublic interface IShape<T extends Number> {\n\n\tint MAX = 1;\n\n\t/** Doc. */\n\tList<T> parts(List<? extends T> from, String... names);\n\n}".to_owned()), files[1]);
}

#[test]
fn an_existing_type_is_reported() {
    let (mut ws, uris) = workspace(json!({}), &[("a/Shape.java", SHAPE), ("a/Taken.java", "package a;\nclass Taken {}\n")]);
    assert!(extract(&mut ws, &uris[0], &["parts"], "Taken", "a").is_none());
    // The message may follow the response.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut messages = Vec::new();
    while std::time::Instant::now() < deadline && !messages.iter().any(|m: &Value| m["params"]["message"] == "A type named 'Taken' already exists in package 'a'") {
        ws.request("textDocument/documentSymbol", json!({"textDocument": {"uri": uris[0]}}));
        messages.extend(ws.client().take_notifications("window/showMessage"));
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(messages.iter().any(|m| m["params"]["message"] == "A type named 'Taken' already exists in package 'a'"), "{messages:?}");
}

const NODE: &str = "package a;\n\npublic class Node {\n\tpublic Node next(Node other) {\n\t\treturn other;\n\t}\n\n\tpublic void own() {\n\t}\n}\n";
const USE: &str = "package b;\n\nimport a.Node;\n\nclass Use {\n\tNode field;\n\n\tNode any(Node n) {\n\t\tfield = n;\n\t\treturn n.next(n);\n\t}\n\n\tvoid exact(Node n) {\n\t\tn.own();\n\t}\n}\n";

#[test]
fn uses_are_replaced_only_on_request() {
    let (mut ws, uris) = workspace(json!({}), &[("a/Node.java", NODE), ("b/Use.java", USE)]);
    let names: Vec<String> = extract(&mut ws, &uris[0], &["next"], "INode", "a").unwrap().into_iter().map(|f| f.0).collect();
    assert_eq!(vec!["Node.java", "INode.java"], names);
}

#[test]
fn uses_that_need_only_the_interface_are_replaced() {
    let (mut ws, uris) = workspace(json!({"refactoring": {"extract": {"interface": {"replace": true}}}}), &[("a/Node.java", NODE), ("b/Use.java", USE)]);
    let files = extract(&mut ws, &uris[0], &["next"], "INode", "a").unwrap();
    let text = |name: &str| files.iter().find(|f| f.0 == name).unwrap().1.clone();
    assert_eq!("package a;\n\npublic interface INode {\n\n\tINode next(INode other);\n\n}", text("INode.java"));
    assert_eq!(NODE.replace("class Node {", "class Node implements INode {").replace("public Node next(Node", "@Override\n\tpublic INode next(INode"), text("Node.java"));
    let expected = USE.replace("import a.Node;", "import a.INode;\nimport a.Node;").replace("\tNode field", "\tINode field").replace("\tNode any(Node n)", "\tINode any(INode n)");
    assert_eq!(expected, text("Use.java"));
}

#[test]
fn extended_symbols_include_inherited_members() {
    let base = "package a;\nclass Base {\n\tint shared;\n\tvoid run() {}\n}\n";
    let sub = "package a;\nclass Sub extends Base implements Runnable {\n\tint first, second;\n\tpublic void run() {}\n}\n";
    let (mut ws, uris) = workspace(json!({}), &[("a/Base.java", base), ("a/Sub.java", sub)]);
    let symbols = ws.request("java/extendedDocumentSymbol", json!({"textDocument": {"uri": uris[1]}}));
    let children: Vec<Value> = symbols[1]["children"].as_array().unwrap().iter()
        .map(|c| {
            // Whether the JDK has sources decides where in it a member is.
            let project_file = c["uri"].as_str().unwrap().starts_with("file:");
            let file = c["uri"].as_str().unwrap().rsplit('/').next().filter(|_| project_file);
            json!([c["name"], c["detail"], file, c["range"]["start"]["line"].as_u64().filter(|_| project_file)])
        }).collect();
    assert_eq!(vec![
        json!(["first", " - a.Sub", "Sub.java", 2]),
        json!(["second", " - a.Sub", "Sub.java", 2]),
        json!(["run()", " - a.Sub", "Sub.java", 3]),
        json!(["run()", " - java.lang.Runnable", null, null]),
        json!(["shared", " - a.Base", "Base.java", 2]),
        json!(["run()", " - a.Base", "Base.java", 3]),
    ], children);
    // Variables declared together share the range of the declaration.
    assert_eq!(symbols[1]["children"][0]["range"], symbols[1]["children"][1]["range"]);
}
