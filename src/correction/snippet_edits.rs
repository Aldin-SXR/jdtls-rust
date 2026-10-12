//! Snippet edits for linked proposal groups: the `LinkedProposalModelCore` of a
//! `LinkedCorrectionProposalCore` and its conversion into `SnippetTextEdit`s
//! (jdt.ls `SnippetUtils.addSnippetsIfApplicable`, called by
//! `CodeActionResolveHandler.resolve` when the client supports snippet edits).
//!
//! A processor registers linked positions on the proposal's rewrite with
//! [`add_linked_position`] (which does `rewrite.track(node)`) and the choices of
//! a group with [`add_linked_proposal`]. When the proposal is resolved,
//! [`SnippetBuilder`] looks up where the tracked nodes ended up in the changed
//! document and turns the groups into `${n:placeholder}` / `${n|a,b|}` snippets
//! inside the text edit that covers them.

use std::collections::HashMap;

use serde_json::{json, Value};
use tower_lsp::lsp_types::TextEdit;

use crate::rewrite::text_edit::{EditKind, EditTree};
use crate::rewrite::{ASTRewrite, RNode};
use crate::semantic_ast::Ast;

/// Key of the resolved action's `data` that carries the snippet values to the
/// response rewriter ([`super::snippet_response`]); lsp-types can't express a
/// `SnippetTextEdit`.
pub const SNIPPET_DATA_KEY: &str = "$jdtlsSnippets";

/// `LinkedProposalPositionGroupCore.PositionInformation` of a tracked node.
#[derive(Clone, Debug)]
pub struct LinkedPosition {
    pub node: RNode,
    /// The sequence rank (0 when `isFirst`).
    pub rank: i32,
}

/// `LinkedProposalPositionGroupCore`. A proposal is the text its
/// `ProposalCore.computeEdits` would insert at the position.
#[derive(Clone, Debug)]
pub struct LinkedGroup {
    pub id: String,
    pub positions: Vec<LinkedPosition>,
    pub proposals: Vec<String>,
}

/// `LinkedProposalModelCore`.
#[derive(Clone, Debug, Default)]
pub struct LinkedModel {
    pub groups: Vec<LinkedGroup>,
}

impl LinkedModel {
    /// `getPositionGroup(groupId, true)`.
    pub fn group(&mut self, id: &str) -> &mut LinkedGroup {
        if let Some(i) = self.groups.iter().position(|g| g.id == id) {
            return &mut self.groups[i];
        }
        self.groups.push(LinkedGroup { id: id.to_owned(), positions: Vec::new(), proposals: Vec::new() });
        self.groups.last_mut().expect("just pushed")
    }
}

/// `LinkedCorrectionProposalCore.addLinkedPosition(rewrite.track(node), isFirst, groupId)`.
pub fn add_linked_position(rw: &mut ASTRewrite, group: &str, node: RNode, is_first: bool) {
    rw.track_node(node);
    rw.linked.get_or_insert_with(LinkedModel::default).group(group).positions.push(LinkedPosition { node, rank: if is_first { 0 } else { 1 } });
}

/// `LinkedCorrectionProposalCore.addLinkedPositionProposal(groupId, proposal)`: `text` is what
/// the proposal inserts (a type name, a name, a modifier keyword).
pub fn add_linked_proposal(rw: &mut ASTRewrite, group: &str, text: impl Into<String>) {
    rw.linked.get_or_insert_with(LinkedModel::default).group(group).proposals.push(text.into());
}

/// One value to substitute into the `edits` of the document changes of a resolved edit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnippetPatch {
    /// Index of the text document edit in `documentChanges`.
    pub document: usize,
    /// Index of the text edit in that document edit.
    pub edit: usize,
    pub value: String,
}

impl SnippetPatch {
    pub fn to_json(&self) -> Value {
        json!({ "d": self.document, "e": self.edit, "v": self.value })
    }
}

const SENTINEL_BASE: u32 = 0xF0000;

/// Where the tracked nodes of `tree` are in the changed text, as `(offset, length)`
/// (`ITrackedNodePosition.getStartPosition/getLength` once the edits are applied).
/// Nodes whose range marker was never created are missing.
fn tracked_ranges(source: &[u16], tree: &EditTree) -> HashMap<RNode, (i64, i64)> {
    let mut work = tree.clone();
    for (k, &(marker, _)) in tree.tracks.iter().enumerate() {
        let (offset, length) = (tree.offset(marker), tree.length(marker));
        let sentinel = |n: usize| char::from_u32(SENTINEL_BASE + (2 * k + n) as u32).expect("private use plane").to_string();
        let start = work.new_edit(offset, 0, EditKind::Insert(sentinel(0)));
        let end = work.new_edit(offset + length, 0, EditKind::Insert(sentinel(1)));
        work.edits[start].parent = Some(marker);
        work.edits[end].parent = Some(marker);
        work.edits[marker].children.insert(0, start);
        work.edits[marker].children.push(end);
    }
    let text = String::from_utf16_lossy(&work.apply(source));
    let count = tree.tracks.len() as u32;
    let mut at: HashMap<u32, i64> = HashMap::new();
    let mut len = 0i64;
    for ch in text.chars() {
        let c = ch as u32;
        if (SENTINEL_BASE..SENTINEL_BASE + 2 * count).contains(&c) {
            at.insert(c - SENTINEL_BASE, len);
        } else {
            len += ch.len_utf16() as i64;
        }
    }
    let mut result: HashMap<RNode, (i64, i64)> = HashMap::new();
    for (k, &(_, node)) in tree.tracks.iter().enumerate() {
        let (Some(&start), Some(&end)) = (at.get(&(2 * k as u32)), at.get(&(2 * k as u32 + 1))) else { continue };
        result
            .entry(node)
            .and_modify(|(s, e)| {
                let new_end = (*s + *e).max(end);
                *s = (*s).min(start);
                *e = new_end - *s;
            })
            .or_insert((start, end - start));
    }
    result
}

/// `SnippetUtils.Triple`.
struct Triple {
    snippet: String,
    offset: Vec<i64>,
    length: Vec<i64>,
}

/// The snippets of the linked groups of one compilation unit's change.
pub struct SnippetBuilder {
    uri: String,
    /// Offset of the unit's text edit in the document.
    range_start: i64,
    triples: Vec<Triple>,
}

impl SnippetBuilder {
    /// The groups of `model` for the change of `ast` that produced `tree`.
    pub fn new(ast: &Ast, tree: &EditTree, model: &LinkedModel) -> Option<Self> {
        let range_start = tree.covered_region()?.0 as i64;
        let tracked = tracked_ranges(&ast.source, tree);
        let mut snippets: Vec<Triple> = Vec::new();
        for group in &model.groups {
            // Some positions might be undefined (offset -1), e.g. nodes that were created but are not part of the change.
            let mut positions: Vec<(i64, i64)> = group
                .positions
                .iter()
                .filter_map(|p| match tracked.get(&p.node) {
                    Some(range) => Some(*range),
                    // `TrackedNodePosition` of an unvisited node: the node's own range.
                    None => match p.node {
                        RNode::Orig(id) => {
                            let node = ast.node(id);
                            Some((node.start() as i64, node.length() as i64))
                        }
                        RNode::New(_) => None,
                    },
                })
                .filter(|(offset, _)| *offset >= 0)
                .collect();
            // The first position has the smallest offset.
            positions.sort_by_key(|p| p.0);
            let mut snippet = String::from("|");
            for (i, (offset, length)) in positions.iter().enumerate() {
                if i == 0 {
                    // Groups with no proposals get their text while the edit is amended.
                    for text in group.proposals.iter().filter(|t| !t.chars().all(char::is_whitespace)) {
                        // https://github.com/redhat-developer/vscode-java/issues/4138
                        snippet.push_str(&text.replace(',', "\\,"));
                        snippet.push(',');
                    }
                    if snippet.ends_with(',') {
                        snippet.pop();
                    }
                    snippet.push_str("|}");
                    // A snippet with only one choice has no choice indicators.
                    if !snippet.contains(',') {
                        snippet.replace_range(0..1, ":");
                        let at = snippet.len() - 2;
                        snippet.remove(at);
                    }
                    snippets.push(Triple { snippet: snippet.clone(), offset: vec![*offset], length: vec![*length] });
                } else {
                    let current = snippets.last_mut().expect("added for the first position");
                    current.offset.push(*offset);
                    current.length.push(*length);
                }
            }
        }
        if snippets.is_empty() {
            return None;
        }
        // Sort by the offset of the earliest occurrence to enable correct numbering.
        snippets.sort_by(|a, b| b.offset[0].cmp(&a.offset[0]));
        let mut number = 1;
        for i in (0..snippets.len()).rev() {
            snippets[i].snippet = format!("${{{number}{}", snippets[i].snippet);
            number += 1;
            // Separate snippets with multiple positions into individual instances (upstream removes
            // while iterating, so every other additional position is dropped).
            let mut j = 1;
            while j < snippets[i].offset.len() {
                let extra = Triple { snippet: snippets[i].snippet.clone(), offset: vec![snippets[i].offset[j]], length: vec![snippets[i].length[j]] };
                snippets.push(extra);
                snippets[i].offset.remove(j);
                snippets[i].length.remove(j);
                j += 1;
            }
        }
        // Descending offsets: amending a text does not change the offsets of the later amendments.
        snippets.sort_by(|a, b| b.offset[0].cmp(&a.offset[0]));
        let uri = tower_lsp::lsp_types::Url::parse(&ast.uri).map_or_else(|_| ast.uri.clone(), |u| u.to_string());
        Some(SnippetBuilder { uri, range_start, triples: snippets })
    }

    /// Amends the edits of the document changes (`(uri, edits)`): every edit becomes a snippet
    /// edit, and the ones in the builder's unit get their placeholders.
    pub fn patches(&mut self, documents: &[(String, Vec<TextEdit>)]) -> Vec<SnippetPatch> {
        let mut patches = Vec::new();
        for (document, (uri, edits)) in documents.iter().enumerate() {
            for (index, edit) in edits.iter().enumerate() {
                let mut text: Vec<u16> = edit.new_text.encode_utf16().collect();
                let range_start = self.range_start;
                let range_end = range_start + text.len() as i64;
                for current in self.triples.iter_mut() {
                    if *uri == self.uri && current.offset[0] >= range_start && current.offset[0] <= range_end {
                        let start = ((current.offset[0] - range_start) as usize).min(text.len());
                        let end = (start + current.length[0].max(0) as usize).min(text.len());
                        // No text was added for a snippet without proposals: it keeps the text of its range.
                        if current.snippet.ends_with(":}") {
                            let original = String::from_utf16_lossy(&text[start..end]);
                            current.snippet = current.snippet.replacen(':', &format!(":{original}"), 1);
                        }
                        text.splice(start..end, current.snippet.encode_utf16());
                    }
                }
                patches.push(SnippetPatch { document, edit: index, value: String::from_utf16_lossy(&text) });
            }
        }
        patches
    }
}

/// Turns the `data` payload of a resolved action into snippet edits of its `edit`
/// (the response rewriter: `SnippetTextEdit` is `{range, newText: "", snippet: {value}}`).
pub fn apply_patches(result: &mut Value) {
    let Some(patches) = result.get_mut("data").and_then(|d| d.get_mut(SNIPPET_DATA_KEY)).map(Value::take) else { return };
    if let Some(object) = result.as_object_mut() {
        object.remove("data");
    }
    let Some(patches) = patches.as_array() else { return };
    for patch in patches {
        let (Some(document), Some(edit), Some(value)) = (patch["d"].as_u64(), patch["e"].as_u64(), patch["v"].as_str()) else { continue };
        if let Some(target) = result.pointer_mut(&format!("/edit/documentChanges/{document}/edits/{edit}")) {
            target["newText"] = json!("");
            target["snippet"] = json!({ "value": value });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patches_replace_edits() {
        let mut result = json!({
            "title": "t",
            "data": { SNIPPET_DATA_KEY: [{ "d": 0, "e": 0, "v": "${1:a}" }] },
            "edit": { "documentChanges": [{ "edits": [{ "range": {}, "newText": "a" }] }] }
        });
        apply_patches(&mut result);
        assert!(result.get("data").is_none());
        assert_eq!(json!({ "value": "${1:a}" }), result["edit"]["documentChanges"][0]["edits"][0]["snippet"]);
        assert_eq!("", result["edit"]["documentChanges"][0]["edits"][0]["newText"]);
    }
}
