//! Compiler reuse must preserve fresh results after edits and target changes.
mod common;

use common::jdtls::{java_home, Workspace};
use serde_json::{json, Value};
use std::path::Path;

fn workspace(sources: &[(&str, &str)], library: Option<&Path>) -> Workspace {
    let mut ws = Workspace::new();
    let root = ws.dir.join("CacheProject");
    std::fs::create_dir_all(root.join("src/p")).unwrap();
    std::fs::write(root.join(".project"), r#"<projectDescription><name>CacheProject</name>
        <buildSpec><buildCommand><name>org.eclipse.jdt.core.javabuilder</name></buildCommand></buildSpec>
        <natures><nature>org.eclipse.jdt.core.javanature</nature></natures></projectDescription>"#).unwrap();
    let library = library.map(|path| format!(r#"<classpathentry kind="lib" path="{}"/>"#, path.display())).unwrap_or_default();
    std::fs::write(root.join(".classpath"), format!(r#"<classpath><classpathentry kind="src" path="src"/>
        <classpathentry kind="con" path="org.eclipse.jdt.launching.JRE_CONTAINER"/>{library}
        <classpathentry kind="output" path="bin"/></classpath>"#)).unwrap();
    for (name, text) in sources {
        std::fs::write(root.join("src/p").join(name), text).unwrap();
    }
    ws.add_root(root);
    ws
}

fn position(text: &str, marker: &str) -> Value {
    let offset = text.find(marker).unwrap() + 1;
    json!({ "line": text[..offset].bytes().filter(|byte| *byte == b'\n').count(),
            "character": text[..offset].rsplit('\n').next().unwrap().len() })
}

fn navigate(ws: &mut Workspace, uri: &str, text: &str, marker: &str, method: &str, declaration: bool) -> Value {
    ws.request(method, json!({ "textDocument": { "uri": uri }, "position": position(text, marker),
                              "context": { "includeDeclaration": declaration } }))
}

#[test]
fn workspace_symbols_reuse_tracks_unsaved_names_and_ranges() {
    let original = "package p;\npublic class CacheOriginal { public int original() { return 1; } }\n";
    let mut ws = workspace(&[("CacheOriginal.java", original)], None);
    let uri = ws.path_uri("CacheProject/src/p/CacheOriginal.java");
    ws.open(&uri);
    for _ in 0..3 {
        let symbols = ws.request("workspace/symbol", json!({ "query": "CacheOriginal" }));
        assert_eq!(symbols.as_array().unwrap().len(), 1, "{symbols}");
        assert_eq!(symbols[0]["name"], "CacheOriginal");
        assert_eq!(symbols[0]["location"]["uri"], uri);
        assert_eq!(symbols[0]["location"]["range"]["start"]["line"], 1);
    }
    let changed = format!("\n\n{}", original.replace("CacheOriginal", "CacheUpdated"));
    ws.change(&uri, &changed);
    ws.wait_idle();
    let old = ws.request("workspace/symbol", json!({ "query": "CacheOriginal" }));
    assert!(old.as_array().unwrap().is_empty(), "{old}");
    let updated = ws.request("workspace/symbol", json!({ "query": "CacheUpdated" }));
    assert_eq!(updated.as_array().unwrap().len(), 1, "{updated}");
    assert_eq!(updated[0]["location"]["range"]["start"]["line"], 3);
    ws.close(&uri);
    ws.wait_idle();
    let restored = ws.request("workspace/symbol", json!({ "query": "CacheOriginal" }));
    assert_eq!(restored.as_array().unwrap().len(), 1, "{restored}");
    assert_eq!(restored[0]["location"]["range"]["start"]["line"], 1);
}

#[test]
fn navigation_reuse_tracks_edits_targets_and_search_preferences() {
    let a = "package p;\npublic class A {\n    public int one() { return 1; }\n    public int two() { return 2; }\n}\n";
    let b = "package p;\npublic class B {\n    private A a = new A();\n    public int run() { return a.one(); }\n}\n";
    let c = "package p;\npublic class C {\n    public int run(A a) { return a.one(); }\n}\n";
    let mut ws = workspace(&[("A.java", a), ("B.java", b), ("C.java", c)], None);
    let a_uri = ws.path_uri("CacheProject/src/p/A.java");
    let b_uri = ws.path_uri("CacheProject/src/p/B.java");
    let c_uri = ws.path_uri("CacheProject/src/p/C.java");
    ws.open(&a_uri);
    ws.open(&b_uri);
    ws.open(&c_uri);
    for _ in 0..3 {
        let definition = navigate(&mut ws, &b_uri, b, "one()", "textDocument/definition", false);
        assert_eq!(definition[0]["uri"], a_uri);
        assert_eq!(definition[0]["range"]["start"]["line"], 2);
        let references = navigate(&mut ws, &a_uri, a, "one()", "textDocument/references", true);
        assert_eq!(references.as_array().unwrap().len(), 3, "{references}");
        let references = navigate(&mut ws, &a_uri, a, "one()", "textDocument/references", false);
        assert_eq!(references.as_array().unwrap().len(), 2, "{references}");
    }
    // Same workspace and position, different binding in an unsaved buffer.
    let changed_b = b.replace("one()", "two()");
    ws.change(&b_uri, &changed_b);
    ws.wait_idle();
    let definition = navigate(&mut ws, &b_uri, &changed_b, "two()", "textDocument/definition", false);
    assert_eq!(definition[0]["range"]["start"]["line"], 3);
    let one = navigate(&mut ws, &a_uri, a, "one()", "textDocument/references", true);
    assert_eq!(one.as_array().unwrap().len(), 2, "{one}");
    let two = navigate(&mut ws, &a_uri, a, "two()", "textDocument/references", true);
    assert_eq!(two.as_array().unwrap().len(), 2, "{two}");
    // Switching the request target must not retain the previous target unit.
    let definition = navigate(&mut ws, &c_uri, c, "one()", "textDocument/definition", false);
    assert_eq!(definition[0]["range"]["start"]["line"], 2);
    // A dependency edit changes declaration ranges while the caller is intact.
    let shifted_a = format!("\n\n{a}");
    ws.change(&a_uri, &shifted_a);
    ws.wait_idle();
    let definition = navigate(&mut ws, &b_uri, &changed_b, "two()", "textDocument/definition", false);
    assert_eq!(definition[0]["range"]["start"]["line"], 5);
    // Closing restores the saved caller and therefore its original binding.
    ws.close(&b_uri);
    ws.wait_idle();
    ws.open(&b_uri);
    let definition = navigate(&mut ws, &b_uri, b, "one()", "textDocument/definition", false);
    assert_eq!(definition[0]["range"]["start"]["line"], 4);
}

#[test]
fn resolved_units_follow_body_and_declaration_edits_of_other_files() {
    // B and C use A. Their resolved units are kept while A is edited inside
    // method bodies and resolved again when a declaration of A changes.
    let a = "package p;\npublic class A {\n    public int one() { return 1; }\n    public int two() { return 2; }\n}\n";
    let b = "package p;\npublic class B {\n    public Object run(A a) { return a.one(); }\n}\n";
    let c = "package p;\npublic class C {\n    public Object run(A a) { return a.two(); }\n}\n";
    let mut ws = workspace(&[("A.java", a), ("B.java", b), ("C.java", c)], None);
    let a_uri = ws.path_uri("CacheProject/src/p/A.java");
    let b_uri = ws.path_uri("CacheProject/src/p/B.java");
    let c_uri = ws.path_uri("CacheProject/src/p/C.java");
    ws.open(&a_uri);
    ws.open(&b_uri);
    ws.open(&c_uri);
    for _ in 0..2 {
        let hover = navigate(&mut ws, &b_uri, b, "one()", "textDocument/hover", false);
        assert!(hover.to_string().contains("int p.A.one()"), "{hover}");
        let definition = navigate(&mut ws, &c_uri, c, "two()", "textDocument/definition", false);
        assert_eq!(definition[0]["range"]["start"]["line"], 3);
        let references = navigate(&mut ws, &a_uri, a, "one()", "textDocument/references", true);
        assert_eq!(references.as_array().unwrap().len(), 2, "{references}");
    }
    // A body grows: the declarations below it move, nothing else changes.
    let body = a.replace("return 1;", "int x = 1;\n        return x;");
    ws.change(&a_uri, &body);
    ws.wait_idle();
    let definition = navigate(&mut ws, &c_uri, c, "two()", "textDocument/definition", false);
    assert_eq!(definition[0]["range"]["start"]["line"], 4);
    let hover = navigate(&mut ws, &b_uri, b, "one()", "textDocument/hover", false);
    assert!(hover.to_string().contains("int p.A.one()"), "{hover}");
    let references = navigate(&mut ws, &a_uri, &body, "one()", "textDocument/references", true);
    assert_eq!(references.as_array().unwrap().len(), 2, "{references}");
    // A return type changes: the unit of its caller shows the new declaration.
    let declared = body.replace("public int one()", "public long one()");
    ws.change(&a_uri, &declared);
    ws.wait_idle();
    let hover = navigate(&mut ws, &b_uri, b, "one()", "textDocument/hover", false);
    assert!(hover.to_string().contains("long p.A.one()"), "{hover}");
    // A method is renamed: its old name no longer resolves in the caller.
    let renamed = declared.replace("two()", "second()");
    ws.change(&a_uri, &renamed);
    ws.wait_idle();
    let definition = navigate(&mut ws, &c_uri, c, "two()", "textDocument/definition", false);
    assert!(definition.as_array().is_none_or(|locations| locations.is_empty()), "{definition}");
    let references = navigate(&mut ws, &a_uri, &renamed, "second()", "textDocument/references", true);
    assert_eq!(references.as_array().unwrap().len(), 1, "{references}");
    // The caller follows the rename, and another caller adds a call inside a body.
    let followed = c.replace("two()", "second()");
    ws.change(&c_uri, &followed);
    let twice = b.replace("return a.one();", "a.second();\n        return a.one();");
    ws.change(&b_uri, &twice);
    ws.wait_idle();
    let references = navigate(&mut ws, &a_uri, &renamed, "second()", "textDocument/references", true);
    assert_eq!(references.as_array().unwrap().len(), 3, "{references}");
    let definition = navigate(&mut ws, &c_uri, &followed, "second()", "textDocument/definition", false);
    assert_eq!(definition[0]["uri"], a_uri);
    assert_eq!(definition[0]["range"]["start"]["line"], 4);
    let references = navigate(&mut ws, &a_uri, &renamed, "one()", "textDocument/references", false);
    assert_eq!(references.as_array().unwrap().len(), 1, "{references}");
    assert_eq!(references[0]["range"]["start"]["line"], 3);
}

#[test]
fn hover_reuse_tracks_unsaved_documentation_and_selection_changes() {
    let a = "package p;\npublic class A {\n    /** Original method documentation. */\n    public int one() { return 1; }\n    /** Second method documentation. */\n    public int two() { return 2; }\n}\n";
    let b = "package p;\npublic class B {\n    public int run(A a) { return a.one() + a.two(); }\n}\n";
    let mut ws = workspace(&[("A.java", a), ("B.java", b)], None);
    let a_uri = ws.path_uri("CacheProject/src/p/A.java");
    let b_uri = ws.path_uri("CacheProject/src/p/B.java");
    ws.open(&a_uri);
    ws.open(&b_uri);
    for _ in 0..3 {
        let hover = navigate(&mut ws, &b_uri, b, "one()", "textDocument/hover", false);
        assert!(hover.to_string().contains("Original method documentation"), "{hover}");
        let hover = navigate(&mut ws, &b_uri, b, "two()", "textDocument/hover", false);
        assert!(hover.to_string().contains("Second method documentation"), "{hover}");
    }
    let changed_a = a.replace("Original method documentation", "Updated unsaved method documentation");
    ws.change(&a_uri, &changed_a);
    ws.wait_idle();
    let hover = navigate(&mut ws, &b_uri, b, "one()", "textDocument/hover", false);
    assert!(hover.to_string().contains("Updated unsaved method documentation"), "{hover}");
    assert!(!hover.to_string().contains("Original method documentation"), "{hover}");
}

#[test]
fn navigation_reuse_detects_replaced_classes_in_library_directories() {
    let library = tempfile::tempdir().unwrap();
    let source = library.path().join("sources/lib");
    let classes = library.path().join("classes");
    std::fs::create_dir_all(&source).unwrap();
    for name in ["First", "Second"] {
        std::fs::write(source.join(format!("{name}.java")), format!("package lib; public class {name} {{}}\n")).unwrap();
    }
    let compile = |field_type: &str| {
        std::fs::write(source.join("Lib.java"), format!("package lib; public class Lib {{ public {field_type} value; }}\n")).unwrap();
        let output = std::process::Command::new(Path::new(&java_home()).join("bin/javac"))
            .arg("-d").arg(&classes)
            .args([source.join("First.java"), source.join("Second.java"), source.join("Lib.java")])
            .output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    };
    compile("First");
    let user = "package p;\nimport lib.Lib;\npublic class User {\n    public Object run(Lib lib) { return lib.value; }\n}\n";
    let mut ws = workspace(&[("User.java", user)], Some(&classes));
    let uri = ws.path_uri("CacheProject/src/p/User.java");
    ws.open(&uri);
    for _ in 0..3 {
        let result = navigate(&mut ws, &uri, user, "value", "textDocument/typeDefinition", false);
        assert!(result[0]["uri"].as_str().unwrap().contains("First.class"), "{result}");
    }
    compile("Second");
    ws.client().notify("workspace/didChangeWatchedFiles", json!({ "changes": [{
        "uri": url::Url::from_file_path(classes.join("lib/Lib.class")).unwrap(), "type": 2 }] }));
    ws.wait_idle();
    let result = navigate(&mut ws, &uri, user, "value", "textDocument/typeDefinition", false);
    assert!(result[0]["uri"].as_str().unwrap().contains("Second.class"), "{result}");
}
