//! Port of `org.eclipse.jdt.ls.core.internal.correction.MarkdownJavadocQuickFixTest`.

mod common;

use common::jdtls::test_default_options;
use common::quickfix::{Expected, QuickFixTest};
use serde_json::json;
use std::path::PathBuf;

fn setup() -> (QuickFixTest, PathBuf) {
    let mut t = QuickFixTest::new();
    t.ws.settings["java"]["codeGeneration"]["generateCommentsInMarkdown"] = json!(true);
    let mut options = test_default_options();
    options.insert("org.eclipse.jdt.core.compiler.problem.invalidJavadoc".into(), "error".into());
    options.insert("org.eclipse.jdt.core.compiler.problem.invalidJavadocTags".into(), "enabled".into());
    options.insert("org.eclipse.jdt.core.compiler.problem.missingJavadocTagsMethodTypeParameters".into(), "enabled".into());
    options.insert("org.eclipse.jdt.core.compiler.problem.missingJavadocTags".into(), "error".into());
    options.insert("org.eclipse.jdt.core.compiler.problem.missingJavadocComments".into(), "error".into());
    options.insert("org.eclipse.jdt.core.compiler.problem.missingJavadocCommentsOverriding".into(), "enabled".into());
    for key in ["compliance", "source", "codegen.targetPlatform"] {
        options.insert(format!("org.eclipse.jdt.core.compiler.{key}"), "23".into());
    }
    let root = t.ws.new_empty_project(&options);
    (t, root)
}


#[test]
fn test_add_markdown_javadoc_for_overridden_method_in_record() {
    let (mut t, root) = setup();
    let cu = t.ws.create_cu(&root, "src", "test1", "Person5.java", concat!(
        "package test1;\n",
        "\n",
        "/**\n",
        " */\n",
        "public class Person5 {\n",
        "    @Override\n",
        "    public String toString() {\n",
        "        return name + \" (\" + age + \")\";\n",
        "    }\n",
        "}\n",
    ));
    let e1 = Expected::new("Add Javadoc comment", concat!(
        "package test1;\n",
        "\n",
        "/**\n",
        " */\n",
        "public class Person5 {\n",
        "    /// (non-Javadoc)\n",
        "    /// @see java.lang.Object#toString()\n",
        "    @Override\n",
        "    public String toString() {\n",
        "        return name + \" (\" + age + \")\";\n",
        "    }\n",
        "}\n",
    ));
    t.assert_code_actions(&cu, &[e1]);
}

#[test]
fn test_markdown_missing_method_comment() {
    let (mut t, root) = setup();
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", concat!(
        "package test1;\n",
        "import java.io.IOException;\n",
        "/**\n",
        " */\n",
        "public class E {\n",
        "    public <A> void foo(int a) throws IOException {\n",
        "    }\n",
        "}\n",
    ));
    let e1 = Expected::new("Add Javadoc comment", concat!(
        "package test1;\n",
        "import java.io.IOException;\n",
        "/**\n",
        " */\n",
        "public class E {\n",
        "    /// @param <A>\n",
        "    /// @param a\n",
        "    /// @throws IOException\n",
        "    public <A> void foo(int a) throws IOException {\n",
        "    }\n",
        "}\n",
    ));
    t.assert_code_actions(&cu, &[e1]);
}

#[test]
fn test_markdown_missing_method_comment_no_params() {
    let (mut t, root) = setup();
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", concat!(
        "package test1;\n",
        "/**\n",
        " * Some comment\n",
        " */\n",
        "public class E {\n",
        "    public void empty() {\n",
        "    }\n",
        "}\n",
    ));
    let e1 = Expected::new("Add Javadoc comment", concat!(
        "package test1;\n",
        "/**\n",
        " * Some comment\n",
        " */\n",
        "public class E {\n",
        "    /// \n",
        "    public void empty() {\n",
        "    }\n",
        "}\n",
    ));
    t.assert_code_actions(&cu, &[e1]);
}

#[test]
fn test_markdown_missing_constructor_comment() {
    let (mut t, root) = setup();
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", concat!(
        "package test1;\n",
        "import java.io.IOException;\n",
        "/**\n",
        " */\n",
        "public class E {\n",
        "    public E(int a) throws IOException {\n",
        "    }\n",
        "}\n",
    ));
    let e1 = Expected::new("Add Javadoc comment", concat!(
        "package test1;\n",
        "import java.io.IOException;\n",
        "/**\n",
        " */\n",
        "public class E {\n",
        "    /// @param a\n",
        "    /// @throws IOException\n",
        "    public E(int a) throws IOException {\n",
        "    }\n",
        "}\n",
    ));
    t.assert_code_actions(&cu, &[e1]);
}

#[test]
fn test_markdown_add_simple_type_comment() {
    let (mut t, root) = setup();
    let cu = t.ws.create_cu(&root, "src", "test1", "MyClass.java", concat!(
        "package test1;\n",
        "public class MyClass {\n",
        "}\n",
    ));
    let e1 = Expected::new("Add Javadoc comment", concat!(
        "package test1;\n",
        "/// MyClass\n",
        "public class MyClass {\n",
        "}\n",
    ));
    t.assert_code_actions(&cu, &[e1]);
}

#[test]
fn test_markdown_missing_type_comment() {
    let (mut t, root) = setup();
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", concat!(
        "package test1;\n",
        "public class E<A, B> {\n",
        "}\n",
    ));
    let e1 = Expected::new("Add Javadoc comment", concat!(
        "package test1;\n",
        "/// E\n",
        "/// @param <A>\n",
        "/// @param <B>\n",
        "public class E<A, B> {\n",
        "}\n",
    ));
    t.assert_code_actions(&cu, &[e1]);
}

#[test]
fn test_markdown_missing_type_comment_without_params() {
    let (mut t, root) = setup();
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", concat!(
        "package test1;\n",
        "public class E {\n",
        "}\n",
    ));
    let e1 = Expected::new("Add Javadoc comment", concat!(
        "package test1;\n",
        "/// E\n",
        "public class E {\n",
        "}\n",
    ));
    t.assert_code_actions(&cu, &[e1]);
}

#[test]
fn test_markdown_missing_field_comment() {
    let (mut t, root) = setup();
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", concat!(
        "package test1;\n",
        "/**\n",
        " */\n",
        "public class E {\n",
        "    public static final int COLOR= 1;\n",
        "}\n",
    ));
    let e1 = Expected::new("Add Javadoc comment", concat!(
        "package test1;\n",
        "/**\n",
        " */\n",
        "public class E {\n",
        "    /// \n",
        "    public static final int COLOR= 1;\n",
        "}\n",
    ));
    t.assert_code_actions(&cu, &[e1]);
}

#[test]
fn test_markdown_add_record_comment_with_generics() {
    let (mut t, root) = setup();
    let cu = t.ws.create_cu(&root, "src", "test1", "Container.java", concat!(
        "package test1;\n",
        "public record Container<T>(T value, String label) {\n",
        "}\n",
    ));
    let e1 = Expected::new("Add Javadoc comment", concat!(
        "package test1;\n",
        "/// Container\n",
        "/// @param <T>\n",
        "/// @param value\n",
        "/// @param label\n",
        "public record Container<T>(T value, String label) {\n",
        "}\n",
    ));
    t.assert_code_actions(&cu, &[e1]);
}

#[test]
fn test_markdown_add_javadoc_for_overridden_method() {
    let (mut t, root) = setup();
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", concat!(
        "package test1;\n",
        "/**\n",
        " */\n",
        "public class E {\n",
        "    @Override\n",
        "    public String toString() {\n",
        "        return \"E []\";\n",
        "    }\n",
        "}\n",
    ));
    let e1 = Expected::new("Add Javadoc comment", concat!(
        "package test1;\n",
        "/**\n",
        " */\n",
        "public class E {\n",
        "    /// (non-Javadoc)\n",
        "    /// @see java.lang.Object#toString()\n",
        "    @Override\n",
        "    public String toString() {\n",
        "        return \"E []\";\n",
        "    }\n",
        "}\n",
    ));
    t.assert_code_actions(&cu, &[e1]);
}

#[test]
fn test_markdown_add_javadoc_for_overridden_method_in_record() {
    let (mut t, root) = setup();
    let cu = t.ws.create_cu(&root, "src", "test1", "Person.java", concat!(
        "package test1;\n",
        "\n",
        "/**\n",
        " */\n",
        "public record Person(String name, int age) {\n",
        "    @Override\n",
        "    public String toString() {\n",
        "        return name + \" (\" + age + \")\";\n",
        "    }\n",
        "}\n",
    ));
    let e1 = Expected::new("Add Javadoc comment", concat!(
        "package test1;\n",
        "\n",
        "/**\n",
        " */\n",
        "public record Person(String name, int age) {\n",
        "    /// (non-Javadoc)\n",
        "    /// @see java.lang.Record#toString()\n",
        "    @Override\n",
        "    public String toString() {\n",
        "        return name + \" (\" + age + \")\";\n",
        "    }\n",
        "}\n",
    ));
    t.assert_code_actions(&cu, &[e1]);
}

#[test]
fn test_markdown_no_javadoc_action_when_parent_doc_exists() {
    let (mut t, root) = setup();
    let cu = t.ws.create_cu(&root, "src", "pack", "B.java", concat!(
        "package pack;\n",
        "\n",
        "/**\n",
        " */\n",
        "public class B extends A<Integer> {\n",
        "    public void foo(Integer x) {\n",
        "    }\n",
        "}\n",
        "class A<T extends Number> {\n",
        "    /// @param x\n",
        "    public void foo(T x) {\n",
        "    }\n",
        "}\n",
    ));
    t.assert_code_action_not_exists(&cu, "Add Javadoc for 'foo'");
}

#[test]
fn test_missing_param1() {
    let (mut t, root) = setup();
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", concat!(
        "package test1;\n",
        "/**\n",
        " */\n",
        "public class E {\n",
        "    /// @param b\n",
        "    ///     comment on second line.\n",
        "    /// @param c\n",
        "    public void foo(int a, int b, int c) {\n",
        "    }\n",
        "}\n",
    ));
    let e1 = Expected::new("Add all missing tags", concat!(
        "package test1;\n",
        "/**\n",
        " */\n",
        "public class E {\n",
        "    /// @param a \n",
        "    /// @param b\n",
        "    ///     comment on second line.\n",
        "    /// @param c\n",
        "    public void foo(int a, int b, int c) {\n",
        "    }\n",
        "}\n",
    ));
    let e2 = Expected::new("Add '@param' tag", concat!(
        "package test1;\n",
        "/**\n",
        " */\n",
        "public class E {\n",
        "    /// @param a \n",
        "    /// @param b\n",
        "    ///     comment on second line.\n",
        "    /// @param c\n",
        "    public void foo(int a, int b, int c) {\n",
        "    }\n",
        "}\n",
    ));
    t.assert_code_actions(&cu, &[e1, e2]);
}

#[test]
fn test_missing_param5() {
    let (mut t, root) = setup();
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", concat!(
        "package test1;\n",
        "/// @param <B> Hello\n",
        "public class E<A, B> {\n",
        "}\n",
    ));
    let e1 = Expected::new("Add all missing tags", concat!(
        "package test1;\n",
        "/// @param <A> \n",
        "/// @param <B> Hello\n",
        "public class E<A, B> {\n",
        "}\n",
    ));
    let e2 = Expected::new("Add '@param' tag", concat!(
        "package test1;\n",
        "/// @param <A> \n",
        "/// @param <B> Hello\n",
        "public class E<A, B> {\n",
        "}\n",
    ));
    t.assert_code_actions(&cu, &[e1, e2]);
}

#[test]
fn test_missing_return() {
    let (mut t, root) = setup();
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", concat!(
        "package test1;\n",
        "/**\n",
        " */\n",
        "public class E {\n",
        "    ///\n",
        "    public int foo() {\n",
        "        return 1;\n",
        "    }\n",
        "}\n",
    ));
    let e1 = Expected::new("Add all missing tags", concat!(
        "package test1;\n",
        "/**\n",
        " */\n",
        "public class E {\n",
        "    ///\n",
        "    /// @return \n",
        "    public int foo() {\n",
        "        return 1;\n",
        "    }\n",
        "}\n",
    ));
    let e2 = Expected::new("Add '@return' tag", concat!(
        "package test1;\n",
        "/**\n",
        " */\n",
        "public class E {\n",
        "    ///\n",
        "    /// @return \n",
        "    public int foo() {\n",
        "        return 1;\n",
        "    }\n",
        "}\n",
    ));
    t.assert_code_actions(&cu, &[e1, e2]);
}

#[test]
fn test_missing_return2() {
    let (mut t, root) = setup();
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", concat!(
        "package test1;\n",
        "/**\n",
        " */\n",
        "public class E {\n",
        "    /// @throws Exception\n",
        "    public int foo() throws Exception {\n",
        "        return 1;\n",
        "    }\n",
        "}\n",
    ));
    let e1 = Expected::new("Add all missing tags", concat!(
        "package test1;\n",
        "/**\n",
        " */\n",
        "public class E {\n",
        "    /// @return \n",
        "    /// @throws Exception\n",
        "    public int foo() throws Exception {\n",
        "        return 1;\n",
        "    }\n",
        "}\n",
    ));
    let e2 = Expected::new("Add '@return' tag", concat!(
        "package test1;\n",
        "/**\n",
        " */\n",
        "public class E {\n",
        "    /// @return \n",
        "    /// @throws Exception\n",
        "    public int foo() throws Exception {\n",
        "        return 1;\n",
        "    }\n",
        "}\n",
    ));
    t.assert_code_actions(&cu, &[e1, e2]);
}

#[test]
fn test_insert_all_missing() {
    let (mut t, root) = setup();
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", concat!(
        "package test1;\n",
        "/**\n",
        " */\n",
        "public class E {\n",
        "    /// @throws Exception\n",
        "    public int foo(int a, int b) throws NullPointerException, Exception {\n",
        "        return 1;\n",
        "    }\n",
        "}\n",
    ));
    let e1 = Expected::new("Add all missing tags", concat!(
        "package test1;\n",
        "/**\n",
        " */\n",
        "public class E {\n",
        "    /// @param a \n",
        "    /// @param b \n",
        "    /// @return \n",
        "    /// @throws NullPointerException \n",
        "    /// @throws Exception\n",
        "    public int foo(int a, int b) throws NullPointerException, Exception {\n",
        "        return 1;\n",
        "    }\n",
        "}\n",
    ));
    t.assert_code_action_exists_expected(&cu, &e1);
}

#[test]
fn test_remove_param_tag() {
    let (mut t, root) = setup();
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", concat!(
        "package test1;\n",
        "/**\n",
        " */\n",
        "public class E {\n",
        "    /// @param a\n",
        "    ///      comment on second line.\n",
        "    /// @param c\n",
        "    public void foo(int c) {\n",
        "    }\n",
        "}\n",
    ));
    let e1 = Expected::new("Remove tag", concat!(
        "package test1;\n",
        "/**\n",
        " */\n",
        "public class E {\n",
        "    /// @param c\n",
        "    public void foo(int c) {\n",
        "    }\n",
        "}\n",
    ));
    t.assert_code_actions(&cu, &[e1]);
}

#[test]
fn test_remove_throws_tag() {
    let (mut t, root) = setup();
    let cu = t.ws.create_cu(&root, "src", "test1", "E.java", concat!(
        "package test1;\n",
        "/**\n",
        " */\n",
        "public class E {\n",
        "    /// @param a\n",
        "    ///      comment on second line.\n",
        "    /// @param c\n",
        "    /// @throws Exception Thrown by surprise.\n",
        "    public void foo(int a, int c) {\n",
        "    }\n",
        "}\n",
    ));
    let e1 = Expected::new("Remove tag", concat!(
        "package test1;\n",
        "/**\n",
        " */\n",
        "public class E {\n",
        "    /// @param a\n",
        "    ///      comment on second line.\n",
        "    /// @param c\n",
        "    public void foo(int a, int c) {\n",
        "    }\n",
        "}\n",
    ));
    t.assert_code_actions(&cu, &[e1]);
}

#[test]
fn test_invalid_qualification() {
    let (mut t, root) = setup();
    let _ = t.ws.create_cu(&root, "src", "pack", "A.java", concat!(
        "package pack;\n",
        "\n",
        "public class A {\n",
        "    public static class B {\n",
        "    }\n",
        "}\n",
    ));
    let cu = t.ws.create_cu(&root, "src", "pack2", "E.java", concat!(
        "package pack2;\n",
        "\n",
        "import pack.A;\n",
        "\n",
        "/// {@link A.B} \n",
        "public class E {\n",
        "}\n",
    ));
    let e1 = Expected::new("Qualify inner type name", concat!(
        "package pack2;\n",
        "\n",
        "import pack.A;\n",
        "\n",
        "/// {@link pack.A.B} \n",
        "public class E {\n",
        "}\n",
    ));
    t.assert_code_actions(&cu, &[e1]);
}
