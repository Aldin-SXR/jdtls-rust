//! Port of `org.eclipse.jdt.ls.core.internal.correction.TypeArgumentMismatchCorrectionTest`.
mod common;
use std::collections::BTreeMap;
use std::path::PathBuf;

use common::jdtls::test_default_options;
use common::quickfix::{Expected, QuickFixTest};

/// `setup`: `newEmptyProject()` with `TestOptions.getDefaultOptions()`.
///
/// The upstream test's mocked `PreferenceManager` never pushes the
/// `java.format.insertSpaces` default into the JavaCore options, so units
/// without project formatter options indent with the JavaCore default (tabs).
fn setup() -> (QuickFixTest, PathBuf) {
    let mut t = QuickFixTest::new();
    t.ws.settings["java"]["format"] = serde_json::json!({ "insertSpaces": false });
    let root = t.ws.new_empty_project(&test_default_options());
    (t, root)
}

/// `setup` followed by `fJProject.setOptions(options)` where `options` only
/// holds `JavaModelUtil.setComplianceOptions(options, version)`
/// (`JavaCore.setComplianceOptions`).
fn setup_compliance(version: &str) -> (QuickFixTest, PathBuf) {
    let (mut t, root) = setup();
    let mut options = BTreeMap::new();
    for key in ["compliance", "source", "codegen.targetPlatform"] {
        options.insert(format!("org.eclipse.jdt.core.compiler.{key}"), version.to_owned());
    }
    options.insert("org.eclipse.jdt.core.compiler.problem.assertIdentifier".into(), "error".into());
    options.insert("org.eclipse.jdt.core.compiler.problem.enumIdentifier".into(), "error".into());
    options.insert("org.eclipse.jdt.core.compiler.codegen.inlineJsrBytecode".into(), "enabled".into());
    t.ws.set_project_options(&root, &options);
    (t, root)
}


#[test]
fn test_non_generic_type() {
    let (mut t, root) = setup_compliance("9");
    t.ws.set_project_option(&root, "org.eclipse.jdt.core.compiler.problem.missingOverrideAnnotation", "error");
    t.ws.set_project_option(&root, "org.eclipse.jdt.core.compiler.problem.missingDeprecatedAnnotation", "error");
    let cu = t.ws.create_cu(&root, "src", "test1", "C.java", concat!(
        "package test1;\n",
        "class E {\n",
        "\tint x = 0;\n",
        "}\n",
        "public final class C {\n",
        "    public String foo() {\n",
        "    \tSystem.out.println(new E<String>());\n",
        "    }\n",
        "}\n",
    ));
    let e1 = Expected::new("Remove type arguments", concat!(
        "package test1;\n",
        "class E {\n",
        "\tint x = 0;\n",
        "}\n",
        "public final class C {\n",
        "    public String foo() {\n",
        "    \tSystem.out.println(new E());\n",
        "    }\n",
        "}\n",
    ));
    t.assert_code_action_exists_expected(&cu, &e1);
}
