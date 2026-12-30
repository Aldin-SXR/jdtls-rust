//! Extra scenarios beyond the upstream suite: the clean ups that `CleanUpRegistry` registers
//! and `CleanUpsTest` does not cover (`redundantSuperCall`, `redundantIfCondition`,
//! `redundantComparisonStatement`, `redundantFallingThroughBlockEnd`, `lambdaExpression`, the
//! `CleanUpConstants` spellings of every id) with the JDT sources of the 1.58 oracle as the
//! reference. The expected texts in `tests/fixtures/extra_cleanups.json` were recorded from the
//! jdt.ls 1.58.0 oracle (`JDTLS_ORACLE=1 EXTRA_HARVEST_OUT=<file>`), and the same file is
//! asserted against this server and against the oracle.
mod common;
use common::jdtls::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn test_vm(ws: &mut Workspace) {
    let home = if is_oracle() {
        static PRODUCT: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
        let product = PRODUCT
            .get_or_init(|| {
                let output = std::process::Command::new("python3")
                    .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/prepare-oracle-fixture.py"))
                    .arg("jvm-configuration")
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
                std::path::PathBuf::from(String::from_utf8(output.stdout).unwrap().trim())
            })
            .clone();
        ws.oracle_home = Some(product.clone());
        product.join("plugins/jdtls.rust.jvmconfiguration.tests_1.0.0/fakejdk/22")
    } else {
        std::env::var_os("JAVA_HOME")
            .map(std::path::PathBuf::from)
            .filter(|home| home.join("lib/jrt-fs.jar").is_file())
            .expect("JAVA_HOME of a JDK 22 or later")
    };
    ws.settings["java"]["home"] = json!(home);
}

fn compliance_options() -> BTreeMap<String, String> {
    let mut options = test_default_options();
    for key in ["source", "compliance", "codegen.targetPlatform"] {
        options.insert(format!("org.eclipse.jdt.core.compiler.{key}"), "22".into());
    }
    options.insert("org.eclipse.jdt.core.formatter.number_of_empty_lines_to_preserve".into(), "99".into());
    options.insert("org.eclipse.jdt.core.formatter.indent_switchstatements_compare_to_switch".into(), "true".into());
    options
}

/// `(name, cleanup ids, source)`; every source is class `test1.A`.
const SCENARIOS: &[(&str, &[&str], &str)] = &[
    (
        "super_call",
        &["redundantSuperCall"],
        "package test1;\npublic class A extends Object {\n    public A() {\n        super();\n    }\n    public A(int x) {\n        // keep me\n        super(); // trailing\n        System.out.println(x);\n    }\n}\nclass B extends A {\n    B() {\n        super(1);\n    }\n}\n",
    ),
    (
        "super_call_constant",
        &["cleanup.no_super"],
        "package test1;\npublic class A {\n    public A() {\n        super();\n    }\n}\n",
    ),
    (
        "if_condition",
        &["redundantIfCondition"],
        "package test1;\npublic class A {\n    int f(boolean isValid) {\n        if (isValid) {\n            return 0;\n        } else if (!isValid) {\n            return -1;\n        }\n        return 5;\n    }\n    void g(int a, int b) {\n        if (a > b) {\n            System.out.println(\"x\");\n        } else if (a <= b) {\n            System.out.println(\"y\");\n        } else {\n            System.out.println(\"z\");\n        }\n        if (a == b) {\n            System.out.println(1);\n        } else if (a != b) {\n            System.out.println(2);\n        }\n    }\n    void h(boolean x, boolean y) {\n        if (x && y) {\n            run();\n        } else if (!x || !y) {\n            run2();\n        }\n        if (x) {\n            return;\n        } else if (!x) {\n            return;\n        }\n        if (m()) {\n            run();\n        } else if (!m()) {\n            run2();\n        }\n    }\n    boolean m() { return true; }\n    void run() {}\n    void run2() {}\n}\n",
    ),
    (
        "comparison_statement",
        &["redundantComparisonStatement"],
        "package test1;\npublic class A {\n    int f(int i) {\n        if (i != 123) {\n            return i;\n        } else {\n            return 123;\n        }\n    }\n    int g(int i) {\n        if (i == 123) {\n            return 123;\n        }\n        return i;\n    }\n    int h(int i) {\n        int j;\n        if (i == 5) {\n            j = 5;\n        } else {\n            j = i;\n        }\n        return j;\n    }\n    int k(int i) {\n        if (i != 5) {\n            return i;\n        }\n        return 5;\n    }\n    int n(int i) {\n        if (i == 5) {\n            return 6;\n        }\n        return i;\n    }\n}\n",
    ),
    (
        "falling_through_block_end",
        &["redundantFallingThroughBlockEnd"],
        "package test1;\npublic class A {\n    int f(int i) {\n        if (0 < i) {\n            System.out.println(\"Doing something\");\n            return i + 10;\n        }\n        return i + 10;\n    }\n    void g(boolean b, int[] xs) {\n        for (int x : xs) {\n            if (b) {\n                work(x);\n                continue;\n            }\n            work(x);\n        }\n    }\n    void h(int i) {\n        try {\n            work(i);\n        } catch (Exception e) {\n            work(0);\n            return;\n        }\n        work(0);\n    }\n    void k(int i) {\n        if (i > 0) {\n            work(1);\n            return;\n        } else {\n            work(2);\n            return;\n        }\n    }\n    void work(int i) {}\n}\n",
    ),
    (
        "lambda_method_refs",
        &["lambdaExpression"],
        "package test1;\nimport java.util.*;\nimport java.util.function.*;\npublic class A {\n    String name = \"x\";\n    int len() { return 1; }\n    void test(List<String> l) {\n        Function<String, Integer> f1 = s -> s.length();\n        Function<String, Integer> f2 = (s) -> s.length();\n        Supplier<List<String>> f3 = () -> new ArrayList<>();\n        Function<String, String> f4 = s -> { return s.trim(); };\n        Predicate<Object> f5 = o -> o instanceof String;\n        Function<String, Integer> f6 = x -> Integer.parseInt(x);\n        Consumer<String> f7 = x -> System.out.println(x);\n        Supplier<Integer> f8 = () -> len();\n        BiFunction<String, String, Boolean> f9 = (a, b) -> a.equals(b);\n        Runnable f10 = () -> { return; };\n        Function<String, Integer> f11 = s -> s.length() + 1;\n        l.forEach(e -> System.out.println(e));\n    }\n}\n",
    ),
    (
        "lambda_constant",
        &["cleanup.simplify_lambda_expression_and_method_ref"],
        "package test1;\nimport java.util.function.*;\npublic class A {\n    Function<String, Integer> f = s -> s.length();\n}\n",
    ),
    (
        "rename_unused_constant",
        &["cleanup.remove_unused_local_variables"],
        "package test1;\npublic class A {\n    void test() {\n        int unused = 3;\n        int used = 4;\n        System.out.println(used);\n    }\n}\n",
    ),
    (
        "all_new_together",
        &["redundantSuperCall", "redundantIfCondition", "lambdaExpression", "redundantComparisonStatement", "redundantFallingThroughBlockEnd"],
        "package test1;\nimport java.util.function.*;\npublic class A {\n    A() {\n        super();\n    }\n    int f(int i, Function<String, Integer> g) {\n        Function<String, Integer> h = s -> s.length();\n        if (i != 3) {\n            return i;\n        } else {\n            return 3;\n        }\n    }\n}\n",
    ),

    (
        "invert_equals_variants",
        &["invertEquals"],
        "package test1;\npublic class A {\n    String message;\n    boolean[] r(String other, Object o) {\n        return new boolean[] {\n            message.equals(\"text\"),\n            this.message.equals(\"a\" + \"b\"),\n            message.equals(this),\n            other.equals(message + \"x\"),\n            message.equals(null),\n            message.equals(1),\n            message.equalsIgnoreCase(\"a\" + o),\n            (message).equals(\"t\"),\n            message.equals((\"t\"))\n        };\n    }\n}\n",
    ),
    (
        "redundant_modifiers",
        &["redundantModifiers"],
        "package test1;\npublic interface A {\n    public static final int X = 1;\n    public abstract void m();\n    public abstract static interface Inner { public abstract void n(); }\n    static enum E { X; private E() {} }\n    final class C { public final void f() {} }\n}\nfinal class F {\n    final void g() {}\n    @SafeVarargs final void h(java.util.List<String>... l) {}\n}\n",
    ),
    (
        "override_variants",
        &["addOverride"],
        "package test1;\npublic class A implements Runnable, Comparable<A> {\n    public void run() {}\n    public int compareTo(A o) { return 0; }\n    public String toString() { return \"\"; }\n    public int hashCode() { return 1; }\n    static class I implements Runnable { public void run() {} }\n    Runnable r = new Runnable() { public void run() {} };\n    enum E implements Runnable { X { public void run() {} }; public void run() {} }\n    record R(int a) implements Runnable { public void run() {} public int a() { return a; } }\n}\n",
    ),
    (
        "deprecated_variants",
        &["addDeprecated"],
        "package test1;\npublic class A {\n    /** @deprecated use other */\n    public int f;\n    /** @deprecated */\n    public class In {}\n    /** @deprecated */\n    public A() {}\n    /** @deprecated */\n    public void m() {}\n    /** no deprecation */\n    public void n() {}\n    /** @deprecated */\n    @Deprecated public void o() {}\n}\n",
    ),
    (
        "final_variants",
        &["addFinalModifier"],
        "package test1;\npublic class A {\n    private int a;\n    private int b = 1;\n    private int c;\n    A() { c = 3; }\n    void f(int p, String... q) {\n        int x = 1;\n        int y;\n        y = 2;\n        int z = 3;\n        z++;\n        for (int i = 0; i < 3; i++) {}\n        for (String s : q) {}\n        try { } catch (RuntimeException e) { }\n        java.util.function.Function<String, String> fn = (s) -> s;\n    }\n}\n",
    ),
    (
        "qualify_members_variants",
        &["qualifyMembers"],
        "package test1;\npublic class A {\n    int f;\n    static int sf;\n    void m() {}\n    static void sm() {}\n    void t(int f) {\n        int a = f;\n        a = this.f + sf;\n        m();\n        sm();\n        this.m();\n        Runnable r = () -> { m(); int b = A.this.f + f; };\n        new Object() { void q() { m2(); int c = f; } void m2() {} };\n    }\n    class In { void u() { m(); int d = f; } }\n}\n",
    ),
    (
        "qualify_static_variants",
        &["qualifyStaticMembers"],
        "package test1;\nimport static java.lang.Math.*;\nimport static java.util.Collections.emptyList;\npublic class A {\n    static int sf;\n    static void sm() {}\n    int g = 3;\n    void t() {\n        sf = 1;\n        sm();\n        double d = abs(-1) + max(1, 2);\n        java.util.List<String> l = emptyList();\n        int x = this.sf;\n    }\n    static class In { void u() { sf++; sm(); } }\n}\nclass B extends A { void v() { sf = 2; sm(); } }\n",
    ),
    (
        "instanceof_pattern",
        &["instanceofPatternMatch"],
        "package test1;\npublic class A {\n    void f(Object o) {\n        if (o instanceof String) {\n            String s = (String) o;\n            System.out.println(s.length());\n        }\n        if (!(o instanceof Integer)) {\n            return;\n        }\n        Integer i = (Integer) o;\n        System.out.println(i);\n    }\n    boolean g(Object o) {\n        return o instanceof String && ((String) o).isEmpty();\n    }\n    void h(Object o) {\n        if (o instanceof String && ((String) o).length() > 2) {\n            System.out.println(\"long\");\n        } else if (o instanceof Long) {\n            Long l = (Long) o;\n        }\n    }\n}\n",
    ),
    (
        "switch_expression",
        &["switchExpression"],
        "package test1;\npublic class A {\n    int f(int i) {\n        int r;\n        switch (i) {\n            case 1:\n                r = 10;\n                break;\n            case 2:\n            case 3:\n                r = 20;\n                break;\n            default:\n                r = 0;\n        }\n        return r;\n    }\n    int g(int i) {\n        switch (i) {\n            case 1:\n                return 5;\n            default:\n                return 6;\n        }\n    }\n    void h(int i) {\n        switch (i) {\n            case 1: System.out.println(1); break;\n            default: System.out.println(2);\n        }\n    }\n}\n",
    ),
    (
        "try_with_resource",
        &["tryWithResource"],
        "package test1;\nimport java.io.*;\npublic class A {\n    void f(String p) throws IOException {\n        FileInputStream in = new FileInputStream(p);\n        try {\n            in.read();\n        } finally {\n            in.close();\n        }\n    }\n    void g(String p) throws IOException {\n        BufferedReader r = null;\n        try {\n            r = new BufferedReader(new FileReader(p));\n            r.readLine();\n        } finally {\n            if (r != null) {\n                r.close();\n            }\n        }\n    }\n}\n",
    ),
    (
        "text_block",
        &["stringConcatToTextBlock"],
        "package test1;\npublic class A {\n    String a = \"line1\\n\" +\n        \"line2\\n\" +\n        \"line3\";\n    String b = \"x\" + \"y\";\n    String c = \"a\\n\" + \"b \\\"q\\\"\\n\";\n    String d = \"one\\n\" + var() + \"two\\n\";\n    String var() { return \"\"; }\n}\n",
    ),
    (
        "switch_instanceof",
        &["useSwitchForInstanceofPattern"],
        "package test1;\npublic class A {\n    String f(Object o) {\n        if (o instanceof String s) {\n            return s;\n        } else if (o instanceof Integer i) {\n            return \"\" + i;\n        } else if (o instanceof Long l) {\n            return \"L\";\n        } else {\n            return \"?\";\n        }\n    }\n}\n",
    ),
    (
        "lambda_from_anonymous",
        &["lambdaExpressionFromAnonymousClass"],
        "package test1;\nimport java.util.*;\npublic class A {\n    Runnable r = new Runnable() { public void run() { System.out.println(); } };\n    Comparator<String> c = new Comparator<String>() {\n        @Override public int compare(String a, String b) { return a.length() - b.length(); }\n    };\n    Runnable self = new Runnable() { public void run() { this.run(); } };\n    Runnable nested = new Runnable() { public void run() { Runnable q = new Runnable() { public void run() {} }; } };\n}\n",
    ),
    (
        "unused_lambda_param",
        &["renameUnusedLocalVariables"],
        "package test1;\nimport java.util.function.*;\npublic class A {\n    void f() {\n        BiFunction<String, String, String> fn = (a, b) -> a;\n        Function<String, String> g = x -> \"c\";\n        int unused = 3;\n    }\n}\n",
    ),
    (
        "organize_imports",
        &["organizeImports"],
        "package test1;\nimport java.util.*;\nimport java.io.*;\nimport static java.lang.Math.abs;\npublic class A {\n    List<String> l;\n    File f;\n}\n",
    ),
    (
        "multi_sequence",
        &["qualifyMembers", "addOverride", "addFinalModifier", "organizeImports", "invertEquals"],
        "package test1;\nimport java.util.*;\npublic class A implements Runnable {\n    String f;\n    public void run() { boolean b = f.equals(\"x\"); int k = 3; }\n}\n",
    ),
    (
        "unknown_id",
        &["doesNotExist", "addOverride"],
        "package test1;\npublic class A implements Runnable {\n    public void run() {}\n}\n",
    ),
    (
        "only_unknown_id",
        &["doesNotExist"],
        "package test1;\npublic class A implements Runnable {\n    public void run() {}\n}\n",
    ),
];

fn fixture_path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/extra_cleanups.json")
}

fn run_all() -> BTreeMap<String, String> {
    let mut ws = Workspace::new();
    ws.import_projects(&["maven/quickstart"]);
    ws.use_upstream_maven_test_jdk("test-quickstart", "22");
    let root = ws.project_root("test-quickstart");
    ws.set_project_options(&root, &compliance_options());
    ws.settings["java"]["cleanup"] = json!({"actions": []});
    ws.init_options["extendedClientCapabilities"]["canUseInternalSettings"] = json!(false);
    test_vm(&mut ws);
    let uri = ws.create_cu(&root, "src/main/java", "test1", "A.java", "package test1;\npublic class A {}\n");
    ws.wait_for_background_jobs();
    ws.set_project_options(&root, &compliance_options());
    ws.wait_for_background_jobs();
    ws.open(&uri);
    let mut results = BTreeMap::new();
    for (name, ids, source) in SCENARIOS {
        let mut settings = ws.settings.clone();
        settings["java"]["cleanup"] = json!({"actions": ids});
        ws.update_settings(settings);
        ws.change(&uri, source);
        ws.wait_for_background_jobs();
        let edits: Value = ws.request("java/cleanup", json!({"uri": uri}))["changes"][&uri].clone();
        let text = apply_edits(source, edits.as_array().cloned().unwrap_or_default().as_slice());
        results.insert((*name).to_owned(), text);
    }
    results
}

/// Every scenario gives the text that the oracle produced.
#[test]
fn test_extra_cleanups_match_oracle_recording() {
    let results = run_all();
    if let Some(out) = std::env::var_os("EXTRA_HARVEST_OUT") {
        std::fs::write(out, serde_json::to_string_pretty(&results).unwrap()).unwrap();
        return;
    }
    let expected: BTreeMap<String, String> = serde_json::from_str(&std::fs::read_to_string(fixture_path()).unwrap()).unwrap();
    let mut failures = Vec::new();
    for (name, actual) in &results {
        match expected.get(name) {
            Some(want) if want == actual => {}
            Some(want) => failures.push(format!("--- {name}\nexpected:\n{want}\nactual:\n{actual}")),
            None => failures.push(format!("--- {name}: no recording")),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
