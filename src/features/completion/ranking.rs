//! Port of the jdt.ls completion ranking contribution API:
//! `CompletionRanking`, `ICompletionRankingProvider`,
//! `CompletionContributionService` and `CompletionRankingAggregation`.
//!
//! Ranking providers rank the proposals of a completion request; their
//! scores raise the proposals' relevance, their decorators prefix the item
//! labels and their data is handed back to them when an item is selected
//! (`java.completion.onDidSelect`).

use super::item::Item;
use super::proposal::{Context, Proposal};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

/// `CompletionRanking.MAX_SCORE`.
pub const MAX_SCORE: i32 = 100;
/// `CompletionRanking.MIN_SCORE`.
pub const MIN_SCORE: i32 = 0;
/// `CompletionRanking.COMPLETION_EXECUTION_TIME`.
pub const COMPLETION_EXECUTION_TIME: &str = "COMPLETION_EXECUTION_TIME";

/// `CompletionRanking`: one provider's ranking of one proposal.
#[derive(Debug, Clone, Default)]
pub struct CompletionRanking {
    pub score: i32,
    /// `'\0'` for none.
    pub decorator: char,
    pub data: Option<HashMap<String, String>>,
}

/// `ICompletionRankingProvider`.
pub trait CompletionRankingProvider: Send + Sync {
    /// `rank(proposals, context, unit, monitor)`: one entry per proposal, or
    /// `None` (as is a result of another length) to contribute nothing.
    fn rank(&self, proposals: &[Proposal], context: &Context, uri: &str) -> Option<Vec<Option<CompletionRanking>>>;
    /// `onDidCompletionItemSelect(item)`.
    fn on_did_completion_item_select(&self, item: &Item);
}

static PROVIDERS: Mutex<Vec<Arc<dyn CompletionRankingProvider>>> = Mutex::new(Vec::new());

/// `CompletionContributionService.registerRankingProvider`.
#[allow(dead_code)]
pub fn register_ranking_provider(provider: Arc<dyn CompletionRankingProvider>) {
    let mut providers = PROVIDERS.lock().unwrap_or_else(|e| e.into_inner());
    if providers.iter().any(|p| Arc::ptr_eq(p, &provider)) {
        return;
    }
    providers.push(provider);
}

/// `CompletionContributionService.unregisterRankingProvider`.
#[allow(dead_code)]
pub fn unregister_ranking_provider(provider: &Arc<dyn CompletionRankingProvider>) {
    PROVIDERS.lock().unwrap_or_else(|e| e.into_inner()).retain(|p| !Arc::ptr_eq(p, provider));
}

/// `CompletionContributionService.getRankingProviders`.
pub fn ranking_providers() -> Vec<Arc<dyn CompletionRankingProvider>> {
    PROVIDERS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// `CompletionRankingAggregation`: the rankings of all providers for one proposal.
#[derive(Debug, Clone, Default)]
pub struct CompletionRankingAggregation {
    score: i32,
    decorators: BTreeSet<char>,
    data: HashMap<String, String>,
}

impl CompletionRankingAggregation {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn score(&self) -> i32 {
        self.score
    }

    pub fn add_score(&mut self, score: i32) {
        if score <= MIN_SCORE {
            return;
        }
        self.score += if score > MAX_SCORE { MAX_SCORE } else { score };
    }

    /// The decorators in ascending order.
    pub fn decorators(&self) -> String {
        self.decorators.iter().collect()
    }

    pub fn add_decorator(&mut self, decorator: char) {
        if decorator != '\0' {
            self.decorators.insert(decorator);
        }
    }

    pub fn data(&self) -> &HashMap<String, String> {
        &self.data
    }

    pub fn add_data(&mut self, data: Option<&HashMap<String, String>>) {
        if let Some(data) = data {
            for (key, value) in data {
                self.data.insert(key.clone(), value.clone());
            }
        }
    }
}

/// `CompletionProposalRequestor.getAggregatedRankingResult`.
pub fn aggregated_ranking_result(proposals: &[Proposal], context: &Context, uri: &str) -> Vec<Option<CompletionRankingAggregation>> {
    let mut result_combination: Vec<Option<CompletionRankingAggregation>> = vec![None; proposals.len()];
    for provider in ranking_providers() {
        let Some(results) = provider.rank(proposals, context, uri) else { continue };
        if results.len() != proposals.len() {
            continue;
        }
        for (i, result) in results.iter().enumerate() {
            let Some(result) = result else { continue };
            let aggregation = result_combination[i].get_or_insert_with(CompletionRankingAggregation::new);
            aggregation.add_score(result.score);
            aggregation.add_decorator(result.decorator);
            aggregation.add_data(result.data.as_ref());
        }
    }
    result_combination
}

/// Port of `org.eclipse.jdt.ls.core.internal.handlers.CompletionRankingAggregationTest`.
#[cfg(test)]
mod completion_ranking_aggregation_test {
    use super::*;

    #[test]
    fn test_add_null_data() {
        let mut aggregation = CompletionRankingAggregation::new();
        aggregation.add_data(None);
        let data = aggregation.data();
        assert!(data.is_empty());
    }

    #[test]
    fn test_add_data() {
        let mut aggregation = CompletionRankingAggregation::new();
        let mut data = HashMap::new();
        data.insert("foo".to_owned(), "bar".to_owned());
        aggregation.add_data(Some(&data));
        let aggregated_data = aggregation.data();
        assert_eq!("bar", aggregated_data["foo"]);
    }

    #[test]
    fn test_add_decorator() {
        let mut aggregation = CompletionRankingAggregation::new();
        aggregation.add_decorator('★');
        aggregation.add_decorator('a');
        assert_eq!("a★", aggregation.decorators());
    }

    #[test]
    fn test_add_score() {
        let mut aggregation = CompletionRankingAggregation::new();
        aggregation.add_score(-1);
        aggregation.add_score(i32::MAX);
        assert_eq!(MAX_SCORE, aggregation.score());
    }
}

/// Upstream registers providers in-process, so these ports exercise the
/// production completion handler in-process as well.
#[cfg(test)]
mod completion_ranking_provider_test {
    use super::*;
    use crate::analysis::dispatcher::Dispatcher;
    use crate::analysis::syntax::parser::JavaParser;
    use crate::config::Config;
    use crate::document_store::DocumentStore;
    use crate::features::completion::{handler, item::List, Env};
    use crate::project::{Library, Project, ProjectKind, SourceFolder, INCLUDE_RUNNING_VM, JAVA_NATURE};
    use tower_lsp::{LanguageServer, LspService};
    use tower_lsp::lsp_types::{InitializeParams, InitializeResult, Position, Url};

    static TEST_LOCK: Mutex<()> = Mutex::new(());
    const SOURCE: &str = "public class Foo {\n\tvoid foo() {\n \t\tInteger.\n\t}\n}\n";

    #[derive(Default)]
    struct TestRankingProvider { selected: Mutex<Vec<Item>> }

    impl CompletionRankingProvider for TestRankingProvider {
        fn rank(&self, proposals: &[Proposal], _: &Context, _: &str) -> Option<Vec<Option<CompletionRanking>>> {
            let mut rankings = vec![None; proposals.len()];
            rankings[0] = Some(CompletionRanking {
                score: MAX_SCORE, decorator: '★',
                data: Some(HashMap::from([("foo".into(), "bar".into())])),
            });
            Some(rankings)
        }
        fn on_did_completion_item_select(&self, item: &Item) {
            self.selected.lock().unwrap().push(item.clone());
        }
    }

    struct Registration(Arc<dyn CompletionRankingProvider>);
    impl Drop for Registration {
        fn drop(&mut self) { unregister_ranking_provider(&self.0); }
    }

    // The handler needs an LSP Client even when no client request is made.
    struct ClientBackend;
    #[tower_lsp::async_trait]
    impl LanguageServer for ClientBackend {
        async fn initialize(&self, _: InitializeParams) -> tower_lsp::jsonrpc::Result<InitializeResult> {
            Ok(InitializeResult::default())
        }
        async fn shutdown(&self) -> tower_lsp::jsonrpc::Result<()> { Ok(()) }
    }

    fn run(check: impl FnOnce(List, &Env, &TestRankingProvider, &tokio::runtime::Runtime)) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let source_root = temp.path().join("hello/src");
        std::fs::create_dir_all(source_root.join("java")).unwrap();
        let uri = Url::from_file_path(source_root.join("java/Foo.java")).unwrap();
        let stubs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fakejdk/1.8/rtstubs.jar");
        let config = Arc::new(tokio::sync::RwLock::new(Config {
            source_compatibility: "1.8".into(),
            compiler_options: std::collections::BTreeMap::from([(INCLUDE_RUNNING_VM.into(), "false".into())]),
            ..Config::default().with_defaults()
        }));
        let store = Arc::new(DocumentStore::new());
        store.open(uri.clone(), "java".into(), 1, SOURCE.into(), &mut JavaParser::new());
        let dispatcher = Arc::new(Dispatcher::new(store.clone(), config.clone()));
        let mut project = Project::new("hello", &temp.path().join("hello"), ProjectKind::Eclipse);
        project.natures.push(JAVA_NATURE.into());
        project.source_folders.push(SourceFolder { path: source_root, is_test: false });
        project.libraries.push(Library { path: stubs, source: None, is_test: false });
        project.options = crate::project::compliance_options("1.8");
        dispatcher.workspace.write().unwrap().projects.push(project);
        let mut client = None;
        let (_service, _socket) = LspService::new(|handle| { client = Some(handle); ClientBackend });
        let env = Env { dispatcher, store, client: client.unwrap(), config };
        let provider = Arc::new(TestRankingProvider::default());
        let registration = Registration(provider.clone());
        register_ranking_provider(registration.0.clone());
        let list = runtime.block_on(async {
            env.dispatcher.start_ecj().await.unwrap();
            // findCompletionLocation(unit, "Integer.")
            handler::completion(&env, &uri, Position::new(2, 11), None, None).await
        });
        check(list, &env, &provider, &runtime);
    }

    #[test]
    fn test_rank() {
        run(|list, _, _, _| {
            assert!(!list.items.is_empty(), "No proposals were found");
            let recommended = &list.items[0];
            assert!(recommended.label.starts_with('★'), "{recommended:#?}");
            assert_eq!(recommended.filter_text, recommended.insert_text);
        });
    }

    #[test]
    fn test_on_did_completion_item_select() {
        run(|list, env, provider, runtime| {
            assert!(!list.items.is_empty(), "No proposals were found");
            let rid = list.items[0].data.as_ref().unwrap()["rid"].as_str().unwrap();
            runtime.block_on(handler::on_did_select(env, rid, "0")).unwrap();
            let selected = provider.selected.lock().unwrap();
            assert_eq!(1, selected.len());
            let data = selected[0].data.as_ref().unwrap();
            assert_eq!("bar", data["foo"]);
            assert!(data.get(COMPLETION_EXECUTION_TIME).is_some());
        });
    }
}
