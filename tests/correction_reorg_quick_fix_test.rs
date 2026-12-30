//! Port of `org.eclipse.jdt.ls.core.internal.correction.ReorgQuickFixTest`.

mod common;

use common::jdtls::test_default_options;
use common::quickfix::{get_range, get_title, Expected, QuickFixTest};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

fn setup() -> (QuickFixTest, PathBuf) {
    let mut t = QuickFixTest::new();
    t.ws.capabilities["workspace"]["workspaceEdit"]["resourceOperations"] = json!(["create", "rename", "delete"]);
    let root = t.ws.new_empty_project(&test_default_options());
    (t, root)
}

fn find_action<'a>(actions: &'a [Value], title: &str) -> Option<&'a Value> {
    actions.iter().find(|a| get_title(a) == title)
}

fn assert_rename_file_operation(action: &Value, new_uri: &str) {
    let changes = action["edit"]["documentChanges"].as_array().expect("documentChanges");
    assert_eq!(1, changes.len());
    assert_eq!("rename", changes[0]["kind"]);
    assert_eq!(new_uri, changes[0]["newUri"]);
}

fn source_uri(root: &Path, relative: &str) -> String {
    url::Url::from_file_path(root.join("src").join(relative)).unwrap().to_string()
}

#[test]
fn test_unused_imports() {
    let (mut t, root) = setup();
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("import java.util.Vector;\n");
    buf.push_str("public class E {\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", &buf);
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("public class E {\n");
    buf.push_str("}\n");
    let e1 = Expected::new("Remove unused import", &buf);
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("\n");
    buf.push_str("public class E {\n");
    buf.push_str("}\n");
    let e2 = Expected::new("Organize imports", &buf);
    t.assert_code_actions(&cu, &[e1, e2]);
}

#[test]
fn test_remove_all_unused_imports() {
    let (mut t, root) = setup();
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("import java.util.List;\n");
    buf.push_str("import java.util.Vector;\n");
    buf.push_str("public class E {\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", &buf);
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("public class E {\n");
    buf.push_str("}\n");
    let e1 = Expected::new("Remove all unused imports", &buf);
    t.assert_code_actions(&cu, &[e1]);
}

#[test]
fn test_unused_imports_in_default_package() {
    let (mut t, root) = setup();
    let mut buf = String::new();
    buf.push_str("import java.util.Vector;\n");
    buf.push_str("public class E {\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "", "E.java", &buf);
    let mut buf = String::new();
    buf.push_str("\n");
    buf.push_str("public class E {\n");
    buf.push_str("}\n");
    let e1 = Expected::new("Remove unused import", &buf);
    let mut buf = String::new();
    buf.push_str("public class E {\n");
    buf.push_str("}\n");
    let e2 = Expected::new("Organize imports", &buf);
    t.assert_code_actions(&cu, &[e1, e2]);
}

#[test]
fn test_unused_import_on_demand() {
    let (mut t, root) = setup();
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("\n");
    buf.push_str("import java.util.Vector;\n");
    buf.push_str("import java.net.*;\n");
    buf.push_str("\n");
    buf.push_str("public class E {\n");
    buf.push_str(" Vector v;\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", &buf);
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("\n");
    buf.push_str("import java.util.Vector;\n");
    buf.push_str("\n");
    buf.push_str("public class E {\n");
    buf.push_str(" Vector v;\n");
    buf.push_str("}\n");
    let e1 = Expected::new("Remove unused import", &buf);
    let e2 = Expected::new("Organize imports", &buf);
    t.assert_code_actions(&cu, &[e1, e2]);
}

#[test]
fn test_colliding_imports() {
    let (mut t, root) = setup();
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("\n");
    buf.push_str("import java.security.Permission;\n");
    buf.push_str("import java.security.acl.Permission;\n");
    buf.push_str("import java.util.Vector;\n");
    buf.push_str("\n");
    buf.push_str("public class E {\n");
    buf.push_str(" Permission p;\n");
    buf.push_str(" Vector v;\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", &buf);
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("\n");
    buf.push_str("import java.security.Permission;\n");
    buf.push_str("import java.util.Vector;\n");
    buf.push_str("\n");
    buf.push_str("public class E {\n");
    buf.push_str(" Permission p;\n");
    buf.push_str(" Vector v;\n");
    buf.push_str("}\n");
    let e1 = Expected::new("Remove unused import", &buf);
    let e2 = Expected::new("Organize imports", &buf);
    t.assert_code_actions(&cu, &[e1, e2]);
}

#[test]
fn test_wrong_package_statement() {
    let (mut t, root) = setup();
    let mut buf = String::new();
    buf.push_str("package test2;\n");
    buf.push_str("\n");
    buf.push_str("public class E {\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", &buf);
    let actions = t.evaluate_code_actions(&cu);
    let action = find_action(&actions, "Correct package declaration").expect("Correct package declaration");
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("\n");
    buf.push_str("public class E {\n");
    buf.push_str("}\n");
    assert_eq!(buf, t.evaluate_code_action_command(action));
    let action = find_action(&actions, "Move 'E.java' to package 'test2'").expect("Move 'E.java' to package 'test2'");
    assert_rename_file_operation(action, &source_uri(&root, "test2/E.java"));
}

#[test]
fn test_wrong_package_statement_in_enum() {
    let (mut t, root) = setup();
    let mut buf = String::new();
    buf.push_str("package test2;\n");
    buf.push_str("\n");
    buf.push_str("public enum E {\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", &buf);
    let actions = t.evaluate_code_actions(&cu);
    let action = find_action(&actions, "Correct package declaration").expect("Correct package declaration");
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("\n");
    buf.push_str("public enum E {\n");
    buf.push_str("}\n");
    assert_eq!(buf, t.evaluate_code_action_command(action));
    let action = find_action(&actions, "Move 'E.java' to package 'test2'").expect("Move 'E.java' to package 'test2'");
    assert_rename_file_operation(action, &source_uri(&root, "test2/E.java"));
}

#[test]
fn test_wrong_package_statement_from_default() {
    let (mut t, root) = setup();
    let mut buf = String::new();
    buf.push_str("package test2;\n");
    buf.push_str("\n");
    buf.push_str("public class E {\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "", "E.java", &buf);
    let actions = t.evaluate_code_actions(&cu);
    let action = find_action(&actions, "Correct package declaration").expect("Correct package declaration");
    let mut buf = String::new();
    buf.push_str("\n");
    buf.push_str("\n");
    buf.push_str("public class E {\n");
    buf.push_str("}\n");
    assert_eq!(buf, t.evaluate_code_action_command(action));
    let action = find_action(&actions, "Move 'E.java' to package 'test2'").expect("Move 'E.java' to package 'test2'");
    assert_rename_file_operation(action, &source_uri(&root, "test2/E.java"));
}

#[test]
fn test_wrong_default_package_statement() {
    let (mut t, root) = setup();
    let mut buf = String::new();
    buf.push_str("public class E {\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "test2", "E.java", &buf);
    let actions = t.evaluate_code_actions(&cu);
    let action = find_action(&actions, "Correct package declaration").expect("Correct package declaration");
    let mut buf = String::new();
    buf.push_str("package test2;\n");
    buf.push_str("\n");
    buf.push_str("public class E {\n");
    buf.push_str("}\n");
    assert_eq!(buf, t.evaluate_code_action_command(action));
    let action = find_action(&actions, "Move 'E.java' to the default package").expect("Move 'E.java' to the default package");
    assert_rename_file_operation(action, &source_uri(&root, "E.java"));
}

#[test]
fn test_wrong_type_name() {
    let (mut t, root) = setup();
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("\n");
    buf.push_str("public class E {\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "test1", "X.java", &buf);
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("\n");
    buf.push_str("public class X {\n");
    buf.push_str("}\n");
    let e1 = Expected::new("Rename type to 'X'", &buf);
    t.assert_code_actions(&cu, &[e1]);
}

#[test]
fn test_wrong_type_name_bug180330() {
    let (mut t, root) = setup();
    let mut buf = String::new();
    buf.push_str("package p;\n");
    buf.push_str("public class \\u0042 {\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "p", "C.java", &buf);
    let mut buf = String::new();
    buf.push_str("package p;\n");
    buf.push_str("public class C {\n");
    buf.push_str("}\n");
    let e1 = Expected::new("Rename type to 'C'", &buf);
    t.assert_code_actions(&cu, &[e1]);
}

#[test]
fn test_wrong_type_name_but_colliding() {
    let (mut t, root) = setup();
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("\n");
    buf.push_str("public class X {\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", &buf);
    buf.push_str("package test1;\n");
    buf.push_str("\n");
    buf.push_str("public class X {\n");
    buf.push_str("}\n");
    t.ws.create_cu(&root, "src", "test1", "X.java", &buf);
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("\n");
    buf.push_str("public class E {\n");
    buf.push_str("}\n");
    let e1 = Expected::new("Rename type to 'E'", &buf);
    t.assert_code_actions(&cu, &[e1]);
}

#[test]
fn test_wrong_type_name_with_constructor() {
    let (mut t, root) = setup();
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("\n");
    buf.push_str("public class X {\n");
    buf.push_str(" public X() {\n");
    buf.push_str(" X other;\n");
    buf.push_str(" }\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", &buf);
    buf.push_str("package test1;\n");
    buf.push_str("\n");
    buf.push_str("public class X {\n");
    buf.push_str("}\n");
    t.ws.create_cu(&root, "src", "test1", "X.java", &buf);
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("\n");
    buf.push_str("public class E {\n");
    buf.push_str(" public E() {\n");
    buf.push_str(" E other;\n");
    buf.push_str(" }\n");
    buf.push_str("}\n");
    let e1 = Expected::new("Rename type to 'E'", &buf);
    t.assert_code_actions(&cu, &[e1]);
}

#[test]
fn test_wrong_type_name_in_enum() {
    let (mut t, root) = setup();
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("\n");
    buf.push_str("public enum X {\n");
    buf.push_str(" A;\n");
    buf.push_str(" X() {\n");
    buf.push_str(" }\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", &buf);
    buf.push_str("package test1;\n");
    buf.push_str("\n");
    buf.push_str("public class X {\n");
    buf.push_str("}\n");
    t.ws.create_cu(&root, "src", "test1", "X.java", &buf);
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("\n");
    buf.push_str("public enum E {\n");
    buf.push_str(" A;\n");
    buf.push_str(" E() {\n");
    buf.push_str(" }\n");
    buf.push_str("}\n");
    let e1 = Expected::new("Rename type to 'E'", &buf);
    t.assert_code_actions(&cu, &[e1]);
}

#[test]
fn test_wrong_type_name_in_annot() {
    let (mut t, root) = setup();
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("\n");
    buf.push_str("public @interface X {\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", &buf);
    buf.push_str("package test1;\n");
    buf.push_str("\n");
    buf.push_str("public @interface X {\n");
    buf.push_str("}\n");
    t.ws.create_cu(&root, "src", "test1", "X.java", &buf);
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("\n");
    buf.push_str("public @interface E {\n");
    buf.push_str("}\n");
    let e1 = Expected::new("Rename type to 'E'", &buf);
    t.assert_code_actions(&cu, &[e1]);
}

#[test]
fn test_no_java_apply_workspace_edit_command() {
    let (mut t, root) = setup();
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("import java.util.Vector;\n");
    buf.push_str("public class E {\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", &buf);
    let actions = t.evaluate_code_actions(&cu);
    assert!(
        !actions.iter().any(|a| a["command"] == "java.apply.workspaceEdit"),
        "Should not return legacy java.apply.workspaceEdit Command"
    );
    assert!(
        !actions.iter().any(|a| a["command"]["command"] == "java.apply.workspaceEdit"),
        "Should not embed legacy java.apply.workspaceEdit as CodeAction.command"
    );
    let organize = actions.iter().find(|a| a["title"] == "Organize imports").expect("Expected 'Organize imports' code action");
    assert!(!organize["edit"].is_null(), "'Organize imports' should carry WorkspaceEdit");
}

#[test]
fn test_bump_required_compliance14() {
    let (mut t, root) = setup();
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("\n");
    buf.push_str("public class E");
    buf.push_str("\tpublic void foo(int a) {\n");
    buf.push_str("\t\tswitch (a) {\n");
    buf.push_str("\t\t\tcase 1,2 -> System.out.println(\"abc\");\n");
    buf.push_str("\t\t\tdefault -> System.out.println(\"def\");\n");
    buf.push_str("\t\t}\n");
    buf.push_str("\t}\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", &buf);
    t.assert_code_action_exists(&cu, "Change project compiler compliance to 14");
}

#[test]
fn test_bump_required_compliance15() {
    let (mut t, root) = setup();
    let mut buf = String::new();
    buf.push_str("package test1;\n");
    buf.push_str("\n");
    buf.push_str("public class E");
    buf.push_str("\tpublic void foo(int a) {\n");
    buf.push_str("\t\tString s = \"\"\"\n");
    buf.push_str("\t\t\tabcdefg\n");
    buf.push_str("\t\t\t\"\"\";\n");
    buf.push_str("\t\t}\n");
    buf.push_str("\t}\n");
    buf.push_str("}\n");
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", &buf);
    t.assert_code_action_exists(&cu, "Change project compiler compliance to 15");
}


/// `getQuickFixes(cu, selection)`: the quick fixes for the problems at the selection.
fn quick_fixes(t: &mut QuickFixTest, cu: &str, selection: &str) -> Vec<Value> {
    let source = t.ws.read(cu);
    t.set_only(&["quickfix"]);
    t.evaluate_code_actions_range(cu, get_range(&source, selection))
}

#[test]
fn test_import_not_found_proposals() {
    let (mut t, root) = setup();
    std::fs::create_dir_all(root.join("src/test2")).unwrap();
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", "package test1;\nimport test2.Missing;\npublic class E {\n}\n");
    let actions = quick_fixes(&mut t, &cu, "test2.Missing");
    let class = Expected::new("Create class 'Missing' in package 'test2'", "package test2;\n\n/**\n * Missing\n */\npublic class Missing {\n\n}\n");
    let removal = Expected::new("Remove unused import", "package test1;\npublic class E {\n}\n");
    t.assert_code_actions_list(&actions, &[class, removal]);
    for kind in ["interface", "enum", "annotation"] {
        let label = format!("Create {kind} 'Missing' in package 'test2'");
        assert!(find_action(&actions, &label).is_some(), "Should prompt code action: {label}");
    }
    assert!(!actions.iter().any(|a| get_title(a).starts_with("Add 'requires ")));
}

const REQUIRES: &str = "Add 'requires dependency' to module-info.java";

/// `createModuleProject()` with the given `module-info.java` of the project.
fn module_project(module_info: Option<&str>) -> (QuickFixTest, PathBuf) {
    let mut t = QuickFixTest::new();
    let mut options = test_default_options();
    for key in ["compliance", "source", "codegen.targetPlatform"] {
        options.insert(format!("org.eclipse.jdt.core.compiler.{key}"), "9".into());
    }
    let dependency = t.ws.new_project("dependency", &options);
    let root = t.ws.new_empty_project(&options);
    t.ws.add_project_dependency(&root, "dependency", true);
    t.ws.create_cu(&dependency, "src", "", "module-info.java", "module dependency {\n    exports dep;\n}\n");
    t.ws.create_cu(&dependency, "src", "dep", "One.java", "package dep;\npublic class One {\n    public static final int VALUE = 1;\n}\n");
    if let Some(module_info) = module_info {
        t.ws.create_cu(&root, "src", "", "module-info.java", module_info);
    }
    (t, root)
}

fn assert_requires_module_proposal(body: &str, selection: &str) {
    let (mut t, root) = module_project(Some("module test {\n}\n"));
    let cu = t.ws.create_cu(&root, "src", "test", "Test.java", &format!("package test;\n{body}"));
    let actions = quick_fixes(&mut t, &cu, selection);
    t.assert_code_actions_list(&actions, &[Expected::new(REQUIRES, "module test {\n    requires dependency;\n}\n")]);
    let changes = find_action(&actions, REQUIRES).unwrap()["edit"]["changes"].as_object().unwrap();
    assert_eq!(1, changes.len());
    assert!(changes.contains_key(&source_uri(&root, "module-info.java")));
}

#[test]
fn test_add_requires_for_import() {
    assert_requires_module_proposal("import dep.One;\npublic class Test {\n    One one;\n}\n", "dep.One");
}

#[test]
fn test_add_requires_for_static_import() {
    assert_requires_module_proposal("import static dep.One.VALUE;\npublic class Test {\n    int value = VALUE;\n}\n", "dep.One");
}

#[test]
fn test_add_requires_for_static_on_demand_import() {
    assert_requires_module_proposal("import static dep.One.*;\npublic class Test {\n    int value = VALUE;\n}\n", "dep.One");
}

#[test]
fn test_add_requires_for_fully_qualified_type() {
    assert_requires_module_proposal("public class Test {\n    dep.One one;\n}\n", "dep.One");
}

fn assert_no_requires(module_info: Option<&str>) {
    let (mut t, root) = module_project(module_info);
    let source = "package test;\nimport dep.One;\npublic class Test {\n    One one;\n}\n";
    let cu = t.ws.create_cu(&root, "src", "test", "Test.java", source);
    t.assert_code_action_not_exists_range(&cu, get_range(source, "dep.One"), REQUIRES);
}

#[test]
fn test_no_duplicate_requires() {
    assert_no_requires(Some("module test {\n    requires dependency;\n}\n"));
}

#[test]
fn test_no_requires_for_non_modular_project() {
    assert_no_requires(None);
}
