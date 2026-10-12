//! `Preferences.setResourceFilters` and `ProjectsManager.configureFilters`.
//! Resource filters match complete resource names and inherit down the tree;
//! they are separate from Ant-style project-import and classpath exclusions.

use onig::{MatchParam, Regex, RegexOptions, SearchOptions, Syntax, SyntaxOperator};
use std::path::Path;
use std::sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}};

pub const SETTING: &str = "java.project.resourceFilters";
pub const CREATED_BY_JAVA_LANGUAGE_SERVER: &str = "__CREATED_BY_JAVA_LANGUAGE_SERVER__";

#[derive(Debug, Clone, Default)]
pub struct ResourceFilters {
    patterns: Vec<String>,
    matcher: Option<Arc<Regex>>,
    project_filters: Vec<Arc<ProjectFilter>>,
    platform_errors: Arc<Mutex<Vec<String>>>,
}
impl PartialEq for ResourceFilters {
    fn eq(&self, other: &Self) -> bool {
        self.patterns == other.patterns && self.project_filters.iter().map(|filter| &filter.description).eq(other.project_filters.iter().map(|filter| &filter.description))
    }
}
impl Eq for ResourceFilters {}

impl ResourceFilters {
    pub fn jdtls_default() -> Self {
        Self::new(Some(&["node_modules".into(), r"\.git".into()]))
    }
    /// Null clears the preference. Invalid expressions are removed individually.
    pub fn new(patterns: Option<&[String]>) -> Self {
        let patterns: Vec<String> = patterns
            .unwrap_or_default()
            .iter()
            .filter(|pattern| {
                if compile(pattern).is_ok() {
                    true
                } else {
                    tracing::info!("Invalid preference: {SETTING}={pattern}");
                    false
                }
            })
            .cloned()
            .collect();
        let matcher = if patterns.is_empty() {
            None
        } else {
            let expression = format!(
                r"\A(?:{}|{})\z",
                patterns.join("|"),
                CREATED_BY_JAVA_LANGUAGE_SERVER
            );
            compile(&expression).ok().map(Arc::new)
        };
        Self { patterns, matcher, project_filters: Vec::new(), platform_errors: Default::default() }
    }
    pub fn patterns(&self) -> &[String] {
        &self.patterns
    }

    /// `Preferences.updateFrom`: a missing/null list retains the preference,
    /// unlike calling `setResourceFilters(null)` directly.
    pub fn updated_from_settings(&self, settings: &serde_json::Value) -> Self {
        match super::pref_list(settings, SETTING) {
            Some(patterns) => Self::new(Some(&patterns)),
            None => self.clone(),
        }
    }

    pub fn with_project_description(mut self, path: &Path) -> Self {
        self.project_filters.clear();
        self.platform_errors = Default::default();
        let Ok(xml) = std::fs::read_to_string(path) else { return self };
        let Ok(document) = roxmltree::Document::parse(&xml) else { return self };
        for filter in document.descendants().filter(|node| node.has_tag_name("filter") && node.parent().is_some_and(|parent| parent.has_tag_name("filteredResources"))) {
            let text = |node: roxmltree::Node, tag: &str| node.children().find(|child| child.has_tag_name(tag)).and_then(|child| child.text()).unwrap_or("").trim().to_owned();
            let Some(matcher) = filter.children().find(|child| child.has_tag_name("matcher")) else { continue };
            let description = FilterDescription { name: text(filter, "name"), flags: text(filter, "type").parse().unwrap_or(0),
                matcher: text(matcher, "id"), arguments: text(matcher, "arguments") };
            let regex = (description.matcher == "org.eclipse.core.resources.regexFilterMatcher").then(|| compile(&description.arguments).ok()).flatten().map(Arc::new);
            self.project_filters.push(Arc::new(ProjectFilter { description, regex, logged: AtomicBool::new(false) }));
        }
        self
    }

    pub fn platform_errors(&self) -> Vec<String> { self.platform_errors.lock().unwrap_or_else(|error| error.into_inner()).clone() }

    /// Resource filtering checks the names of the resource and its ancestors.
    pub fn is_filtered(&self, project_root: &Path, resource: &Path) -> bool {
        let Ok(relative) = resource.strip_prefix(project_root) else { return false };
        if self.matcher.as_ref().is_some_and(|matcher| project_root.file_name().is_some_and(|name| matches_name(matcher, &name.to_string_lossy()))
            || relative.components().any(|component| matches_name(matcher, &component.as_os_str().to_string_lossy()))) { return true; }
        // Resource kinds only affect filters read from .project. Preference
        // filters above match names, so ordinary projects need no stat calls.
        if self.project_filters.is_empty() { return false; }
        let mut candidate = project_root.to_path_buf();
        for component in relative.components() {
            candidate.push(component.as_os_str());
            let Some(parent) = candidate.parent() else { continue };
            let directory = candidate.is_dir();
            let applicable: Vec<_> = self.project_filters.iter().filter(|filter| {
                let scope = project_root.join(&filter.description.name);
                (parent == scope || (filter.description.flags & 16 != 0 && parent.starts_with(scope)))
                    && filter.description.flags & (if directory { 8 } else { 4 }) != 0
            }).collect();
            let mut included = None;
            for filter in applicable {
                let matches = if let Some(regex) = &filter.regex {
                    matches_name(regex, &component.as_os_str().to_string_lossy())
                } else {
                    if !filter.logged.swap(true, Ordering::SeqCst) {
                        let message = format!("Missing resource filter type: '{}'.", filter.description.matcher);
                        tracing::error!(target: "org.eclipse.core.resources", "{message}");
                        self.platform_errors.lock().unwrap_or_else(|error| error.into_inner()).push(message);
                    }
                    false // Native Filter.MatchNothingInfoMatcher.
                };
                if filter.description.flags & 2 != 0 && matches { return true; }
                if filter.description.flags & 1 != 0 { included = Some(included.unwrap_or(false) || matches); }
            }
            if included == Some(false) { return true; }
        }
        false
    }

}

#[derive(Debug, PartialEq, Eq)]
struct FilterDescription { name: String, flags: u32, matcher: String, arguments: String }
#[derive(Debug)]
struct ProjectFilter { description: FilterDescription, regex: Option<Arc<Regex>>, logged: AtomicBool }

fn matches_name(matcher: &Regex, name: &str) -> bool {
    match matcher.match_with_param(
        name,
        0,
        SearchOptions::SEARCH_OPTION_WHOLE_STRING,
        None,
        MatchParam::default(),
    ) {
        Ok(result) => result.is_some(),
        Err(error) => {
            tracing::info!("Unable to match resource filter: {error}");
            false
        }
    }
}

fn compile(pattern: &str) -> Result<Regex, onig::Error> {
    let mut syntax = *Syntax::java();
    syntax.enable_operators(
        SyntaxOperator::SYNTAX_OPERATOR_QMARK_LT_NAMED_GROUP
            | SyntaxOperator::SYNTAX_OPERATOR_ESC_K_NAMED_BACKREF,
    );
    // Java's predefined classes are ASCII unless Unicode character classes
    // are explicitly enabled. Retain these newer engine flags, which aren't
    // named by the Rust wrapper yet.
    let options = RegexOptions::from_bits_retain(
        onig_sys::ONIG_OPTION_WORD_IS_ASCII
            | onig_sys::ONIG_OPTION_DIGIT_IS_ASCII
            | onig_sys::ONIG_OPTION_SPACE_IS_ASCII
            | onig_sys::ONIG_OPTION_POSIX_IS_ASCII
            | onig_sys::ONIG_OPTION_CAPTURE_GROUP,
    );
    Regex::with_options(pattern, options, &syntax)
}
