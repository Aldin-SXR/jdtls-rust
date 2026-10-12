//! Port of `org.eclipse.jdt.ls.core.internal.correction.AddMissingMethodDeclarationQuickFixTest`.

mod common;

use common::quickfix::{get_range, Expected, QuickFixTest};

const QUICK_ASSIST: &str = "quickassist";

fn setup() -> (QuickFixTest, std::path::PathBuf) {
    let mut t = QuickFixTest::new();
    let root = t.ws.new_empty_project(&common::jdtls::test_default_options());
    t.set_only(&[QUICK_ASSIST, "quickfix"]);
    (t, root)
}

#[test]
fn test_add_missing_method_decl_method_reference_in_static_context() {
    let (mut t, root) = setup();
    let contents = concat!(
        "package test1;\n",
        "public class App {\n",
        "\tpublic static void filter(Func<String> predication) {}\n",
        "\n",
        "\tpublic static void foo() {\n",
        "\t\tApp.filter(App::notEmpty);\n",
        "\t}\n",
        "\n",
        "\tinterface Func<T> {\n",
        "\t\tboolean test(T value);\n",
        "\t}\n",
        "}\n",
    );
    let cu = t.ws.create_cu(&root, "src", "test1", "App.java", contents);
    let expected = concat!(
        "package test1;\n",
        "public class App {\n",
        "\tpublic static void filter(Func<String> predication) {}\n",
        "\n",
        "\tpublic static void foo() {\n",
        "\t\tApp.filter(App::notEmpty);\n",
        "\t}\n",
        "\n",
        "\tinterface Func<T> {\n",
        "\t\tboolean test(T value);\n",
        "\t}\n",
        "\n",
        "    private static boolean notEmpty(String string1) {\n",
        "        return false;\n",
        "    }\n",
        "}\n",
    );
    let actions = t.evaluate_code_actions_range(&cu, get_range(contents, "notEmpty"));
    let e1 = Expected::with_kind("Add missing method 'notEmpty' to class 'App'", expected, QUICK_ASSIST);
    t.assert_code_actions_list(&actions, &[e1]);
}

#[test]
fn test_add_missing_method_decl_method_reference_in_object_instance_context() {
    let (mut t, root) = setup();
    let contents = concat!(
        "package test1;\n",
        "public class App {\n",
        "\tpublic void filter(Func<String> predication) {}\n",
        "\n",
        "\tpublic void foo() {\n",
        "\t\tthis.filter(this::notEmpty);\n",
        "\t}\n",
        "\n",
        "\tinterface Func<T> {\n",
        "\t\tboolean test(T value);\n",
        "\t}\n",
        "}\n",
    );
    let cu = t.ws.create_cu(&root, "src", "test1", "App.java", contents);
    let expected = concat!(
        "package test1;\n",
        "public class App {\n",
        "\tpublic void filter(Func<String> predication) {}\n",
        "\n",
        "\tpublic void foo() {\n",
        "\t\tthis.filter(this::notEmpty);\n",
        "\t}\n",
        "\n",
        "\tinterface Func<T> {\n",
        "\t\tboolean test(T value);\n",
        "\t}\n",
        "\n",
        "    private boolean notEmpty(String string1) {\n",
        "        return false;\n",
        "    }\n",
        "}\n",
    );
    let actions = t.evaluate_code_actions_range(&cu, get_range(contents, "notEmpty"));
    let e1 = Expected::with_kind("Add missing method 'notEmpty' to class 'App'", expected, QUICK_ASSIST);
    t.assert_code_actions_list(&actions, &[e1]);
}
