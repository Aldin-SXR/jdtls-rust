//! Port of `org.eclipse.jdt.ls.core.internal.correction.TypeAnnotationQuickFixTest`.
mod common;
use common::jdtls::{fixtures_dir, test_default_options};
use common::quickfix::{Expected, QuickFixTest};

const PREFIX: &str = concat!(
        "package test;\n",
        "\n",
        "import java.lang.annotation.ElementType;\n",
        "import java.lang.annotation.Target;\n",
        "\n",
        "import org.eclipse.jdt.annotation.Nullable;\n",
        "\n",
        "@Target(ElementType.TYPE_USE) @interface X {}\n",
        "@Target(ElementType.TYPE_USE) @interface Y {}\n",
        "@Target(ElementType.TYPE_USE) @interface N { int[] v1(); String v2(); }\n",
        "@Target(ElementType.TYPE_USE) @interface S { int[] value(); }\n",
        "@Target({ ElementType.METHOD, ElementType.FIELD, ElementType.PARAMETER, ElementType.LOCAL_VARIABLE }) @interface Old {}\n",
        "\n",
        "class File {}\n",
        "\n",
        "class Outer {\n",
        "\tstatic class StaticInner {}\n",
        "\tclass Inner {}\n",
        "}\n",
        "\n",
        "class Generic<T> {@Nullable Object f;}\n",
    );

/// `runQuickFixTest2` over `setUp`.
fn run(label: &str, input: &str, output: &str) {
    let mut t = QuickFixTest::new();
    t.ws.settings["java"]["compile"] = serde_json::json!({
        "nullAnalysis": {
            "mode": "automatic",
            "nonnull": ["org.eclipse.jdt.annotation.NonNull"],
            "nullable": ["org.eclipse.jdt.annotation.Nullable"],
            "nonnullbydefault": ["org.eclipse.jdt.annotation.NonNullByDefault"]
        }
    });
    let mut options = test_default_options();
    for key in ["compliance", "source", "codegen.targetPlatform"] {
        options.insert(format!("org.eclipse.jdt.core.compiler.{key}"), "1.8".into());
    }
    for (key, value) in [
        ("formatter.tabulation.char", "space"),
        ("formatter.tabulation.size", "4"),
        ("formatter.insert_new_line_after_annotation_on_local_variable", "do not insert"),
        ("compiler.annotation.nullanalysis", "enabled"),
        ("compiler.problem.nullSpecViolation", "error"),
        ("compiler.problem.nullReference", "error"),
        ("compiler.problem.potentialNullReference", "warning"),
        ("compiler.problem.nullAnnotationInferenceConflict", "warning"),
        ("compiler.problem.nullUncheckedConversion", "warning"),
        ("compiler.problem.redundantNullCheck", "warning"),
    ] {
        options.insert(format!("org.eclipse.jdt.core.{key}"), value.into());
    }
    let root = t.ws.new_empty_project(&options);
    t.ws.add_library(&root, &fixtures_dir().join("testresources/org.eclipse.jdt.annotation_2.4.100.v20251017-1955.jar"));
    let source = |body: &str| format!("{PREFIX}public class Test {{\n{body}\n}}\n");
    let cu = t.ws.create_cu(&root, "src", "test", "Test.java", &source(input));
    t.assert_code_action_exists_expected(&cu, &Expected::new(label, &source(output)));
}

#[test]
fn test_move_annotation_m1() {
    run("Move type annotation", "@Old @Nullable test.File m1() { return null; }", "@Old test.@Nullable File m1() { return null; }");
}

#[test]
fn test_move_annotation_m1a() {
    run("Move type annotation", "@Old @X @Nullable test.File m1() { return null; }", "@Old @Nullable test.@X File m1() { return null; }");
}

#[test]
fn test_move_annotation_m2() {
    run("Move type annotation", "@Old @Nullable test.@X File m2() { return null; }", "@Old test.@X @Nullable File m2() { return null; }");
}

#[test]
fn test_move_annotation_m3() {
    run("Move type annotation", "@Nullable Outer.StaticInner m4() { return null; }", "Outer.@Nullable StaticInner m4() { return null; }");
}

#[test]
fn test_move_annotation_m4() {
    run("Move type annotation", "@Nullable Outer.@X StaticInner m3() { return null; }", "Outer.@X @Nullable StaticInner m3() { return null; }");
}

#[test]
fn test_move_annotation_m5() {
    run("Move type annotation", "@Nullable Outer.Inner m5() { return null; }", "Outer.@Nullable Inner m5() { return null; }");
}

#[test]
fn test_move_annotation_m6() {
    run("Move type annotation", "@Nullable @Y Outer.@X Inner m6() { return null; }", "@Y Outer.@X @Nullable Inner m6() { return null; }");
}

#[test]
fn test_move_annotation_m7() {
    run("Move type annotation", "@Nullable test.Generic<?> m7() { return null; }", "test.@Nullable Generic<?> m7() { return null; }");
}

#[test]
fn test_move_annotation_m8() {
    run("Move type annotation", "@Old @Nullable test.Generic<?> m8() { return null; }", "@Old test.@Nullable Generic<?> m8() { return null; }");
}

#[test]
fn test_move_annotation_m9() {
    run("Move type annotation", "@Nullable test.Generic<?>[] m9() { return null; }", "test.Generic<?> @Nullable [] m9() { return null; }");
}

#[test]
fn test_move_annotation_m10() {
    run("Move type annotation", "@Nullable test.Generic<?> @X [] m10() { return null; }", "test.Generic<?> @X @Nullable [] m10() { return null; }");
}

#[test]
fn test_move_annotation_m11() {
    run("Move type annotation", "@Old @Nullable test.Generic<?>[] m11() { return null; }", "@Old test.Generic<?> @Nullable [] m11() { return null; }");
}

#[test]
fn test_move_annotation_m12() {
    run("Move type annotation", "@Old @Nullable test.Generic<?> @Y [] @X [] m12() { return null; }", "@Old test.Generic<?> @Y @Nullable [] @X [] m12() { return null; }");
}

#[test]
fn test_move_annotation_p1() {
    run("Move type annotation", "void p1(@Nullable test.File arg) {}", "void p1(test.@Nullable File arg) {}");
}

#[test]
fn test_move_annotation_p2() {
    run("Move type annotation", "void p2(@Nullable test.@X File arg) {}", "void p2(test.@X @Nullable File arg) {}");
}

#[test]
fn test_move_annotation_p3() {
    run("Move type annotation", "void p3(@Nullable @Y Outer.@X Inner arg) {}", "void p3(@Y Outer.@X @Nullable Inner arg) {}");
}

#[test]
fn test_move_annotation_p4() {
    run("Move type annotation", "void p4(@Nullable test.Generic<?> @Y [] @X [] arg) {}", "void p4(test.Generic<?> @Y @Nullable [] @X [] arg) {}");
}

#[test]
fn test_move_annotation_l1() {
    run("Move type annotation", "void l1() { @Nullable test.@X File var1, var2;}", "void l1() { test.@X @Nullable File var1, var2;}");
}

#[test]
fn test_move_annotation_b1() {
    run("Move type annotation", "<T extends @Nullable test.File> T b1() { return null; }", "<T extends test.@Nullable File> T b1() { return null; }");
}

#[test]
fn test_move_annotation_b2() {
    run("Move type annotation", "<T extends @org.eclipse.jdt.annotation.Nullable test.File> T b2() { return null; }", "<T extends test.@org.eclipse.jdt.annotation.Nullable File> T b2() { return null; }");
}

#[test]
fn test_move_annotation_b3() {
    run("Move type annotation", "<T extends @org.eclipse.jdt.annotation.Nullable test.@X File> T b3() { return null; }", "<T extends test.@X @org.eclipse.jdt.annotation.Nullable File> T b3() { return null; }");
}

#[test]
fn test_move_annotation_c1() {
    run("Move type annotation", "Object c1() { return (@Nullable test.File) null; }", "Object c1() { return (test.@Nullable File) null; }");
}

#[test]
fn test_move_annotation_f1() {
    run("Move type annotation", "@Nullable test.File f1a, f1b;", "test.@Nullable File f1a, f1b;");
}

#[test]
fn test_normal_annotation_p4() {
    run("Move type annotation", "void p4(@N(v1 = {100,101}, v2 = \"someString\") test.Generic<?> @Y [] @X [] arg) {}", "void p4(test.Generic<?> @Y @N(v1 = {100,101}, v2 = \"someString\") [] @X [] arg) {}");
}

#[test]
fn test_normal_annotation_p4a() {
    run("Move type annotation", "void p4(@N(v1 = {100, 101}, v2 = \"someString\") test.Generic<?> @Y [] @X [] arg) {}", "void p4(test.Generic<?> @Y @N(v1 = {100, 101}, v2 = \"someString\") [] @X [] arg) {}");
}

#[test]
fn test_move_normal_annotation_l1() {
    run("Move type annotation", "void l1() { @N(v1 = 100, v2 = \"someString\") test.@X File var1, var2;}", "void l1() { test.@X @N(v1 = 100, v2 = \"someString\") File var1, var2;}");
}

#[test]
fn test_move_single_value_annotation_b2() {
    run("Move type annotation", "<T extends @S(1) test.File> T b2() { return null; }", "<T extends test.@S(1) File> T b2() { return null; }");
}

#[test]
fn test_move_single_value_annotation_f1() {
    run("Move type annotation", "@S({1,2}) test.File f1a, f1b;", "test.@S({1,2}) File f1a, f1b;");
}

#[test]
fn test_move_single_value_annotation_f1a() {
    run("Move type annotation", "@S({1,2}) test/*here*/.File f1a, f1b;", "test/*here*/.@S({1,2}) File f1a, f1b;");
}

#[test]
fn test_move_annotation_on_byte_array() {
    run("Move type annotation", "@Old @Nullable byte [] m12() { return null; }", "@Old byte @Nullable [] m12() { return null; }");
}

#[test]
fn test_move_annotation_on_byte_multi_dim_array() {
    run("Move type annotation", "@Old @Nullable byte [][] m12() { return null; }", "@Old byte @Nullable [][] m12() { return null; }");
}

#[test]
fn test_move_annotation_on_byte_array_suffix_syntax() {
    run("Move type annotation", "@Old @Nullable byte m12()[] { return null; }", "@Old byte m12() @Nullable [] { return null; }");
}

#[test]
fn test_move_annotation_on_byte_array_mixed_syntax() {
    run("Move type annotation", "@Old @Nullable byte [] m12()[][] { return null; }", "@Old byte [] m12() @Nullable [][] { return null; }");
}

#[test]
fn test_remove_annotation_on_byte_no_array() {
    run("Remove type annotation", "@Old @Nullable byte m12() { return 0; }", "@Old byte m12() { return 0; }");
}
