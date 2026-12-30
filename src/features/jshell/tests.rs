use super::documents::{Document, Manager};
use super::snippets::*;
use super::*;
use tower_lsp::lsp_types::{Range, TextDocumentContentChangeEvent};

fn change(range: Option<Range>, text: &str) -> Vec<TextDocumentContentChangeEvent> {
    vec![TextDocumentContentChangeEvent { range, range_length: None, text: text.into() }]
}

fn range(a: u32, b: u32, c: u32, d: u32) -> Range {
    Range::new(Position::new(a, b), Position::new(c, d))
}

mod jsh_snippet_splitter_test {
    use super::*;

    /// The texts of the chunks, which must cover the source without gaps.
    fn texts(source: &str) -> Vec<&str> {
        let mut expected = 0;
        let chunks = split(source);
        for &(start, end) in &chunks {
            assert_eq!(expected, start);
            expected = end;
        }
        assert_eq!(source.len(), expected);
        chunks.into_iter().map(|(start, end)| &source[start..end]).collect()
    }

    #[test]
    fn test_empty_source_yields_one_empty_chunk() {
        assert_eq!(vec![(0, 0)], split(""));
    }

    #[test]
    fn test_single_statement_is_one_chunk() {
        assert_eq!(vec!["int x = 1;"], texts("int x = 1;"));
    }

    #[test]
    fn test_multiple_statements_split_at_top_level_semicolons() {
        assert_eq!(vec!["int x = 1;", "int y = 2;"], texts("int x = 1;int y = 2;"));
    }

    #[test]
    fn test_import_and_statement_are_separate_chunks() {
        assert_eq!(vec!["import java.util.List;", "\nList<String> l = List.of();"], texts("import java.util.List;\nList<String> l = List.of();"));
    }

    #[test]
    fn test_method_declaration_is_one_chunk_despite_internal_semicolons_and_braces() {
        let source = "void foo() { int x = 1; System.out.println(x); }";
        assert_eq!(vec![source], texts(source));
    }

    #[test]
    fn test_trailing_incomplete_statement_is_its_own_chunk() {
        assert_eq!(vec!["int x = 1;", "\nSystem.out."], texts("int x = 1;\nSystem.out."));
    }

    #[test]
    fn test_for_loop_semicolons_do_not_split_the_statement() {
        let source = "for (int i = 0; i < 10; i++) { System.out.println(i); }";
        assert_eq!(vec![source], texts(source));
    }

    #[test]
    fn test_array_initializer_brace_does_not_end_the_statement_early() {
        assert_eq!(vec!["int[] a = {1, 2, 3};", "\nint y = 4;"], texts("int[] a = {1, 2, 3};\nint y = 4;"));
    }

    #[test]
    fn test_lambda_with_block_body_inside_a_method_call_does_not_split_the_statement() {
        let source = "list.forEach(item -> { System.out.println(item); });";
        assert_eq!(vec![source], texts(source));
    }

    #[test]
    fn test_string_and_text_block_content_is_not_mistaken_for_structure() {
        assert_eq!(2, texts("String s = \"a;b{c\";\nString t = \"\"\"\n};\n\"\"\";").len());
    }

    #[test]
    fn test_realistic_mixed_content_splits_into_expected_chunk_count() {
        let chunks = texts(REALISTIC);
        assert_eq!(6, chunks.iter().filter(|c| !c.trim().is_empty()).count(), "{chunks:?}");
    }

    /// The scanner stops at malformed input: the rest is one chunk.
    #[test]
    fn malformed_input_ends_the_split() {
        assert_eq!(vec!["int x;", " String s = \"abc\nint y;"], texts("int x; String s = \"abc\nint y;"));
    }
}

const REALISTIC: &str = "import java.util.concurrent.atomic.AtomicInteger;\nimport java.util.List;\n\nString greeting = \"Hello\";\nList<String> items = List.of(\"a\", \"b\");\n\nvoid printSummary(String msg, List<String> list) {\n    System.out.println(msg);\n}\n\nprintSummary(greeting, items);\n";

mod jsh_snippet_classifier_test {
    use super::*;

    fn names(names: &[&str]) -> std::collections::HashSet<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn test_empty_is_statement() {
        assert_eq!(Kind::Statement, classify(""));
        assert_eq!(Kind::Statement, classify("   \n  "));
    }

    #[test]
    fn test_plain_import() {
        assert_eq!(Kind::Import, classify("import java.util.List;"));
    }

    #[test]
    fn test_static_import() {
        assert_eq!(Kind::Import, classify("import static java.util.Collections.emptyList;"));
    }

    #[test]
    fn test_import_preceded_by_a_line_comment_is_still_an_import() {
        assert_eq!(Kind::Import, classify("// note\nimport java.util.List;"));
    }

    #[test]
    fn test_import_preceded_by_a_block_comment_is_still_an_import() {
        assert_eq!(Kind::Import, classify("/* note */ import java.util.List;"));
    }

    #[test]
    fn test_identifier_starting_with_import_is_not_an_import() {
        assert_eq!(Kind::Declaration, classify("int importer = 1;"));
    }

    #[test]
    fn test_variable_declaration_is_a_declaration() {
        assert_eq!(Kind::Declaration, classify("String greeting = \"hi\";"));
    }

    #[test]
    fn test_var_typed_variable_is_a_statement_not_a_declaration() {
        assert_eq!(Kind::Statement, classify("var greeting = \"hi\";"));
    }

    #[test]
    fn test_bare_statement_is_a_statement() {
        assert_eq!(Kind::Statement, classify("System.out.println(\"hi\");"));
    }

    #[test]
    fn test_method_declaration_is_a_declaration() {
        assert_eq!(Kind::Declaration, classify("void foo() { System.out.println(1); }"));
    }

    #[test]
    fn test_class_declaration_is_a_declaration() {
        assert_eq!(Kind::Declaration, classify("class Foo { int x; }"));
    }

    #[test]
    fn test_if_statement_with_block_is_not_misclassified_as_a_declaration() {
        assert_eq!(Kind::Statement, classify("if (true) { System.out.println(1); }"));
    }

    #[test]
    fn test_for_statement_is_not_misclassified_as_a_declaration() {
        assert_eq!(Kind::Statement, classify("for (int i = 0; i < 1; i++) { }"));
    }

    #[test]
    fn test_incomplete_method_declaration_falls_back_to_statement() {
        assert_eq!(Kind::Statement, classify("void printSumm"));
    }

    #[test]
    fn test_parse_as_field_returns_null_for_non_field_chunks() {
        for chunk in ["System.out.println(1);", "void foo() { }", ""] {
            assert!(parse_as_field(chunk).is_none(), "{chunk}");
        }
    }

    #[test]
    fn test_parse_as_field_extracts_name_and_varness() {
        let plain = parse_as_field("int n = 2;").unwrap();
        assert_eq!((vec!["n".to_owned()], false), (plain.names, plain.is_var));
        let var = parse_as_field("var n = 2;").unwrap();
        assert_eq!((vec!["n".to_owned()], true), (var.names, var.is_var));
    }

    #[test]
    fn test_parse_as_field_extracts_multiple_fragment_names() {
        assert_eq!(vec!["a", "b"], parse_as_field("int a = 1, b = 2;").unwrap().names);
    }

    #[test]
    fn test_parse_as_field_extracts_final_modifier_and_is_not_splittable_when_final() {
        let info = parse_as_field("final int n = 2;").unwrap();
        assert!(info.is_final && !info.is_splittable());
    }

    fn assert_split(chunk: &str, declaration: &str, initializer: &str) {
        let info = parse_as_field(chunk).unwrap();
        let (start, end) = info.initializer.unwrap();
        assert_eq!((declaration, initializer), (chunk[..info.name_end.unwrap()].trim_start(), &chunk[start..end]));
        assert!(info.is_splittable());
    }

    #[test]
    fn test_parse_as_field_extracts_name_end_and_initializer_range_and_is_splittable() {
        assert!(!parse_as_field("int n = 2;").unwrap().is_final);
        assert_split("int n = 2;", "int n", "2");
    }

    #[test]
    fn test_parse_as_field_leaves_initializer_range_null_and_is_not_splittable_with_no_initializer() {
        let info = parse_as_field("int n;").unwrap();
        assert!(info.initializer.is_none() && !info.is_splittable());
    }

    #[test]
    fn test_parse_as_field_is_not_splittable_with_multiple_fragments() {
        assert!(!parse_as_field("int a = 1, b = 2;").unwrap().is_splittable());
    }

    #[test]
    fn test_parse_as_field_is_not_splittable_when_var_typed() {
        assert!(!parse_as_field("var n = 2;").unwrap().is_splittable());
    }

    #[test]
    fn test_parse_as_field_rebases_positions_past_leading_whitespace() {
        assert_split("  int n = 2;  ", "int n", "2");
    }

    #[test]
    fn test_parse_as_field_extends_name_end_past_c_style_array_dimensions() {
        assert_split("int values[] = new int[3];", "int values[]", "new int[3]");
    }

    #[test]
    fn test_references_any_identifier_finds_a_matching_token() {
        assert!(references_any_identifier("int m = n;", &names(&["n"])));
        assert!(!references_any_identifier("int m = 5;", &names(&["n"])));
    }

    #[test]
    fn test_references_any_identifier_does_not_match_a_substring_of_a_longer_identifier() {
        assert!(!references_any_identifier("int m = nn;", &names(&["n"])));
    }

    /// The grammar accepts these as class members, the compiler does not.
    #[test]
    fn statements_that_look_like_members_stay_statements() {
        for chunk in ["return x;", "throw x;", "assert x;", "else foo();", "new Foo() { }", "{ foo(); }", "foo() { }", ";", "} int x;"] {
            assert_eq!(Kind::Statement, classify(chunk), "{chunk}");
        }
        for chunk in ["@Deprecated int x;", "record P(int x) { }", "enum E { A }", "interface I { }", "<T> T id(T t) { return t; }", "java.util.List<? extends Number> l;"] {
            assert_eq!(Kind::Declaration, classify(chunk), "{chunk}");
        }
    }
}

mod jsh_snippet_wrapper_test {
    use super::*;

    fn wrap(source: &str) -> Wrapped {
        super::wrap(source, SCRATCHPAD_CLASS_NAME)
    }

    fn assert_round_trips(source: &str) {
        let result = wrap(source);
        for offset in 0..=source.len() {
            assert_eq!(Some(offset), result.to_original(result.to_synthetic(offset).unwrap()), "offset {offset}");
        }
    }

    /// Whether `text` is a member, i.e. between the class and the method declaration.
    fn is_member(result: &Wrapped, text: &str) -> bool {
        let at = result.source.find(text).unwrap_or_else(|| panic!("{text} is not in {}", result.source));
        at > result.source.find("public class").unwrap() && at < run(result)
    }

    fn run(result: &Wrapped) -> usize {
        result.source.find("__run__()").unwrap()
    }

    fn is_statement(result: &Wrapped, text: &str) -> bool {
        result.source.find(text).is_some_and(|at| at > run(result))
    }

    #[test]
    fn test_wrapped_source_contains_original_content_verbatim() {
        let source = "System.out.println(1);\nSystem.out.println(2);";
        assert!(wrap(source).source.contains(source));
    }

    #[test]
    fn test_wrapped_source_is_syntactically_plausible() {
        let result = wrap("int x = 1;");
        assert!(result.source.contains("public class __JdtLsJshScratchpad__"));
        assert!(result.source.contains("__run__()"));
        assert!(result.source.starts_with("import"));
    }

    #[test]
    fn test_offset_round_trips_for_every_position_in_original() {
        assert_round_trips("int x = 1;\nSystem.out.println(x);\n");
    }

    #[test]
    fn test_synthetic_offset_points_at_the_right_character() {
        let source = "int x = 1;\nSystem.out.println(x);";
        let result = wrap(source);
        assert!(result.source[result.to_synthetic(source.find("println").unwrap()).unwrap()..].starts_with("println"));
    }

    #[test]
    fn test_to_original_offset_returns_negative_one_inside_header() {
        assert_eq!(None, wrap("int x = 1;").to_original(0));
    }

    #[test]
    fn test_to_original_offset_returns_negative_one_inside_footer() {
        let result = wrap("int x = 1;");
        assert_eq!(None, result.to_original(result.source.len() - 1));
    }

    #[test]
    fn test_to_synthetic_offset_rejects_out_of_range_input() {
        // Offsets are unsigned here, so only the upper bound can be exceeded.
        assert_eq!(None, wrap("int x = 1;").to_synthetic("int x = 1;".len() + 1));
    }

    #[test]
    fn test_empty_snippet() {
        assert_round_trips("");
    }

    /// There is no null source here; an empty one is what upstream makes of it.
    #[test]
    fn test_null_snippet_treated_as_empty() {
        assert_round_trips(Default::default());
    }

    #[test]
    fn test_realistic_mixed_content_places_each_chunk_correctly_and_round_trips() {
        let result = wrap(REALISTIC);
        let class = result.source.find("public class").unwrap();
        for import in ["import java.util.concurrent.atomic.AtomicInteger;", "import java.util.List;"] {
            assert!(result.source.find(import).unwrap() < class);
        }
        assert!(is_member(&result, "void printSummary("));
        assert!(is_statement(&result, "printSummary(greeting, items);"));
        assert_round_trips(REALISTIC);
    }

    #[test]
    fn test_field_depending_on_a_var_is_split_not_fully_demoted() {
        let result = wrap("var n = 2;\nint m = n;\n");
        assert!(is_statement(&result, "var n = 2;"));
        assert!(is_member(&result, "int m;"));
        assert!(is_statement(&result, "m = n;"));
    }

    #[test]
    fn test_transitive_field_dependency_chain_is_split() {
        let result = wrap("var n = 2;\nint m = n;\nint p = m;\n");
        assert!(is_statement(&result, "var n = 2;"));
        assert!(is_member(&result, "int m;") && is_member(&result, "int p;"));
        assert!(is_statement(&result, "m = n;") && is_statement(&result, "p = m;"));
        assert!(result.source.find("m = n;") < result.source.find("p = m;"));
    }

    #[test]
    fn test_unrelated_field_is_still_promoted_despite_an_earlier_var() {
        let result = wrap("var n = 2;\nint unrelated = 5;\n");
        assert!(is_statement(&result, "var n = 2;"));
        assert!(is_member(&result, "int unrelated = 5;"));
    }

    #[test]
    fn test_final_field_depending_on_a_var_falls_back_to_full_demotion() {
        let result = wrap("var n = 2;\nfinal int m = n;\n");
        assert!(is_statement(&result, "var n = 2;") && is_statement(&result, "final int m = n;"));
        assert!(!result.source.contains("int m;"));
    }

    #[test]
    fn test_multi_fragment_field_depending_on_a_var_falls_back_to_full_demotion() {
        let result = wrap("var n = 2;\nint a = n, b = 3;\n");
        assert!(is_statement(&result, "var n = 2;") && is_statement(&result, "int a = n, b = 3;"));
    }

    #[test]
    fn test_split_field_offsets_still_round_trip() {
        assert_round_trips("var n = 2;\nint m = n;\nSystem.out.println(m);\n");
    }

    #[test]
    fn test_split_preserves_c_style_array_declaration_syntax() {
        let result = wrap("var n = 2;\nint values[] = new int[n];\n");
        assert!(is_member(&result, "int values[];"));
        assert!(is_statement(&result, "values = new int[n];"));
        assert!(!result.source.contains("values[] ="));
    }
}

mod jsh_document_manager_test {
    use super::*;
    use std::path::Path;

    const URI: &str = "file:///p/Scratch.jsh";

    fn folder() -> Option<&'static Path> {
        Some(Path::new("/p/src/main/java"))
    }

    fn open(text: &str) -> Manager {
        let mut manager = Manager::default();
        manager.did_open(URI, text.into(), folder());
        manager
    }

    fn document(manager: &Manager) -> &Document {
        manager.get(URI).expect("an open document")
    }

    /// Completion on the hidden document is covered by `jsh_jsh_completion_test`.
    #[test]
    fn test_open_change_close_lifecycle() {
        assert!(Manager::default().get(URI).is_none());
        let mut manager = open("int x = 1;");
        assert!(document(&manager).wrapped.source.contains("int x = 1;"));
        manager.did_change(URI, &change(None, "org.apache.commons.lang3.StringUtils.isBla"), folder());
        let source = &document(&manager).wrapped.source;
        assert!(source.contains("StringUtils.isBla") && !source.contains("int x = 1;"));
        let synthetic = document(&manager).synthetic.clone();
        assert_eq!(URI, manager.find_uri(&synthetic).unwrap().0);
        assert!(manager.did_close(URI).is_some());
        assert!(manager.get(URI).is_none() && manager.find_uri(&synthetic).is_none());
    }

    #[test]
    fn test_did_change_without_prior_did_open_establishes_the_document() {
        let mut manager = Manager::default();
        manager.did_change(URI, &change(None, "int x = 1;"), folder());
        assert!(document(&manager).wrapped.source.contains("int x = 1;"));
    }

    #[test]
    fn test_incremental_change_after_failed_open_recovers_the_original_content() {
        let mut manager = Manager::default();
        manager.did_open(URI, "abc".into(), None);
        assert!(manager.get(URI).is_none() && manager.is_known(URI));
        manager.did_change(URI, &change(Some(range(0, 0, 0, 0)), "x"), folder());
        assert!(document(&manager).wrapped.source.contains("xabc"));
    }

    #[test]
    fn test_duplicate_did_open_discards_the_previous_working_copy() {
        let mut manager = open("int x = 1;");
        let first = document(&manager).synthetic.clone();
        let replaced = manager.did_open(URI, "int y = 2;".into(), folder());
        assert_eq!(first, replaced.unwrap().synthetic);
        assert!(manager.find_uri(&first).is_none());
        assert!(document(&manager).wrapped.source.contains("int y = 2;"));
    }

    #[test]
    fn test_close_without_open_is_a_no_op() {
        let mut manager = Manager::default();
        assert!(manager.did_close("file:///never/opened.jsh").is_none());
        assert!(manager.get("file:///never/opened.jsh").is_none());
    }

    #[test]
    fn test_incremental_range_based_change_is_applied_like_a_real_java_file() {
        let mut manager = open("int x = 1;");
        manager.did_change(URI, &change(Some(range(0, 8, 0, 9)), "42"), folder());
        assert!(document(&manager).wrapped.source.contains("int x = 42;"));
    }

    #[test]
    fn test_synthetic_type_name_matches_file_name_with_multiple_open_documents() {
        let mut manager = open("int x = 1;");
        manager.did_open("file:///p/Second.jsh", "int y = 2;".into(), folder());
        let (first, second) = (document(&manager), manager.get("file:///p/Second.jsh").unwrap());
        assert_ne!(first.synthetic, second.synthetic);
        for document in [first, second] {
            assert!(document.synthetic.path().ends_with(&format!("/{}.java", document.class_name)));
            assert!(document.wrapped.source.contains(&format!("public class {} {{", document.class_name)));
        }
    }

    #[test]
    fn test_position_translation_across_multiple_lines() {
        let manager = open("System.out.println(1);\nSystem.out.println(2);\nSystem.out.println(3);\n");
        let original = Position::new(2, 8);
        assert_eq!(Some(Position::new(4, 8)), document(&manager).to_synthetic(original));
        assert_eq!(Some(original), document(&manager).to_original(Position::new(4, 8)));
    }

    #[test]
    fn test_to_original_range_across_multiple_lines() {
        let manager = open("System.out.println(1);\nSystem.out.println(2);\n");
        assert_eq!(Some(range(0, 4, 1, 4)), document(&manager).to_original_range(range(2, 4, 3, 4)));
    }

    #[test]
    fn test_to_original_position_returns_null_inside_generated_header() {
        assert_eq!(None, document(&open("int x = 1;")).to_original(Position::new(0, 0)));
    }

    #[test]
    fn test_to_synthetic_offset_returns_negative_one_for_out_of_range_position_rather_than_throwing() {
        let manager = open("int x = 1;");
        assert_eq!(None, document(&manager).to_synthetic(Position::new(5, 0)));
        assert_eq!(None, document(&manager).to_synthetic(Position::new(0, 1000)));
    }

    /// Positions count UTF-16 units and any line delimiter.
    #[test]
    fn positions_of_non_ascii_scripts() {
        let manager = open("foo(\"😀é\");\r\nbar(\"é\");");
        for position in [Position::new(0, 10), Position::new(1, 6)] {
            let document = document(&manager);
            assert_eq!(Some(position), document.to_original(document.to_synthetic(position).unwrap()));
        }
    }
}

mod jdt_utils_test {
    use super::*;

    #[test]
    fn test_is_jsh_file() {
        for (name, expected) in [("Scratch.jsh", true), ("file:///a/b/Scratch.jsh", true), ("Scratch.java", false), ("Scratch.jsh.java", false)] {
            assert_eq!(expected, is_jsh_file(name), "{name}");
        }
    }

    #[test]
    fn test_use_jsh_handling_respects_the_preference() {
        assert!(use_jsh_handling("Scratch.jsh", true));
        assert!(!use_jsh_handling("Scratch.java", true));
        assert!(!use_jsh_handling("Scratch.jsh", false));
    }
}
