//! Ported methods of CleanUpsTest. Registry calls are exercised through the
//! public java/cleanup request with the same cleanup IDs and source assertions.
mod common;
use common::jdtls::*;
use serde_json::{json, Value};

// Match the TestVMType classpath used by the upstream manager fixture, rather
// than mixing the stub API with the running VM's internal compiler types.
fn test_vm(ws: &mut Workspace) {
    let home = if is_oracle() {
        static PRODUCT: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
        let product = PRODUCT
            .get_or_init(|| {
                let output = std::process::Command::new("python3")
                    .arg(concat!(
                        env!("CARGO_MANIFEST_DIR"),
                        "/scripts/prepare-oracle-fixture.py"
                    ))
                    .arg("jvm-configuration")
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                std::path::PathBuf::from(String::from_utf8(output.stdout).unwrap().trim())
            })
            .clone();
        ws.oracle_home = Some(product.clone());
        product.join("plugins/jdtls.rust.jvmconfiguration.tests_1.0.0/fakejdk/22")
    } else if let Some(home) = modern()
        .then(|| std::env::var_os("JAVA_HOME").map(std::path::PathBuf::from))
        .flatten()
        .filter(|home| home.join("lib/jrt-fs.jar").is_file())
    {
        // Java 22 compliance needs a system library (`lib/modules`); the stub rt.jar
        // below only works at the pom's 1.8 level.
        home
    } else {
        let home = ws.external_dir().join("test-vm-22");
        std::fs::create_dir_all(home.join("lib")).unwrap();
        std::fs::copy(
            fixtures_dir().join("fakejdk/22/rtstubs.jar"),
            home.join("lib/rt.jar"),
        )
        .unwrap();
        std::fs::write(home.join("release"), "JAVA_VERSION=\"22\"\n").unwrap();
        home
    };
    ws.settings["java"]["home"] = json!(home);
}

// CleanUpsTest.setup: Java 22 compliance and the formatter options below,
// installed on the project with IJavaProject.setOptions after the import.
fn compliance_options() -> std::collections::BTreeMap<String, String> {
    let mut options = test_default_options();
    for key in ["source", "compliance", "codegen.targetPlatform"] {
        options.insert(format!("org.eclipse.jdt.core.compiler.{key}"), "22".into());
    }
    options.insert(
        "org.eclipse.jdt.core.formatter.number_of_empty_lines_to_preserve".into(),
        "99".into(),
    );
    options.insert(
        "org.eclipse.jdt.core.formatter.indent_switchstatements_compare_to_switch".into(),
        "true".into(),
    );
    options
}

thread_local! {
    static MODERN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the running test needs Java 22 compliance. CleanUpsTest.setup always installs it; our
/// harness keeps the stub JDK at the pom's 1.8 level for the tests that do not need it, because
/// the stub `rt.jar` has no system library, which the compiler requires from Java 9 on.
fn modern() -> bool {
    is_oracle() || MODERN.with(|modern| modern.get())
}

/// A test that needs Java 22 compliance (language features after 1.8).
fn setup_modern(file: &str, source: &str, ids: &[&str]) -> (Workspace, String) {
    MODERN.with(|modern| modern.set(true));
    setup_named(file, source, ids)
}

fn setup(source: &str, ids: &[&str]) -> (Workspace, String) {
    setup_named("A.java", source, ids)
}

fn setup_named(file: &str, source: &str, ids: &[&str]) -> (Workspace, String) {
    let mut ws = Workspace::new();
    ws.import_projects(&["maven/quickstart"]);
    ws.use_upstream_maven_test_jdk("test-quickstart", "22");
    let root = ws.project_root("test-quickstart");
    ws.set_project_options(&root, &compliance_options());
    ws.settings["java"]["cleanup"] = json!({"actions": ids});
    ws.init_options["extendedClientCapabilities"]["canUseInternalSettings"] = json!(false);
    test_vm(&mut ws);
    let uri = ws.create_cu(&root, "src/main/java", "test1", file, source);
    (ws, uri)
}

fn edits(ws: &mut Workspace, uri: &str) -> Value {
    ws.wait_for_background_jobs();
    // The Maven importer resets the compiler level to the pom's 1.8 once the
    // server runs; upstream calls setOptions after the import.
    if modern() {
        let root = ws.project_root("test-quickstart");
        ws.set_project_options(&root, &compliance_options());
        ws.wait_for_background_jobs();
    }
    ws.open(uri);
    ws.request("java/cleanup", json!({"uri": uri}))["changes"].get(uri).cloned().unwrap_or(json!([]))
}

#[test]
fn test_no_clean_up() {
    let source = "package test1;\npublic class A implements Runnable {\n    public void run() {} \n    /**\n     * @deprecated\n     */\n    public void destroy() {} \n}\n";
    let (mut ws, uri) = setup(source, &[]);
    assert_eq!(0, edits(&mut ws, &uri).as_array().unwrap().len());
}

#[test]
fn test_invert_equals_clean_up() {
    // Preserve the original missing semicolon and suppressed text-block newline.
    let source = "package test1;\npublic class A {\n    String message;\n    boolean result1 = message.equals(\"text\");\n    boolean result2 = message.equalsIgnoreCase(\"text\")}\n";
    let (mut ws, uri) = setup(source, &["invertEquals"]);
    let actual = apply_edits(source, edits(&mut ws, &uri).as_array().unwrap());
    let expected = "package test1;\npublic class A {\n    String message;\n    boolean result1 = \"text\".equals(message);\n    boolean result2 = \"text\".equalsIgnoreCase(message)}\n";
    assert_eq!(expected, actual);
}

#[test]
fn test_organize_imports_cleanup() {
    let source = "package test1;\npublic class A {\n    public void test() {\n        List<String> a1;\n\t    Iterator<String> a2;\n\t    Map<String, String> a3;\n\t    Set<String> a4;\n\t    JarFile a5;\n\t    StringTokenizer a6;\n\t    Path a7;\n\t    URI a8;\n\t    HttpURLConnection a9;\n\t    InputStream a10;\n\t    Field a11;\n\t    Parser a12;\n    }\n}\n";
    let expected = "package test1;\n\nimport java.io.InputStream;\nimport java.net.HttpURLConnection;\nimport java.net.URI;\nimport java.nio.file.Path;\nimport java.util.Iterator;\nimport java.util.List;\nimport java.util.Map;\nimport java.util.Set;\nimport java.util.StringTokenizer;\nimport java.util.jar.JarFile;\n\npublic class A {\n    public void test() {\n        List<String> a1;\n\t    Iterator<String> a2;\n\t    Map<String, String> a3;\n\t    Set<String> a4;\n\t    JarFile a5;\n\t    StringTokenizer a6;\n\t    Path a7;\n\t    URI a8;\n\t    HttpURLConnection a9;\n\t    InputStream a10;\n\t    Field a11;\n\t    Parser a12;\n    }\n}\n";
    let (mut ws, uri) = setup(source, &["organizeImports"]);
    assert_eq!(
        expected,
        apply_edits(source, edits(&mut ws, &uri).as_array().unwrap())
    );
}

#[test]
fn test_override_clean_up() {
    let source = "package test1;\npublic class A implements Runnable {\n    public void run() {} \n    /**\n     * @deprecated\n     */\n    public void destroy() {} \n}\n";
    let expected = "package test1;\npublic class A implements Runnable {\n    @Override\n    public void run() {} \n    /**\n     * @deprecated\n     */\n    public void destroy() {} \n}\n";
    let (mut ws, uri) = setup_named("A.java", source, &["addOverride"]);
    assert_eq!(
        expected,
        apply_edits(source, edits(&mut ws, &uri).as_array().unwrap())
    );
}

#[test]
fn test_deprecated_clean_up() {
    let source = "package test1;\npublic class A implements Runnable {\n    public void run() {} \n    /**\n     * @deprecated\n     */\n    public void destroy() {} \n}\n";
    let expected = "package test1;\npublic class A implements Runnable {\n    public void run() {} \n    /**\n     * @deprecated\n     */\n    @Deprecated\n    public void destroy() {} \n}\n";
    let (mut ws, uri) = setup_named("A.java", source, &["addDeprecated"]);
    assert_eq!(
        expected,
        apply_edits(source, edits(&mut ws, &uri).as_array().unwrap())
    );
}

#[test]
fn test_use_this_clean_up() {
    let source = "package test1;\npublic class A {\n    private int value;\n    public int getValue() {\n        return value;\n    }\n}\n";
    let expected = "package test1;\npublic class A {\n    private int value;\n    public int getValue() {\n        return this.value;\n    }\n}\n";
    let (mut ws, uri) = setup_named("A.java", source, &["qualifyMembers"]);
    assert_eq!(
        expected,
        apply_edits(source, edits(&mut ws, &uri).as_array().unwrap())
    );
}

#[test]
fn test_use_class_name_clean_up1() {
    let source = "package test1;\npublic class A {\n    private static final int VALUE = 10;\n    public int getValue() {\n        return VALUE;\n    }\n}\n";
    let expected = "package test1;\npublic class A {\n    private static final int VALUE = 10;\n    public int getValue() {\n        return A.VALUE;\n    }\n}\n";
    let (mut ws, uri) = setup_named("A.java", source, &["qualifyStaticMembers"]);
    assert_eq!(
        expected,
        apply_edits(source, edits(&mut ws, &uri).as_array().unwrap())
    );
}

#[test]
fn test_use_class_name_clean_up2() {
    let source = "package test1;\nimport static java.lang.System.out;\npublic class A {\n    private static final int VALUE = 10;\n    public int getValue() {\n        out.println(\"moo\");\n        return A.VALUE;\n    }\n}\n";
    let expected = "package test1;\nimport static java.lang.System.out;\npublic class A {\n    private static final int VALUE = 10;\n    public int getValue() {\n        System.out.println(\"moo\");\n        return A.VALUE;\n    }\n}\n";
    let (mut ws, uri) = setup_named("A.java", source, &["qualifyStaticMembers"]);
    assert_eq!(
        expected,
        apply_edits(source, edits(&mut ws, &uri).as_array().unwrap())
    );
}

#[test]
fn test_access_clean_ups_dont_interfere() {
    let source = "package test1;\npublic class A {\n    private static final int NUMBER = 10;\n    private static final int value;\n    public int getValue() {\n        return this.value;\n    }\n}\n";
    let (mut ws, uri) = setup(source, &["qualifyStaticMembers", "qualifyMembers"]);
    assert_eq!(0, edits(&mut ws, &uri).as_array().unwrap().len());

    let source = "package test1;\npublic class A {\n    private static final int NUMBER = 10;\n    private static final int value;\n    public int getValue() {\n        return A.NUMBER;\n    }\n}\n";
    ws.change(&uri, source);
    assert_eq!(0, edits(&mut ws, &uri).as_array().unwrap().len());
}

#[test]
fn test_add_final_modifiers_where_possible() {
    let source = "package test1;\n\npublic class AddModifier {\n\nprivate String label1;\nprotected String label2;\npublic String label3;\nprivate String label4 = \"\";\nprotected String label5 = \"\";\npublic String label6 = \"\";\nprivate final String label7 = \"\";\n\npublic void test(String foo) {\n    String label8, label9 = \"\";\n    String label10;\n    String label11 = \"\";\n    final String label12 = \"\";\n\t}\n}";
    let expected = "package test1;\n\npublic class AddModifier {\n\nprivate String label1;\nprotected String label2;\npublic String label3;\nprivate final String label4 = \"\";\nprotected String label5 = \"\";\npublic String label6 = \"\";\nprivate final String label7 = \"\";\n\npublic void test(final String foo) {\n    final String label8, label9 = \"\";\n    final String label10;\n    final String label11 = \"\";\n    final String label12 = \"\";\n\t}\n}";
    let (mut ws, uri) = setup_named("AddModifier.java", source, &["addFinalModifier"]);
    assert_eq!(
        expected,
        apply_edits(source, edits(&mut ws, &uri).as_array().unwrap())
    );
}

#[test]
fn test_convert_to_switch_expression() {
    let source = "package test1;\n\npublic class SwitchExpression {\n    public void test() {\n        Day day2 = Day.THURSDAY;\n        String message2;\n        switch (day2) {\n            case SATURDAY:\n            case SUNDAY:\n                message2 = \"Weekend!\";\n                break;\n            case MONDAY:\n            case TUESDAY:\n            case WEDNESDAY:\n            case THURSDAY:\n            case FRIDAY:\n                message2 = \"Weekday\";\n                break;\n            default:\n                message2 = \"???\";\n        }\n    }\n\n    public enum Day {\n        MONDAY, TUESDAY, WEDNESDAY, THURSDAY, FRIDAY, SATURDAY, SUNDAY\n    };\n}";
    let expected = "package test1;\n\npublic class SwitchExpression {\n    public void test() {\n        Day day2 = Day.THURSDAY;\n        String message2 = switch (day2) {\n            case SATURDAY, SUNDAY -> \"Weekend!\";\n            case MONDAY, TUESDAY, WEDNESDAY, THURSDAY, FRIDAY -> \"Weekday\";\n            default -> \"???\";\n        };\n    }\n\n    public enum Day {\n        MONDAY, TUESDAY, WEDNESDAY, THURSDAY, FRIDAY, SATURDAY, SUNDAY\n    };\n}";
    let (mut ws, uri) = setup_modern("SwitchExpression.java", source, &["switchExpression"]);
    assert_eq!(
        expected,
        apply_edits(source, edits(&mut ws, &uri).as_array().unwrap())
    );
}

#[test]
fn test_pattern_match_instanceof() {
    let source = "package test1;\n\npublic class InstanceofPatternMatch {\n\tpublic void test() {\n\t\tObject str = new String(\"test\");\n\t\tif (str instanceof String) {\n\t\t\tString real = (String) str;\n\t\t\tSystem.out.println(real.substring(0));\n\t\t}\n\t}\n}";
    let expected = "package test1;\n\npublic class InstanceofPatternMatch {\n\tpublic void test() {\n\t\tObject str = new String(\"test\");\n\t\tif (str instanceof String real) {\n\t\t\tSystem.out.println(real.substring(0));\n\t\t}\n\t}\n}";
    let (mut ws, uri) = setup_modern("InstanceofPatternMatch.java", source, &["instanceofPatternMatch"]);
    assert_eq!(
        expected,
        apply_edits(source, edits(&mut ws, &uri).as_array().unwrap())
    );
}

#[test]
fn test_lambda_expression() {
    let source = "package test1;\n\nimport java.util.function.IntConsumer;\n\npublic class LambdaExpression {\n    public void test() {\n        IntConsumer c = new IntConsumer() {\n            @Override\n            public void accept(int value) {\n                System.out.println(value);\n\t           }\n        };\n    }\n}";
    let expected = "package test1;\n\nimport java.util.function.IntConsumer;\n\npublic class LambdaExpression {\n    public void test() {\n        IntConsumer c = value -> System.out.println(value);\n    }\n}";
    let (mut ws, uri) = setup_modern("LambdaExpression.java", source, &["lambdaExpressionFromAnonymousClass"]);
    assert_eq!(
        expected,
        apply_edits(source, edits(&mut ws, &uri).as_array().unwrap())
    );
}

#[test]
fn test_multi_cleanup() {
    let source = "package test1;\n\nimport java.io.File;\nimport java.io.FileFilter;\nimport java.util.Arrays;\n\npublic class MutliCleanup {\n    public void test() {\n        String PATH = \"/this/is/some/path\";\n        String MESSAGE = \"This is a message.\" +\n                \"This message has multiple lines.\" +\n                \"We can convert it to a text block\";\n\n        Object[] obj = Arrays.asList(PATH).toArray();\n        if (obj[0] instanceof String) {\n            String tmp = (String) obj[0];\n            File f = new File(tmp);\n            File[] filtered = f.listFiles(new FileFilter() {\n                @Override\n                public boolean accept(File path) {\n                    return true;\n                }\n            });\n        }\n    }\n}\n";
    let expected = "package test1;\n\nimport java.io.File;\nimport java.io.FileFilter;\nimport java.util.Arrays;\n\npublic class MutliCleanup {\n    public void test() {\n        final String PATH = \"/this/is/some/path\";\n        final String MESSAGE = \"\"\"\n            This is a message.\\\n            This message has multiple lines.\\\n            We can convert it to a text block\"\"\";\n\n        final Object[] obj = Arrays.asList(PATH).toArray();\n        if (obj[0] instanceof final String tmp) {\n            final File f = new File(tmp);\n            final File[] filtered = f.listFiles((FileFilter) path -> true);\n        }\n    }\n}\n";
    let (mut ws, uri) = setup_modern("MultiCleanup.java", source, &["lambdaExpressionFromAnonymousClass", "instanceofPatternMatch", "stringConcatToTextBlock", "addFinalModifier"]);
    assert_eq!(
        expected,
        apply_edits(source, edits(&mut ws, &uri).as_array().unwrap())
    );
}

#[test]
fn test_try_with_resource_clean_up() {
    let source = "package test1;\nimport java.io.FileInputStream;\nimport java.io.IOException;\npublic class A {\n    public void test() {\n        final FileInputStream inputStream = new FileInputStream(\"out.txt\");\n        try {\n            System.out.println(inputStream.read());\n        } finally {\n            inputStream.close();\n        }\n    }\n}\n";
    let expected = "package test1;\nimport java.io.FileInputStream;\nimport java.io.IOException;\npublic class A {\n    public void test() {\n        final FileInputStream inputStream = new FileInputStream(\"out.txt\");\n        try (inputStream) {\n            System.out.println(inputStream.read());\n        }\n    }\n}\n";
    let (mut ws, uri) = setup_modern("A.java", source, &["tryWithResource"]);
    assert_eq!(
        expected,
        apply_edits(source, edits(&mut ws, &uri).as_array().unwrap())
    );
}

#[test]
fn test_rename_unused_lambda_parameter_cleanup() {
    let source = "package test1;\npublic class A {\n    private interface J {\n\t    public void run(String a, String b);\n    }\n    public void test() {\n        J j = (a, b) -> System.out.println(a);\n\t    j.run(\"a\", \"b\");\n    }\n}\n";
    let expected = "package test1;\npublic class A {\n    private interface J {\n\t    public void run(String a, String b);\n    }\n    public void test() {\n        J j = (a, _) -> System.out.println(a);\n\t    j.run(\"a\", \"b\");\n    }\n}\n";
    let (mut ws, uri) = setup_modern("A.java", source, &["renameUnusedLocalVariables"]);
    assert_eq!(
        expected,
        apply_edits(source, edits(&mut ws, &uri).as_array().unwrap())
    );
}

#[test]
fn test_pattern_instanceof_to_switch() {
    let source = "            package test1;\n            public class E {\n                public void foo(Object x, Object y) {\n                    int i, j;\n                    double d;\n                    boolean b;\n                    if (x instanceof Integer xint) {\n                        i = xint.intValue();\n                    } else if (x instanceof Double xdouble) {\n                        d = xdouble.doubleValue();\n                    } else if (x instanceof Boolean xboolean) {\n                        b = xboolean.booleanValue();\n                    } else {\n                        i = 0;\n                        d = 0.0D;\n                        b = false;\n                    }\n                }\n            }\n";
    let expected = "            package test1;\n            public class E {\n                public void foo(Object x, Object y) {\n                    int i, j;\n                    double d;\n                    boolean b;\n                    switch (x) {\n                        case Integer xint -> i = xint.intValue();\n                        case Double xdouble -> d = xdouble.doubleValue();\n                        case Boolean xboolean -> b = xboolean.booleanValue();\n                        case null, default -> {\n                            i = 0;\n                            d = 0.0D;\n                            b = false;\n                        }\n                    }\n                }\n            }\n";
    let (mut ws, uri) = setup_modern("A.java", source, &["useSwitchForInstanceofPattern"]);
    assert_eq!(
        expected,
        apply_edits(source, edits(&mut ws, &uri).as_array().unwrap())
    );
}

#[test]
fn test_redundant_modifiers_cleanup() {
    let source = "package test1;\npublic abstract interface IFoo {\n\tpublic static final int MAGIC_NUMBER = 646;\n\tpublic abstract int foo ();\n\tpublic int bar (int bazz);\n}\n";
    let expected = "package test1;\npublic interface IFoo {\n\tint MAGIC_NUMBER = 646;\n\tint foo ();\n\tint bar (int bazz);\n}\n";
    let (mut ws, uri) = setup_named("A.java", source, &["redundantModifiers"]);
    assert_eq!(
        expected,
        apply_edits(source, edits(&mut ws, &uri).as_array().unwrap())
    );
}

#[test]
fn test_organize_imports_cleanup_adds_module_requirement() {
    let mut ws = Workspace::new();
    let options = common::modules::java9(test_default_options());
    let root = ws.new_empty_project(&options);
    let descriptor = "module demo {\n}\n";
    let module = common::modules::setup_modular_project(&mut ws, &root, &options, false, descriptor);
    ws.settings["java"]["cleanup"] = json!({"actions": ["organizeImports"]});
    ws.init_options["extendedClientCapabilities"]["canUseInternalSettings"] = json!(false);
    let source_text = "package demo;\nclass A { One one; }\n";
    let source = ws.create_cu(&root, "src", "demo", "A.java", source_text);

    let edits = ws.request("java/cleanup", json!({"uri": source}));
    let changes = edits["changes"].as_object().unwrap();
    assert_eq!(2, changes.len(), "{edits:#}");
    assert!(apply_edits(source_text, changes[&source].as_array().unwrap()).contains("import dep.One;"));
    assert!(apply_edits(descriptor, changes[&module].as_array().unwrap()).contains("requires dependency;"));

    let descriptor = "module demo { uses One; }\n";
    let module = ws.create_cu(&root, "src", "", "module-info.java", descriptor);
    ws.wait_for_background_jobs();
    let edits = ws.request("java/cleanup", json!({"uri": module}));
    let result = apply_edits(descriptor, edits["changes"][&module].as_array().unwrap());
    assert!(result.contains("import dep.One;"), "{result}");
    assert!(result.contains("requires dependency;"), "{result}");
}
