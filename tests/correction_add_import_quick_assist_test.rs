//! Port of `org.eclipse.jdt.ls.core.internal.correction.AddImportQuickAssistTest`.

mod common;

use common::jdtls::test_default_options;
use common::quickfix::{get_range, Expected, QuickFixTest};
use std::path::PathBuf;

fn setup() -> (QuickFixTest, PathBuf) {
    let mut t = QuickFixTest::new();
    let root = t.ws.new_empty_project(&test_default_options());
    (t, root)
}

#[test]
fn test_add_import_for_qualified_type() {
    let (mut t, root) = setup();
    let _ = t.ws.create_cu(&root, "src", "com.example", "Todo.java", concat!(
        "package com.example;\n",
        "public class Todo {\n",
        "}\n",
    ));
    let cu = t.ws.create_cu(&root, "src", "test", "Example.java", concat!(
        "package test;\n",
        "public class Example {\n",
        "    void test() {\n",
        "        com.example.Todo todo = new Todo();\n",
        "    }\n",
        "}\n",
    ));
    let e1 = Expected::with_kind("Add import", concat!(
        "package test;\n",
        "\n",
        "import com.example.Todo;\n",
        "\n",
        "public class Example {\n",
        "    void test() {\n",
        "        Todo todo = new Todo();\n",
        "    }\n",
        "}\n",
    ), "refactor");
    let range = get_range(&t.ws.read(&cu), "com.example.Todo");
    t.assert_code_actions_range(&cu, range, &[e1]);
}

#[test]
fn test_add_import_for_parameterized_qualified_type() {
    let (mut t, root) = setup();
    let cu = t.ws.create_cu(&root, "src", "test", "Example.java", concat!(
        "package test;\n",
        "public class Example {\n",
        "    java.util.Map<String, Integer> values;\n",
        "}\n",
    ));
    let e1 = Expected::with_kind("Add import", concat!(
        "package test;\n",
        "\n",
        "import java.util.Map;\n",
        "\n",
        "public class Example {\n",
        "    Map<String, Integer> values;\n",
        "}\n",
    ), "refactor");
    let range = get_range(&t.ws.read(&cu), "java.util.Map");
    t.assert_code_actions_range(&cu, range, &[e1]);
}
