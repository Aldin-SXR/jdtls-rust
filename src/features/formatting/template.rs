//! `FormatterManager.generateSettingsTemplate`: a starter file for `java.format.settings.url`.

use std::collections::BTreeMap;

use super::{options::combined_default_formatter_settings, versioner};

pub const DEFAULT_GENERATED_PROFILE_NAME: &str = "GeneratedProfile";

/// The options that are live in the generated file: id, description, and whether the description
/// ends with the default value.
const PROMOTED_SETTINGS: &[(&str, &str, bool)] = &[
    ("org.eclipse.jdt.core.formatter.lineSplit", "Specify the length of the page. Beyond this length, the formatter will try to split the code.", true),
    ("org.eclipse.jdt.core.formatter.comment.line_length", "Specify the line length for comments.", true),
    ("org.eclipse.jdt.core.formatter.join_wrapped_lines", "Specify whether the formatter can join wrapped lines or not.", true),
    ("org.eclipse.jdt.core.formatter.use_on_off_tags", "Use the disabling and enabling tags defined respectively by the disabling_tag and the enabling_tag options.", true),
    ("org.eclipse.jdt.core.formatter.disabling_tag", "Define the tag to put in a comment to disable the formatting.", true),
    ("org.eclipse.jdt.core.formatter.enabling_tag", "Define the tag to put in a comment to enable the formatting.", true),
    ("org.eclipse.jdt.core.formatter.comment.indent_parameter_description", "Control whether description of Javadoc parameters are indented.", true),
    ("org.eclipse.jdt.core.formatter.comment.indent_root_tags", "Control whether Javadoc root tags are indented.", true),
    ("org.eclipse.jdt.core.formatter.comment.align_tags_descriptions_grouped", "Control whether descriptions and names in Javadoc root tags should be aligned and grouped by tag type.", true),
    ("org.eclipse.jdt.core.formatter.comment.align_tags_names_descriptions", "Control whether names and descriptions in Javadoc root tags should be aligned.", true),
    ("org.eclipse.jdt.core.formatter.comment.clear_blank_lines_in_javadoc_comment", "Control whether blank lines are cleared inside Javadoc comments.", true),
    ("org.eclipse.jdt.core.formatter.blank_lines_between_import_groups", "Control blank lines between import groups.", true),
    ("org.eclipse.jdt.core.formatter.comment.format_line_comments", "Control whether single line comments are formatted.", true),
    ("org.eclipse.jdt.core.formatter.comment.format_block_comments", "Control whether multiple line comments are formatted.", true),
    ("org.eclipse.jdt.core.formatter.comment.format_javadoc_comments", "Control whether Javadoc comments are formatted.", true),
    ("org.eclipse.jdt.core.formatter.parentheses_positions_in_method_invocation", "Position parentheses in method invocations.", true),
    ("org.eclipse.jdt.core.formatter.keep_loop_body_block_on_one_line", "Control whether a loop body block should be kept on one line.", true),
    ("org.eclipse.jdt.core.formatter.keep_anonymous_type_declaration_on_one_line", "Control whether an anonymous type declaration should be kept on one line.", true),
    ("org.eclipse.jdt.core.formatter.keep_type_declaration_on_one_line", "Control whether a type declaration should be kept on one line.", true),
    ("org.eclipse.jdt.core.formatter.keep_method_body_on_one_line", "Control whether a method body should be kept on one line.", true),
    ("org.eclipse.jdt.core.formatter.insert_space_after_closing_angle_bracket_in_type_arguments", "Insert a space after the closing angle bracket in type arguments.", true),
    ("org.eclipse.jdt.core.formatter.insert_space_after_opening_brace_in_array_initializer", "Insert a space after the opening brace in an array initializer.", true),
    ("org.eclipse.jdt.core.formatter.insert_space_before_closing_brace_in_array_initializer", "Insert a space before the closing brace in an array initializer.", true),
    ("org.eclipse.jdt.core.formatter.brace_position_for_block", "Specify the position of a block's opening brace.", true),
    ("org.eclipse.jdt.core.formatter.alignment_for_enum_constants", "Specify the wrapping/alignment style for enum constants.", false),
    ("org.eclipse.jdt.core.formatter.alignment_for_parameters_in_method_declaration", "Specify the wrapping/alignment style for parameters in a method declaration.", false),
];

/// The profile file for `settings`; every option that is not promoted is commented out.
pub fn generate_settings_template(settings: &BTreeMap<String, String>, profile_name: Option<&str>) -> String {
    let name = profile_name.filter(|n| !n.trim().is_empty()).unwrap_or(DEFAULT_GENERATED_PROFILE_NAME);
    let version = versioner::CURRENT_VERSION;
    let defaults = combined_default_formatter_settings();
    let mut out = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\n<profiles version=\"{version}\">\n<profile kind=\"CodeFormatterProfile\" name=\"{}\" version=\"{version}\">\n\n",
        escape(name)
    );
    out.push_str("\t<!-- The settings below are the ones most commonly customized. Every other available setting appears\n");
    out.push_str("\t     further down, commented out with its current value - uncomment and edit any of them to override. -->\n\n");
    for (id, description, with_default) in PROMOTED_SETTINGS {
        let default = defaults.get(*id).filter(|_| *with_default).map(|d| format!(" Defaults to '{d}'.")).unwrap_or_default();
        let value = settings.get(*id).map(String::as_str).unwrap_or_default();
        out.push_str(&format!("\t<!-- {} -->\n", format!("{description}{default}").replace("--", "\u{2014}\u{2014}")));
        out.push_str(&format!("\t<setting id=\"{}\" value=\"{}\"/>\n\n", escape(id), escape(value)));
    }
    for (id, value) in settings.iter().filter(|(id, _)| !PROMOTED_SETTINGS.iter().any(|(p, _, _)| p == id)) {
        // A comment must not contain `--`.
        let hidden = |text: &str| escape(text).replace('-', "&#45;");
        out.push_str(&format!("\t<!-- <setting id=\"{}\" value=\"{}\"/> -->\n", hidden(id), hidden(value)));
    }
    out.push_str("\n</profile>\n</profiles>\n");
    out
}

fn escape(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Port of `org.eclipse.jdt.ls.core.internal.managers.FormatterManagerTest`.
#[cfg(test)]
mod formatter_manager_test {
    use super::super::options::read_settings_from_stream;
    use super::*;

    const LINE_SPLIT: &str = "org.eclipse.jdt.core.formatter.lineSplit";
    const BRACE_POSITION_FOR_BLOCK: &str = "org.eclipse.jdt.core.formatter.brace_position_for_block";
    const NON_PROMOTED: &str = "org.eclipse.jdt.core.formatter.indent_switchstatements_compare_to_switch";

    fn parse(xml: &str) -> BTreeMap<String, String> {
        read_settings_from_stream(xml, Some("MyProfile")).expect("readable profile")
    }

    fn settings(value: &str) -> BTreeMap<String, String> {
        BTreeMap::from([(LINE_SPLIT.to_owned(), "100".to_owned()), (NON_PROMOTED.to_owned(), value.to_owned())])
    }

    #[test]
    fn test_generated_template_round_trips_promoted_settings() {
        let mut settings = combined_default_formatter_settings();
        settings.insert(LINE_SPLIT.to_owned(), "77".to_owned());
        settings.insert(BRACE_POSITION_FOR_BLOCK.to_owned(), "next_line".to_owned());
        let parsed = parse(&generate_settings_template(&settings, Some("MyProfile")));
        assert_eq!("77", parsed[LINE_SPLIT]);
        assert_eq!("next_line", parsed[BRACE_POSITION_FOR_BLOCK]);
    }

    #[test]
    fn test_non_promoted_settings_are_commented_out_but_still_present_in_text() {
        let xml = generate_settings_template(&settings("true"), Some("MyProfile"));
        assert!(xml.contains(&format!("<!-- <setting id=\"{NON_PROMOTED}\"")));
        assert!(!parse(&xml).contains_key(NON_PROMOTED));
    }

    #[test]
    fn test_promoted_settings_have_descriptions() {
        let xml = generate_settings_template(&combined_default_formatter_settings(), Some("MyProfile"));
        let description = xml.find("Specify the length of the page.").expect("description");
        assert!(description < xml.find(&format!("id=\"{LINE_SPLIT}\"")).unwrap());
    }

    #[test]
    fn test_non_promoted_value_containing_double_hyphen_does_not_break_xml() {
        let xml = generate_settings_template(&settings("a--b"), Some("MyProfile"));
        assert!(!xml.contains("value=\"a--b\""));
        assert!(!parse(&xml).contains_key(NON_PROMOTED));
        let id = xml.find(&format!("id=\"{NON_PROMOTED}\"")).unwrap();
        let start = xml[..id].rfind("<!--").unwrap();
        let end = id + xml[id..].find("-->").unwrap() + 3;
        let line = xml[start..end].replace("<!-- ", "").replace(" -->", "").replace("&#45;", "-");
        assert_eq!("a--b", parse(&format!("{}{line}{}", &xml[..start], &xml[end..]))[NON_PROMOTED]);
    }

    #[test]
    fn test_default_profile_name_used_when_none_given() {
        let xml = generate_settings_template(&combined_default_formatter_settings(), None);
        assert!(xml.contains(&format!("name=\"{DEFAULT_GENERATED_PROFILE_NAME}\"")));
    }
}
