//! Behaviour real multi-project workspaces rely on. Regressions, not upstream
//! ports; expected results were compared with jdt.ls 1.58.0.
mod common;
use common::jdtls::*;
use serde_json::{json, Value};

const LOMBOK: &str = "1.18.32";

fn pom(artifact: &str, body: &str) -> String {
    format!("<project><modelVersion>4.0.0</modelVersion><groupId>t</groupId><artifactId>{artifact}</artifactId><version>1</version>\
        <properties><maven.compiler.release>17</maven.compiler.release></properties>{body}</project>")
}

fn write(ws: &Workspace, path: &str, text: &str) {
    let path = ws.dir.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// The position of the `nth` occurrence of `text`.
fn at(source: &str, text: &str, nth: usize) -> Value {
    let offset = source.match_indices(text).nth(nth).unwrap().0;
    let line = source[..offset].matches('\n').count();
    json!({"line": line, "character": offset - source[..offset].rfind('\n').map_or(0, |i| i + 1)})
}

/// `File.java:line` (1-based) of each location, sorted.
fn lines(result: &Value) -> Vec<String> {
    let mut out: Vec<String> = result.as_array().unwrap().iter().map(|l| format!("{}:{}",
        l["uri"].as_str().unwrap().rsplit('/').next().unwrap(), l["range"]["start"]["line"].as_u64().unwrap() + 1)).collect();
    out.sort();
    out
}

const BASE: &str = "package core;\npublic class Base {\n    public static final String KEY = \"k\";\n    public int field;\n    public void hook() {}\n}\n";
const APP: &str = "package app;\nimport core.Base;\npublic class App extends Base {\n    @Override public void hook() {\n        field = KEY.length();\n    }\n}\n";

fn modules() -> (Workspace, String) {
    let mut ws = Workspace::new();
    write(&ws, "pom.xml", &pom("parent", "<packaging>pom</packaging><modules><module>core</module><module>app</module></modules>"));
    write(&ws, "core/pom.xml", &pom("core", ""));
    write(&ws, "app/pom.xml", &pom("app", "<dependencies><dependency><groupId>t</groupId><artifactId>core</artifactId><version>1</version></dependency></dependencies>"));
    write(&ws, "core/src/main/java/core/Base.java", BASE);
    write(&ws, "app/src/main/java/app/App.java", APP);
    ws.add_root(ws.dir.clone());
    let uri = ws.path_uri("core/src/main/java/core/Base.java");
    ws.open(&uri);
    ws.wait_projects_built();
    (ws, uri)
}

#[test]
fn searches_from_a_module_reach_the_modules_that_use_it() {
    let (mut ws, uri) = modules();
    let mut find = |method: &str, name: &str| lines(&ws.request(&format!("textDocument/{method}"), json!({
        "textDocument": {"uri": uri}, "position": at(BASE, name, 0), "context": {"includeDeclaration": false}})));
    assert_eq!(vec!["App.java:2", "App.java:3"], find("references", "Base"));
    assert_eq!(vec!["App.java:5"], find("references", "KEY"));
    assert_eq!(vec!["App.java:5"], find("references", "field"));
    assert_eq!(vec!["App.java:3"], find("implementation", "Base"));
    assert_eq!(vec!["App.java:4"], find("implementation", "hook"));
}

#[test]
fn tests_see_the_secondary_types_of_the_main_sources() {
    let mut ws = Workspace::new();
    write(&ws, "pom.xml", &pom("app", ""));
    write(&ws, "src/main/java/a/Main.java", "package a;\npublic class Main {\n}\n\nrecord Request(String name) {\n}\n");
    write(&ws, "src/test/java/a/MainTest.java", "package a;\nclass MainTest {\n    Request request = new Request(\"n\");\n    Missing missing;\n}\n");
    ws.add_root(ws.dir.clone());
    let uri = ws.path_uri("src/test/java/a/MainTest.java");
    ws.open(&uri);
    ws.wait_projects_built();
    let messages: Vec<Value> = ws.diagnostics(&uri).iter().map(|d| d["message"].clone()).collect();
    assert_eq!(vec![json!("Missing cannot be resolved to a type")], messages);
}

#[test]
fn processors_of_the_annotation_processor_path_generate_sources() {
    let mut ws = Workspace::new();
    let value = |artifact: &str| format!("<groupId>org.immutables</groupId><artifactId>{artifact}</artifactId><version>2.10.1</version>");
    write(&ws, "pom.xml", &pom("app", &format!("<dependencies><dependency>{}</dependency></dependencies><build><plugins><plugin>\
        <artifactId>maven-compiler-plugin</artifactId><version>3.13.0</version><configuration><annotationProcessorPaths><path>{}</path>\
        </annotationProcessorPaths></configuration></plugin></plugins></build>", value("value-annotations"), value("value"))));
    write(&ws, "src/main/java/a/Item.java", "package a;\n@org.immutables.value.Value.Immutable\npublic interface Item {\n    String name();\n    static Item of(String n) {\n        return ImmutableItem.builder().name(n).build();\n    }\n}\n");
    ws.add_root(ws.dir.clone());
    let uri = ws.path_uri("src/main/java/a/Item.java");
    ws.open(&uri);
    ws.wait_projects_built();
    assert!(ws.dir.join("target/generated-sources/annotations/a/ImmutableItem.java").is_file());
    assert_eq!(Vec::<Value>::new(), ws.diagnostics(&uri));
}

#[test]
fn bundles_of_the_initialization_options_are_loaded() {
    let mut ws = Workspace::new();
    ws.init_options["bundles"] = json!([fixtures_dir().join("testresources/jdt.ls.extension-0.0.1.jar")]);
    let result = ws.request("workspace/executeCommand", json!({"command": "jdt.ls.extension.command1", "arguments": []}));
    assert_eq!(json!("commandId:jdt.ls.extension.command1"), result);
}

const BEAN: &str = "package a;\nimport lombok.*;\n@Getter @Setter\npublic class Bean {\n    private String title;\n    static String use(Bean b) {\n        b.setTitle(\"q\");\n        return b.getTitle();\n    }\n}\n";

fn bean(settings: Value) -> (Workspace, String) {
    let mut ws = Workspace::new();
    if is_oracle() {
        let home = std::env::var("HOME").unwrap();
        ws.oracle_java_options.push(format!("-javaagent:{home}/.m2/repository/org/projectlombok/lombok/{LOMBOK}/lombok-{LOMBOK}.jar"));
    }
    ws.settings = settings;
    write(&ws, "pom.xml", &pom("bean", &format!("<dependencies><dependency><groupId>org.projectlombok</groupId><artifactId>lombok</artifactId><version>{LOMBOK}</version><scope>provided</scope></dependency></dependencies>")));
    write(&ws, "src/main/java/a/Bean.java", BEAN);
    ws.add_root(ws.dir.clone());
    let uri = ws.path_uri("src/main/java/a/Bean.java");
    ws.open(&uri);
    ws.wait_projects_built();
    (ws, uri)
}

#[test]
fn a_project_with_lombok_needs_no_client_configuration() {
    let (mut ws, uri) = bean(json!({}));
    assert_eq!(Vec::<Value>::new(), ws.diagnostics(&uri));
    let mut request = |method: &str, name: &str, nth: usize, more: Value| {
        let mut params = json!({"textDocument": {"uri": uri}, "position": at(BEAN, name, nth)});
        params.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        ws.client().request_response(&format!("textDocument/{method}"), params)
    };
    // An accessor leads to its field, whose references include the accessors'.
    assert_eq!(vec!["Bean.java:5"], lines(&request("definition", "getTitle", 0, json!({}))["result"]));
    assert_eq!(vec!["Bean.java:7", "Bean.java:8"], lines(&request("references", "title;", 0, json!({"context": {"includeDeclaration": false}}))["result"]));
    // A generated method has no name to rename.
    assert!(request("prepareRename", "getTitle", 0, json!({}))["error"].is_object());
    // Lombok already provides the accessors.
    let range = json!({"start": at(BEAN, "title;", 0), "end": at(BEAN, "title;", 0)});
    let actions = request("codeAction", "title;", 0, json!({"range": range, "context": {"diagnostics": []}}));
    let titles: Vec<&str> = actions["result"].as_array().unwrap().iter().filter_map(|a| a["title"].as_str()).collect();
    assert!(!titles.is_empty() && !titles.iter().any(|t| t.contains("Getter") || t.contains("Setter")), "{titles:?}");
    let edits = request("formatting", "package", 0, json!({"options": {"tabSize": 4, "insertSpaces": false}}));
    assert!(!edits["result"].as_array().unwrap().is_empty(), "{edits}");
    // Tokens of generated nodes would be out of order.
    let tokens = request("semanticTokens/full", "package", 0, json!({}));
    let data: Vec<u64> = tokens["result"]["data"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    assert!(!data.is_empty() && data.chunks(5).all(|t| t[0] < 100 && t[1] < 1000), "{data:?}");
}

#[test]
fn renaming_a_field_renames_the_uses_of_its_generated_accessors() {
    let (mut ws, uri) = bean(json!({}));
    let edit = ws.request("textDocument/rename", json!({"textDocument": {"uri": uri}, "position": at(BEAN, "title;", 0), "newName": "name"}));
    let mut edits: Vec<&Value> = edit["documentChanges"][0]["edits"].as_array().into_iter().chain(edit["changes"][&uri].as_array()).flatten().collect();
    edits.sort_by_key(|e| std::cmp::Reverse((e["range"]["start"]["line"].as_u64(), e["range"]["start"]["character"].as_u64())));
    let offset = |p: &Value| BEAN.split_inclusive('\n').take(p["line"].as_u64().unwrap() as usize).map(str::len).sum::<usize>() + p["character"].as_u64().unwrap() as usize;
    let mut text = BEAN.to_owned();
    for e in edits {
        text.replace_range(offset(&e["range"]["start"])..offset(&e["range"]["end"]), e["newText"].as_str().unwrap());
    }
    assert_eq!(BEAN.replace("title;", "name;").replace("setTitle", "setName").replace("getTitle", "getName"), text);
}

#[test]
fn the_client_can_turn_lombok_support_off() {
    if is_oracle() {
        return; // A setting of the VS Code extension, not of jdt.ls.
    }
    let (mut ws, uri) = bean(json!({"java": {"jdt": {"ls": {"lombokSupport": {"enabled": false}}}}}));
    assert!(ws.diagnostics(&uri).iter().any(|d| d["message"] == "The method getTitle() is undefined for the type Bean"));
}

#[test]
fn a_final_field_gets_no_setter() {
    if is_oracle() {
        return; // jdt.ls fails here: "Overlapping text edits".
    }
    let (mut ws, _) = bean(json!({}));
    let source = "package a;\n@lombok.Value\npublic class Fixed {\n    String name;\n    @lombok.experimental.NonFinal int count;\n}\n";
    write(&ws, "src/main/java/a/Fixed.java", source);
    let uri = ws.path_uri("src/main/java/a/Fixed.java");
    ws.notify_file_changed(&ws.dir.join("src/main/java/a/Fixed.java"), 1);
    ws.open(&uri);
    ws.wait_projects_built();
    let mut titles = |field: &str| -> Vec<String> {
        let position = at(source, field, 0);
        let actions = ws.request("textDocument/codeAction", json!({"textDocument": {"uri": uri}, "range": {"start": position, "end": position}, "context": {"diagnostics": []}}));
        actions.as_array().unwrap().iter().filter_map(|a| a["title"].as_str()).map(str::to_owned).collect()
    };
    let name = titles("name;");
    assert!(!name.is_empty() && !name.iter().any(|t| t.contains("Setter for 'name'")), "{name:?}");
    let count = titles("count;");
    assert!(count.iter().any(|t| t.contains("Setter")), "{count:?}");
}

/// A proxy that asks for a password and serves one repository, which asks for another.
fn repository_proxy(jar: Vec<u8>, proxy: &'static str, server: &'static str) -> (u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let served = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = served.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (jar, log) = (jar.clone(), log.clone());
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream);
                let mut head: Vec<String> = Vec::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                    head.push(line.trim().to_owned());
                }
                let header = |name: &str| head.iter().filter_map(|l| l.split_once(": ")).find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.to_owned());
                let path = head.first().and_then(|l| l.strip_prefix("GET http://repository.invalid/m2/")).and_then(|l| l.split(' ').next()).map(str::to_owned);
                let (status, body): (&str, Vec<u8>) = if header("Proxy-Authorization").as_deref() != Some(proxy) {
                    ("407 Proxy Authentication Required", Vec::new())
                } else if path.is_some() && header("Authorization").as_deref() != Some(server) {
                    ("401 Unauthorized", Vec::new())
                } else {
                    match path.as_deref() {
                        Some("t/lib/1/lib-1.pom") => ("200 OK", b"<project><modelVersion>4.0.0</modelVersion><groupId>t</groupId><artifactId>lib</artifactId><version>1</version></project>".to_vec()),
                        Some("t/lib/1/lib-1.jar") => ("200 OK", jar),
                        _ => ("404 Not Found", Vec::new()),
                    }
                };
                if let (true, Some(path)) = (status == "200 OK", path) {
                    log.lock().unwrap().push(path);
                }
                let mut stream = reader.into_inner();
                let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(&body);
            });
        }
    });
    (port, served)
}

#[test]
fn encrypted_passwords_open_a_proxy_and_a_repository() {
    if is_oracle() {
        return; // The proxy does not reach the plugins m2e needs.
    }
    // Both encrypted by Maven 3.9.16.
    const MASTER: &str = "{pfaRRt2BRJMH774ODGH6TQXsX8zaCeR3vJUz9n2O11s=}";
    const PASSWORD: &str = "{jW6BEqJTnuwHyK4KDPHbOL5hIXRgMJv4jjOIon1CUZM=}";
    let jar = std::fs::read(fixtures_dir().join("testresources/dependency_0.0.2.201911081538.jar")).unwrap();
    let (port, served) = repository_proxy(jar, "Basic Z2F0ZTpww6RzcyB3QHJkOjE=", "Basic cmVhZGVyOnDDpHNzIHdAcmQ6MQ==");
    let mut ws = Workspace::new();
    let home = ws.dir.parent().unwrap().join("home");
    std::fs::create_dir_all(home.join(".m2")).unwrap();
    std::fs::write(home.join(".m2/settings-security.xml"), format!("<settingsSecurity><master>{MASTER}</master></settingsSecurity>")).unwrap();
    std::fs::write(home.join(".m2/settings.xml"), format!("<settings><proxies><proxy><id>p</id><active>true</active><protocol>http</protocol><host>127.0.0.1</host><port>{port}</port>\
        <username>gate</username><password>{PASSWORD}</password></proxy></proxies>\
        <servers><server><id>private</id><username>reader</username><password>{PASSWORD}</password></server></servers></settings>")).unwrap();
    ws.server_env.push(("HOME".into(), home.display().to_string()));
    write(&ws, "pom.xml", &pom("app", "<repositories><repository><id>private</id><url>http://repository.invalid/m2</url></repository></repositories>\
        <dependencies><dependency><groupId>t</groupId><artifactId>lib</artifactId><version>1</version></dependency></dependencies>"));
    write(&ws, "src/main/java/a/Main.java", "package a;\nclass Main {\n    dependency.libs.Lib lib;\n    Missing missing;\n}\n");
    ws.add_root(ws.dir.clone());
    let uri = ws.path_uri("src/main/java/a/Main.java");
    ws.open(&uri);
    ws.wait_projects_built();
    let messages: Vec<Value> = ws.diagnostics(&uri).iter().map(|d| d["message"].clone()).collect();
    assert_eq!(vec![json!("Missing cannot be resolved to a type")], messages, "served: {:?}", served.lock().unwrap());
    assert!(served.lock().unwrap().contains(&"t/lib/1/lib-1.jar".to_owned()));
}
