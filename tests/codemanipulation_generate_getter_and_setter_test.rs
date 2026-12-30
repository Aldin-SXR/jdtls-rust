//! All sixteen upstream GenerateGetterAndSetterTest methods. The upstream tests
//! call `GenerateGetterSetterOperation` directly; here the same behaviour is
//! exercised through its LSP surface: `java/resolveUnimplementedAccessors`
//! (kind BOTH, i.e. every field that still lacks an accessor, which is what
//! `createTextEdit(AccessorKind.BOTH, null)` generates for) followed by
//! `java/generateAccessors`. The code templates and formatter options are those
//! of AbstractSourceTestCase.initCodeTemplates. `compareSource` compares line by
//! line, so line delimiters are not significant.
mod common;
use common::jdtls::{apply_edits, fixtures_dir, test_default_options, Workspace};
use common::quickfix::{get_range, get_range_len};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

fn setup(generate_comments: bool) -> (Workspace, PathBuf) {
    let mut ws = Workspace::new();
    // `runOperation` passes no insert element: "insert to the last by default".
    ws.settings = json!({
        "java.codeGeneration.generateComments": generate_comments,
        "java.codeGeneration.insertionLocation": "lastMember"
    });
    let mut options = test_default_options();
    for key in [
        "org.eclipse.jdt.core.compiler.source",
        "org.eclipse.jdt.core.compiler.compliance",
        "org.eclipse.jdt.core.compiler.codegen.targetPlatform",
    ] {
        options.insert(key.into(), "21".into());
    }
    for (key, value) in [
        ("tabulation.char", "tab"),
        ("tabulation.size", "4"),
        ("lineSplit", "999"),
        ("blank_lines_before_field", "1"),
        ("blank_lines_before_method", "1"),
    ] {
        options.insert(
            format!("org.eclipse.jdt.core.formatter.{key}"),
            value.into(),
        );
    }
    let root = ws.new_empty_project(&options);
    std::fs::create_dir_all(root.join("lib")).unwrap();
    std::fs::copy(
        fixtures_dir().join("fakejdk/21/rtstubs.jar"),
        root.join("lib/rtstubs.jar"),
    )
    .unwrap();
    std::fs::write(root.join(".classpath"), r#"<classpath><classpathentry kind="src" path="src"/><classpathentry kind="lib" path="lib/rtstubs.jar"/><classpathentry kind="output" path="bin"/></classpath>"#).unwrap();
    install_templates(&root);
    (ws, root)
}

/// StubUtility.setCodeTemplate for the getter/setter comment and body templates.
fn install_templates(root: &Path) {
    let templates = [
        (
            "gettercomment",
            "gettercomment_context",
            "/**\r\n * @return Returns the ${bare_field_name}.\r\n */",
        ),
        (
            "settercomment",
            "settercomment_context",
            "/**\r\n * @param ${param} The ${bare_field_name} to set.\r\n */",
        ),
        ("getterbody", "getterbody_context", "return ${field};"),
        ("setterbody", "setterbody_context", "${field} = ${param};"),
    ];
    let mut xml = String::from("<templates>");
    for (id, context, pattern) in templates {
        xml.push_str(&format!("<template id=\"org.eclipse.jdt.ui.text.codetemplates.{id}\" name=\"{id}\" description=\"{id}\" context=\"{context}\" enabled=\"true\" deleted=\"false\" autoinsert=\"true\">{pattern}</template>"));
    }
    xml.push_str("</templates>");
    std::fs::write(
        root.join(".settings/org.eclipse.jdt.ls.core.prefs"),
        format!(
            "eclipse.preferences.version=1\norg.eclipse.jdt.ui.text.custom_code_templates={}\n",
            xml.replace('\r', "\\r").replace('\n', "\\n")
        ),
    )
    .unwrap();
}

fn params(uri: &str, selection: Value) -> Value {
    json!({"textDocument": {"uri": uri}, "range": selection, "context": {"diagnostics": []}})
}

/// `fCuA.createType("public class A {\n}\n")` followed by the `createField`
/// calls of the test, as the compilation unit text JDT produces.
fn class_a(members: &str) -> String {
    format!("package p;\r\n\r\npublic class A {{\r\n\r\n{members}}}\r\n")
}

/// `fPackageP.createCompilationUnit("<name>.java", ...)`.
fn create_p(ws: &mut Workspace, root: &Path, name: &str, source: &str) -> String {
    ws.create_cu(root, "src", "p", &format!("{name}.java"), source)
}

/// `createNewType("q.Other")`.
fn create_other(ws: &mut Workspace, root: &Path) {
    ws.create_cu(
        root,
        "src",
        "q",
        "Other.java",
        "package q;\r\n\r\npublic class Other {\r\n}\r\n",
    );
}

/// `runOperation`: the edit generated for BOTH accessors of all fields of the
/// type selected by `selection`, or None when there is nothing to apply.
fn run_operation(
    ws: &mut Workspace,
    uri: &str,
    resolve_selection: Value,
    cursor: Value,
) -> Option<Value> {
    ws.open(uri);
    ws.request("java/buildWorkspace", json!(false));
    let mut p = params(uri, resolve_selection);
    p["kind"] = json!("BOTH");
    let accessors = ws.request("java/resolveUnimplementedAccessors", p);
    let edit = ws.request(
        "java/generateAccessors",
        json!({"context": params(uri, cursor), "accessors": accessors}),
    );
    (!edit.is_null()).then_some(edit)
}

/// `runAndApplyOperation` for the type selected by `selection`; returns the
/// whole resulting source.
fn run_and_apply(
    ws: &mut Workspace,
    uri: &str,
    source: &str,
    selection: Value,
    cursor: Value,
) -> String {
    let edit = run_operation(ws, uri, selection, cursor).expect("accessor edit");
    apply_edits(
        source,
        edit["changes"][uri].as_array().expect("accessor edit"),
    )
}

/// `IType.getSource()`: the declaration starting at `header`.
fn type_source<'a>(text: &'a str, header: &str) -> &'a str {
    let start = text.find(header).unwrap();
    &text[start..=text.rfind('}').unwrap()]
}

/// `compareSource`: line by line.
fn compare_source(expected: &str, actual: &str) {
    assert_eq!(
        expected.lines().collect::<Vec<_>>(),
        actual.lines().collect::<Vec<_>>(),
        "Content is:\n{actual}"
    );
}

/// Run on a top level type named by `header` (e.g. "class A") and compare its
/// source with `expected`.
fn check_type(
    ws: &mut Workspace,
    uri: &str,
    source: &str,
    class_header: &str,
    expected: &str,
) {
    let selection = get_range(source, class_header);
    let actual = run_and_apply(ws, uri, source, selection.clone(), selection);
    compare_source(
        expected,
        type_source(&actual, &format!("public {class_header}")),
    );
}

/// Tests normal getter/setter generation for one field.
#[test]
fn test0() {
    let (mut ws, root) = setup(true);
    let source = class_a("\tString field1;\r\n");
    let uri = create_p(&mut ws, &root, "A", &source);

    /* @formatter:off */
    let expected = "public class A {\r\n".to_owned() +
        "\r\n" +
        "	String field1;\r\n" +
        "\r\n" +
        "	/**\r\n" +
        "	 * @return Returns the field1.\r\n" +
        "	 */\r\n" +
        "	public String getField1() {\r\n" +
        "		return field1;\r\n" +
        "	}\r\n" +
        "\r\n" +
        "	/**\r\n" +
        "	 * @param field1 The field1 to set.\r\n" +
        "	 */\r\n" +
        "	public void setField1(String field1) {\r\n" +
        "		this.field1 = field1;\r\n" +
        "	}\r\n" +
        "}";
    /* @formatter:on */

    check_type(&mut ws, &uri, &source, "class A", &expected);
}

/// Tests normal getter/setter generation for one field.
#[test]
fn test_done_with_smart_is() {
    let (mut ws, root) = setup(true);
    let source = class_a("\tboolean done;\r\n");
    let uri = create_p(&mut ws, &root, "A", &source);

    /* @formatter:off */
    let expected = "public class A {\r\n".to_owned() +
        "\r\n" +
        "	boolean done;\r\n" +
        "\r\n" +
        "	/**\r\n" +
        "	 * @return Returns the done.\r\n" +
        "	 */\r\n" +
        "	public boolean isDone() {\r\n" +
        "		return done;\r\n" +
        "	}\r\n" +
        "\r\n" +
        "	/**\r\n" +
        "	 * @param done The done to set.\r\n" +
        "	 */\r\n" +
        "	public void setDone(boolean done) {\r\n" +
        "		this.done = done;\r\n" +
        "	}\r\n" +
        "}";
    /* @formatter:on */

    check_type(&mut ws, &uri, &source, "class A", &expected);
}

/// Tests normal getter/setter generation for one field.
#[test]
fn test_is_done_with_smart_is() {
    let (mut ws, root) = setup(true);
    let source = class_a("\tboolean isDone;\r\n");
    let uri = create_p(&mut ws, &root, "A", &source);

    /* @formatter:off */
    let expected = "public class A {\r\n".to_owned() +
        "\r\n" +
        "	boolean isDone;\r\n" +
        "\r\n" +
        "	/**\r\n" +
        "	 * @return Returns the isDone.\r\n" +
        "	 */\r\n" +
        "	public boolean isDone() {\r\n" +
        "		return isDone;\r\n" +
        "	}\r\n" +
        "\r\n" +
        "	/**\r\n" +
        "	 * @param isDone The isDone to set.\r\n" +
        "	 */\r\n" +
        "	public void setDone(boolean isDone) {\r\n" +
        "		this.isDone = isDone;\r\n" +
        "	}\r\n" +
        "}";
    /* @formatter:on */

    check_type(&mut ws, &uri, &source, "class A", &expected);
}

/// No setter for final fields (if skipped by user, as per parameter)
#[test]
fn test1() {
    let (mut ws, root) = setup(true);
    let source = class_a("\tfinal String field1 = null;\r\n");
    let uri = create_p(&mut ws, &root, "A", &source);

    /* @formatter:off */
    let expected = "public class A {\r\n".to_owned() +
        "\r\n" +
        "	final String field1 = null;\r\n" +
        "\r\n" +
        "	/**\r\n" +
        "	 * @return Returns the field1.\r\n" +
        "	 */\r\n" +
        "	public String getField1() {\r\n" +
        "		return field1;\r\n" +
        "	}\r\n" +
        "}";
    /* @formatter:on */

    check_type(&mut ws, &uri, &source, "class A", &expected);
}

/// Tests if full-qualified field declaration type is also full-qualified in
/// setter parameter.
#[test]
fn test2() {
    let (mut ws, root) = setup(true);
    create_other(&mut ws, &root);
    let source = class_a("\tq.Other field1;\r\n");
    let uri = create_p(&mut ws, &root, "A", &source);

    /* @formatter:off */
    let expected = "public class A {\r\n".to_owned() +
        "\r\n" +
        "	q.Other field1;\r\n" +
        "\r\n" +
        "	/**\r\n" +
        "	 * @return Returns the field1.\r\n" +
        "	 */\r\n" +
        "	public q.Other getField1() {\r\n" +
        "		return field1;\r\n" +
        "	}\r\n" +
        "\r\n" +
        "	/**\r\n" +
        "	 * @param field1 The field1 to set.\r\n" +
        "	 */\r\n" +
        "	public void setField1(q.Other field1) {\r\n" +
        "		this.field1 = field1;\r\n" +
        "	}\r\n" +
        "}";
    /* @formatter:on */

    check_type(&mut ws, &uri, &source, "class A", &expected);
}

/// Test parameterized types in field declarations
#[test]
fn test3() {
    let (mut ws, root) = setup(true);
    /* @formatter:off */
    let source = "package p;\r\n".to_owned() +
        "\r\n" +
        "import java.util.HashMap;\r\n" +
        "import java.util.Map;\r\n" +
        "\r\n" +
        "public class B {\r\n" +
        "\r\n" +
        "	Map<String,String> a = new HashMap<String,String>();\r\n" +
        "}\r\n";
    /* @formatter:on */
    let uri = create_p(&mut ws, &root, "B", &source);

    /* @formatter:off */
    let expected = "public class B {\r\n".to_owned() +
        "\r\n" +
        "	Map<String,String> a = new HashMap<String,String>();\r\n" +
        "\r\n" +
        "	/**\r\n" +
        "	 * @return Returns the a.\r\n" +
        "	 */\r\n" +
        "	public Map<String, String> getA() {\r\n" +
        "		return a;\r\n" +
        "	}\r\n" +
        "\r\n" +
        "	/**\r\n" +
        "	 * @param a The a to set.\r\n" +
        "	 */\r\n" +
        "	public void setA(Map<String, String> a) {\r\n" +
        "		this.a = a;\r\n" +
        "	}\r\n" +
        "}";
    /* @formatter:on */

    check_type(&mut ws, &uri, &source, "class B", &expected);
}

/// Tests enum typed fields
#[test]
fn test4() {
    let (mut ws, root) = setup(true);
    // createType("private enum ENUM { C,D,E };") then createField("private ENUM
    // someEnum;", theEnum): the field is inserted before the enum.
    let source = class_a("\tprivate ENUM someEnum;\r\n\r\n\tprivate enum ENUM { C,D,E };\r\n");
    let uri = create_p(&mut ws, &root, "A", &source);

    /* @formatter:off */
    let expected = "public class A {\r\n".to_owned() +
        "\r\n" +
        "	private ENUM someEnum;\r\n" +
        "\r\n" +
        "	private enum ENUM { C,D,E }\r\n" +
        "\r\n" +
        "	/**\r\n" +
        "	 * @return Returns the someEnum.\r\n" +
        "	 */\r\n" +
        "	public ENUM getSomeEnum() {\r\n" +
        "		return someEnum;\r\n" +
        "	}\r\n" +
        "\r\n" +
        "	/**\r\n" +
        "	 * @param someEnum The someEnum to set.\r\n" +
        "	 */\r\n" +
        "	public void setSomeEnum(ENUM someEnum) {\r\n" +
        "		this.someEnum = someEnum;\r\n" +
        "	};\r\n" +
        "}";
    /* @formatter:on */

    check_type(&mut ws, &uri, &source, "class A", &expected);
}

/// Test generation for more than one field
#[test]
fn test5() {
    let (mut ws, root) = setup(true);
    create_other(&mut ws, &root);
    /* @formatter:off */
    let source = "package p;\r\n".to_owned() +
        "\r\n" +
        "import q.Other;\r\n" +
        "\r\n" +
        "public class B {\r\n" +
        "\r\n" +
        "	private String a;\r\n" +
        "	private String b;\r\n" +
        "	protected Other c;\r\n" +
        "	public String d;\r\n" +
        "}";
    /* @formatter:on */
    let uri = create_p(&mut ws, &root, "B", &source);

    /* @formatter:off */
    let expected = "public class B {\r\n".to_owned() +
        "\r\n" +
        "	private String a;\r\n" +
        "	private String b;\r\n" +
        "	protected Other c;\r\n" +
        "	public String d;\r\n" +
        "	/**\r\n" +
        "	 * @return Returns the a.\r\n" +
        "	 */\r\n" +
        "	public String getA() {\r\n" +
        "		return a;\r\n" +
        "	}\r\n" +
        "	/**\r\n" +
        "	 * @param a The a to set.\r\n" +
        "	 */\r\n" +
        "	public void setA(String a) {\r\n" +
        "		this.a = a;\r\n" +
        "	}\r\n" +
        "	/**\r\n" +
        "	 * @return Returns the b.\r\n" +
        "	 */\r\n" +
        "	public String getB() {\r\n" +
        "		return b;\r\n" +
        "	}\r\n" +
        "	/**\r\n" +
        "	 * @param b The b to set.\r\n" +
        "	 */\r\n" +
        "	public void setB(String b) {\r\n" +
        "		this.b = b;\r\n" +
        "	}\r\n" +
        "	/**\r\n" +
        "	 * @return Returns the c.\r\n" +
        "	 */\r\n" +
        "	public Other getC() {\r\n" +
        "		return c;\r\n" +
        "	}\r\n" +
        "	/**\r\n" +
        "	 * @param c The c to set.\r\n" +
        "	 */\r\n" +
        "	public void setC(Other c) {\r\n" +
        "		this.c = c;\r\n" +
        "	}\r\n" +
        "	/**\r\n" +
        "	 * @return Returns the d.\r\n" +
        "	 */\r\n" +
        "	public String getD() {\r\n" +
        "		return d;\r\n" +
        "	}\r\n" +
        "	/**\r\n" +
        "	 * @param d The d to set.\r\n" +
        "	 */\r\n" +
        "	public void setD(String d) {\r\n" +
        "		this.d = d;\r\n" +
        "	}\r\n" +
        "}";
    /* @formatter:on */

    check_type(&mut ws, &uri, &source, "class B", &expected);
}

/// Test getter/setter generation in anonymous type
#[test]
fn test7() {
    let (mut ws, root) = setup(true);
    /* @formatter:off */
    let source = "package p;\r\n".to_owned() +
        "\r\n" +
        "public class B {\r\n" +
        "\r\n" +
        "	{\r\n" +
        "		B someAnon = new B() {\r\n" +
        "			\r\n" +
        "			A innerfield;\r\n" +
        "			\r\n" +
        "		};\r\n" +
        "	}\r\n" +
        "}";
    /* @formatter:on */
    let uri = create_p(&mut ws, &root, "B", &source);

    // `b.getElementAt(60)`: offset 60 is the `{` of the anonymous type body.
    let anon = get_range_len(&source, "{\r\n\t\t\t\r\n\t\t\tA innerfield", 1);

    /* @formatter:off */
    let expected = "public class B {\r\n".to_owned() +
        "\r\n" +
        "	{\r\n" +
        "		B someAnon = new B() {\r\n" +
        "			\r\n" +
        "			A innerfield;\r\n" +
        "\r\n" +
        "			/**\r\n" +
        "			 * @return Returns the innerfield.\r\n" +
        "			 */\r\n" +
        "			public A getInnerfield() {\r\n" +
        "				return innerfield;\r\n" +
        "			}\r\n" +
        "\r\n" +
        "			/**\r\n" +
        "			 * @param innerfield The innerfield to set.\r\n" +
        "			 */\r\n" +
        "			public void setInnerfield(A innerfield) {\r\n" +
        "				this.innerfield = innerfield;\r\n" +
        "			}\r\n" +
        "			\r\n" +
        "		};\r\n" +
        "	}\r\n" +
        "}";
    /* @formatter:on */
    let actual = run_and_apply(&mut ws, &uri, &source, anon.clone(), anon);
    compare_source(&expected, type_source(&actual, "public class B"));
}

/// Verify existing getters are not overwritten, and setters are created
#[test]
fn test9() {
    let (mut ws, root) = setup(true);
    /* @formatter:off */
    let source = "package p;\r\n".to_owned() +
        "\r\n" +
        "public class B {\r\n" +
        "\r\n" +
        "	private Object o;\r\n" +
        "\r\n" +
        "	/**\r\n" +
        "	 * @return Returns the o.\r\n" +
        "	 */\r\n" +
        "	synchronized Object getO() {\r\n" +
        "		return o;\r\n" +
        "	}\r\n" +
        "}";
    /* @formatter:on */
    let uri = create_p(&mut ws, &root, "B", &source);

    /* @formatter:off */
    let expected = "public class B {\r\n".to_owned() +
        "\r\n" +
        "	private Object o;\r\n" +
        "\r\n" +
        "	/**\r\n" +
        "	 * @return Returns the o.\r\n" +
        "	 */\r\n" +
        "	synchronized Object getO() {\r\n" +
        "		return o;\r\n" +
        "	}\r\n" +
        "\r\n" +
        "	/**\r\n" +
        "	 * @param o The o to set.\r\n" +
        "	 */\r\n" +
        "	public void setO(Object o) {\r\n" +
        "		this.o = o;\r\n" +
        "	}\r\n" +
        "}";
    /* @formatter:on */

    check_type(&mut ws, &uri, &source, "class B", &expected);
}

/// Verify existing setters are not overwritten, and getters are created
#[test]
fn test10() {
    let (mut ws, root) = setup(true);
    /* @formatter:off */
    let source = "package p;\r\n".to_owned() +
        "\r\n" +
        "public class B {\r\n" +
        "\r\n" +
        "	private Object o;\r\n" +
        "\r\n" +
        "	/**\r\n" +
        "	 * @param o The o to set.\r\n" +
        "	 */\r\n" +
        "	synchronized void setO(Object o) {\r\n" +
        "		this.o = o;\r\n" +
        "	}\r\n" +
        "}";
    /* @formatter:on */
    let uri = create_p(&mut ws, &root, "B", &source);

    /* @formatter:off */
    let expected = "public class B {\r\n".to_owned() +
        "\r\n" +
        "	private Object o;\r\n" +
        "\r\n" +
        "	/**\r\n" +
        "	 * @param o The o to set.\r\n" +
        "	 */\r\n" +
        "	synchronized void setO(Object o) {\r\n" +
        "		this.o = o;\r\n" +
        "	}\r\n" +
        "\r\n" +
        "	/**\r\n" +
        "	 * @return Returns the o.\r\n" +
        "	 */\r\n" +
        "	public Object getO() {\r\n" +
        "		return o;\r\n" +
        "	}\r\n" +
        "}";
    /* @formatter:on */

    check_type(&mut ws, &uri, &source, "class B", &expected);
}

#[test]
fn test_no_generator_for_interface() {
    let (mut ws, root) = setup(true);
    /* @formatter:off */
    let source = "package p;\r\n".to_owned() +
        "\r\n" +
        "public interface C {\r\n" +
        "\r\n" +
        "	Object o;\r\n" +
        "\r\n" +
        "}";
    /* @formatter:on */
    let uri = create_p(&mut ws, &root, "C", &source);
    let selection = get_range(&source, "interface C");
    // assertNull(runOperation(classC)): no edit at all.
    assert!(run_operation(&mut ws, &uri, selection.clone(), selection).is_none());
}

#[test]
fn test_generator_for_static() {
    let (mut ws, root) = setup(true);
    let source = class_a("\tstatic String field1;\r\n");
    let uri = create_p(&mut ws, &root, "A", &source);

    /* @formatter:off */
    let expected = "public class A {\r\n".to_owned() +
        "\r\n" +
        "	static String field1;\r\n" +
        "\r\n" +
        "	/**\r\n" +
        "	 * @return Returns the field1.\r\n" +
        "	 */\r\n" +
        "	public static String getField1() {\r\n" +
        "		return field1;\r\n" +
        "	}\r\n" +
        "\r\n" +
        "	/**\r\n" +
        "	 * @param field1 The field1 to set.\r\n" +
        "	 */\r\n" +
        "	public static void setField1(String field1) {\r\n" +
        "		A.field1 = field1;\r\n" +
        "	}\r\n" +
        "}";
    /* @formatter:on */

    check_type(&mut ws, &uri, &source, "class A", &expected);
}

#[test]
fn test_without_generating_comments() {
    let (mut ws, root) = setup(false);
    let source = class_a("\tString field1;\r\n");
    let uri = create_p(&mut ws, &root, "A", &source);

    /* @formatter:off */
    let expected = "public class A {\r\n".to_owned() +
        "\r\n" +
        "	String field1;\r\n" +
        "\r\n" +
        "	public String getField1() {\r\n" +
        "		return field1;\r\n" +
        "	}\r\n" +
        "\r\n" +
        "	public void setField1(String field1) {\r\n" +
        "		this.field1 = field1;\r\n" +
        "	}\r\n" +
        "}";
    /* @formatter:on */

    check_type(&mut ws, &uri, &source, "class A", &expected);
}

#[test]
fn test_generate_after_cursor_position() {
    let (mut ws, root) = setup(true);
    ws.settings["java.codeGeneration.insertionLocation"] = json!("afterCursor");
    //@formatter:off
    let source = "package p;\r\n".to_owned() +
        "\r\n" +
        "public class B {\r\n" +
        "	final String field1 = null;/*|*/\r\n" +
        "	public B() {\r\n" +
        "	}\r\n" +
        "}";
    //@formatter:on
    let uri = create_p(&mut ws, &root, "B", &source);
    let cursor = get_range(&source, "/*|*/");
    let actual = run_and_apply(&mut ws, &uri, &source, get_range(&source, "class B"), cursor);

    /* @formatter:off */
    let expected = "package p;\r\n".to_owned() +
        "\r\n" +
        "public class B {\r\n" +
        "	final String field1 = null;/*|*/\r\n" +
        "	/**\r\n" +
        "	 * @return Returns the field1.\r\n" +
        "	 */\r\n" +
        "	public String getField1() {\r\n" +
        "		return field1;\r\n" +
        "	}\r\n" +
        "	public B() {\r\n" +
        "	}\r\n" +
        "}";
    /* @formatter:on */

    compare_source(&expected, &actual);
}

#[test]
fn test_generate_before_cursor_position() {
    let (mut ws, root) = setup(true);
    ws.settings["java.codeGeneration.insertionLocation"] = json!("beforeCursor");
    //@formatter:off
    let source = "package p;\r\n".to_owned() +
        "\r\n" +
        "public class B {\r\n" +
        "	final String field1 = null;/*|*/\r\n" +
        "	public B() {\r\n" +
        "	}\r\n" +
        "}";
    //@formatter:on
    let uri = create_p(&mut ws, &root, "B", &source);
    let cursor = get_range(&source, "/*|*/");
    let actual = run_and_apply(&mut ws, &uri, &source, get_range(&source, "class B"), cursor);

    /* @formatter:off */
    let expected = "package p;\r\n".to_owned() +
        "\r\n" +
        "public class B {\r\n" +
        "	/**\r\n" +
        "	 * @return Returns the field1.\r\n" +
        "	 */\r\n" +
        "	public String getField1() {\r\n" +
        "		return field1;\r\n" +
        "	}\r\n" +
        "	final String field1 = null;/*|*/\r\n" +
        "	public B() {\r\n" +
        "	}\r\n" +
        "}";
    /* @formatter:on */

    compare_source(&expected, &actual);
}

#[test]
fn test_record_components_generate_getter_only() {
    let (mut ws, root) = setup(true);
    let mut options = test_default_options();
    for key in ["source", "compliance", "codegen.targetPlatform"] {
        options.insert(format!("org.eclipse.jdt.core.compiler.{key}"), "17".to_owned());
    }
    options.insert("org.eclipse.jdt.core.formatter.tabulation.char".to_owned(), "tab".to_owned());
    ws.set_project_options(&root, &options);
    let source = "package p;\r\n\r\npublic record R(String name) {\r\n}";
    let uri = create_p(&mut ws, &root, "R", source);
    let range = get_range(source, "record R");
    let actual = run_and_apply(&mut ws, &uri, source, range.clone(), range);
    let expected = "package p;\r\n\r\npublic record R(String name) {\r\n\r\n\t/**\r\n\t * @return Returns the name.\r\n\t */\r\n\tpublic String name() {\r\n\t\treturn name;\r\n\t}\r\n}";
    compare_source(expected, &actual);
}
