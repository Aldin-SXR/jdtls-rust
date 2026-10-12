//! `ChangeUtil`: preserve the order of text and resource changes and merge
//! workspace edits without dropping either of their two change representations.

use tower_lsp::lsp_types::{
    DocumentChangeOperation, DocumentChanges, ResourceOp, TextDocumentEdit, WorkspaceEdit,
};

#[derive(Clone)]
pub enum Change {
    CompilationUnit(TextDocumentEdit),
    Resource(ResourceOp),
    Composite(Vec<Change>),
}

pub fn convert_to_workspace_edit(change: &Change, resource_operations: bool) -> WorkspaceEdit {
    fn append(change: &Change, resources: bool, edit: &mut WorkspaceEdit) {
        match change {
            Change::Composite(children) => {
                for child in children {
                    append(child, resources, edit);
                }
            }
            Change::CompilationUnit(document) if !resources => {
                let edits = document.edits.iter().map(|edit| match edit {
                    tower_lsp::lsp_types::OneOf::Left(text) => text.clone(),
                    tower_lsp::lsp_types::OneOf::Right(annotated) => annotated.text_edit.clone(),
                });
                edit.changes
                    .get_or_insert_with(Default::default)
                    .entry(document.text_document.uri.clone())
                    .or_default()
                    .extend(edits);
            }
            Change::Resource(_) if !resources => {}
            _ => {
                let operations = edit
                    .document_changes
                    .get_or_insert_with(|| DocumentChanges::Operations(Vec::new()));
                let DocumentChanges::Operations(operations) = operations else {
                    unreachable!()
                };
                operations.push(match change {
                    Change::CompilationUnit(document) => {
                        DocumentChangeOperation::Edit(document.clone())
                    }
                    Change::Resource(operation) => DocumentChangeOperation::Op(operation.clone()),
                    Change::Composite(_) => unreachable!(),
                });
            }
        }
    }
    let mut edit = WorkspaceEdit::default();
    append(change, resource_operations, &mut edit);
    edit
}

pub fn merge_changes(
    root: Option<&WorkspaceEdit>,
    edit: &WorkspaceEdit,
    ignore_resource_change: bool,
) -> WorkspaceEdit {
    let mut merged = WorkspaceEdit::default();
    for child in root.into_iter().chain(std::iter::once(edit)) {
        if let Some(changes) = &child.changes {
            if !changes.is_empty() {
                let target = merged.changes.get_or_insert_with(Default::default);
                for (uri, edits) in changes {
                    target.entry(uri.clone()).or_default().extend(edits.clone());
                }
            }
        }
        if let Some(changes) = &child.document_changes {
            let operations: Vec<_> = match changes {
                DocumentChanges::Edits(edits) => edits
                    .iter()
                    .cloned()
                    .map(DocumentChangeOperation::Edit)
                    .collect(),
                DocumentChanges::Operations(operations) => operations.clone(),
            };
            if !operations.is_empty() {
                let target = merged
                    .document_changes
                    .get_or_insert_with(|| DocumentChanges::Operations(Vec::new()));
                let DocumentChanges::Operations(target) = target else {
                    unreachable!()
                };
                target.extend(operations.into_iter().filter(|operation| {
                    !ignore_resource_change || matches!(operation, DocumentChangeOperation::Edit(_))
                }));
            }
        }
    }
    merged
}
