//! Port of `org.eclipse.jdt.ls.core.internal.handlers.CompletionRankingProviderTest`.
//!
//! Its provider is registered in the server process. The two tests live in
//! `src/features/completion/ranking.rs::completion_ranking_provider_test`,
//! where they call the production completion and selection handlers with
//! the upstream provider, source, test JRE, and assertions.
