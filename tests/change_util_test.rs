//! Port of `org.eclipse.jdt.ls.core.internal.ChangeUtilTest`.
//!
//! Exercises the production Rust change converter and merger. The adapter
//! below translates the upstream LTK change constructors into native changes.

#[path = "../src/features/change_util.rs"]
mod native_change_util;

use tower_lsp::lsp_types::{
    DocumentChangeOperation, DocumentChanges, OneOf, OptionalVersionedTextDocumentIdentifier, Position, Range, RenameFile,
    ResourceOp, TextDocumentEdit, TextEdit, Url, WorkspaceEdit,
};

#[allow(dead_code)]
mod change_util {
    use super::*;

    /// The LTK changes the tests build.
    pub enum Change {
        /// `new CompilationUnitChange(name, cu)` with `setEdit(new InsertEdit(offset, text))`.
        CompilationUnit { uri: String, insert_at: u32, text: String },
        /// `new RenameCompilationUnitChange(cu, newName)`.
        RenameCompilationUnit { uri: String, new_name: String },
        /// `new CompositeChange(name)` with the added children.
        Composite(Vec<Change>),
    }

    pub fn convert_to_workspace_edit(change: &Change) -> WorkspaceEdit {
        fn native(change: &Change) -> native_change_util::Change {
            match change {
                Change::CompilationUnit { uri, insert_at, text } => {
                    // The upstream compilation unit is initially empty.
                    let position = Position::new(0, *insert_at);
                    native_change_util::Change::CompilationUnit(TextDocumentEdit {
                        text_document: OptionalVersionedTextDocumentIdentifier { uri: Url::parse(uri).unwrap(), version: None },
                        edits: vec![OneOf::Left(TextEdit { range: Range::new(position, position), new_text: text.clone() })],
                    })
                }
                Change::RenameCompilationUnit { uri, new_name } => {
                    let old_uri = Url::parse(uri).unwrap();
                    let new_uri = old_uri.join(new_name).unwrap();
                    native_change_util::Change::Resource(ResourceOp::Rename(RenameFile {
                        old_uri, new_uri, options: None, annotation_id: None,
                    }))
                }
                Change::Composite(children) => native_change_util::Change::Composite(children.iter().map(native).collect()),
            }
        }
        native_change_util::convert_to_workspace_edit(&native(change), true)
    }

    pub fn merge_changes(root: Option<&WorkspaceEdit>, edit: &WorkspaceEdit, ignore_resource_change: bool) -> WorkspaceEdit {
        native_change_util::merge_changes(root, edit, ignore_resource_change)
    }
}

use change_util::Change;

/// `JDTUtils.toURI(cu)` of `test1/E.java` in the `src` folder of a new project.
const CU_URI: &str = "file:///workspace/projects/p/src/test1/E.java";

fn document_changes(edit: &WorkspaceEdit) -> Vec<DocumentChangeOperation> {
    match edit.document_changes.clone() {
        Some(DocumentChanges::Operations(operations)) => operations,
        Some(DocumentChanges::Edits(edits)) => edits.into_iter().map(DocumentChangeOperation::Edit).collect(),
        None => Vec::new(),
    }
}

// Text Changes
#[test]
fn test_convert_compilation_unit_change() {
    let new_text = "// some content";
    let change = Change::CompilationUnit { uri: CU_URI.into(), insert_at: 0, text: new_text.into() };

    let edit = change_util::convert_to_workspace_edit(&change);

    let document_changes = document_changes(&edit);
    assert_eq!(document_changes.len(), 1);

    let DocumentChangeOperation::Edit(text_document_edit) = &document_changes[0] else {
        panic!("not a TextDocumentEdit")
    };
    assert_eq!(text_document_edit.edits.len(), 1);

    let OneOf::Left(text_edit) = &text_document_edit.edits[0] else { panic!("not a TextEdit") };
    assert_eq!(text_edit.new_text, new_text);
}

// Resource Changes
#[test]
fn test_convert_rename_compilation_unit_change() {
    let new_name = "ENew.java";
    let change = Change::RenameCompilationUnit { uri: CU_URI.into(), new_name: new_name.into() };
    let old_uri = CU_URI.to_owned();
    let new_uri = Url::parse(&old_uri).unwrap().join(new_name).unwrap().to_string();

    let edit = change_util::convert_to_workspace_edit(&change);

    let document_changes = document_changes(&edit);
    assert_eq!(document_changes.len(), 1);

    let DocumentChangeOperation::Op(ResourceOp::Rename(rename)) = &document_changes[0] else {
        panic!("not a RenameFile")
    };

    assert_eq!(rename.old_uri.to_string(), old_uri);
    assert_eq!(rename.new_uri.to_string(), new_uri);
}

//Composite Changes
#[test]
fn test_convert_simple_composite_change() {
    let change = Change::Composite(vec![
        Change::RenameCompilationUnit { uri: CU_URI.into(), new_name: "ENew.java".into() },
        Change::CompilationUnit { uri: CU_URI.into(), insert_at: 0, text: "// some content".into() },
    ]);

    let edit = change_util::convert_to_workspace_edit(&change);
    let document_changes = document_changes(&edit);
    assert_eq!(document_changes.len(), 2);
    assert!(matches!(document_changes[0], DocumentChangeOperation::Op(ResourceOp::Rename(_))));
    assert!(matches!(document_changes[1], DocumentChangeOperation::Edit(_)));
}

#[test]
fn test_merge_changes() {
    let uri_a = "file:///uriA";
    let text_edit = TextEdit { range: Range::new(Position::new(0, 0), Position::new(0, 0)), new_text: "package test;".into() };
    let mut edit_a = WorkspaceEdit::default();
    edit_a.changes = Some([(Url::parse(uri_a).unwrap(), vec![text_edit.clone()])].into_iter().collect());

    let mut root = change_util::merge_changes(None, &edit_a, false);
    let uri = Url::parse(uri_a).unwrap();
    assert!(root.changes.is_some());
    assert!(root.changes.as_ref().unwrap().get(&uri).is_some());
    assert_eq!(1, root.changes.as_ref().unwrap().len());
    assert_eq!(1, root.changes.as_ref().unwrap()[&uri].len());

    let mut edit_b = WorkspaceEdit::default();
    edit_b.changes = Some([(uri.clone(), vec![text_edit.clone()])].into_iter().collect());
    let text_document_edit = TextDocumentEdit {
        text_document: OptionalVersionedTextDocumentIdentifier { uri: uri.clone(), version: Some(1) },
        edits: vec![OneOf::Left(text_edit.clone())],
    };
    let resource_operation =
        ResourceOp::Rename(RenameFile { old_uri: uri.clone(), new_uri: Url::parse("file:///uriB").unwrap(), options: None, annotation_id: None });
    edit_b.document_changes = Some(DocumentChanges::Operations(vec![
        DocumentChangeOperation::Edit(text_document_edit.clone()),
        DocumentChangeOperation::Op(resource_operation.clone()),
    ]));

    root = change_util::merge_changes(Some(&edit_a), &edit_b, false);
    assert!(root.changes.is_some());
    assert!(root.changes.as_ref().unwrap().get(&uri).is_some());
    assert_eq!(1, root.changes.as_ref().unwrap().len());
    assert_eq!(2, root.changes.as_ref().unwrap()[&uri].len());
    let merged = document_changes(&root);
    assert_eq!(2, merged.len());
    assert!(matches!(&merged[0], DocumentChangeOperation::Edit(e) if *e == text_document_edit));
    assert!(matches!(&merged[1], DocumentChangeOperation::Op(o) if *o == resource_operation));

    root = change_util::merge_changes(Some(&edit_a), &edit_b, true);
    assert!(root.changes.is_some());
    assert!(root.changes.as_ref().unwrap().get(&uri).is_some());
    assert_eq!(1, root.changes.as_ref().unwrap().len());
    assert_eq!(2, root.changes.as_ref().unwrap()[&uri].len());
    let merged = document_changes(&root);
    assert_eq!(1, merged.len());
    assert!(matches!(&merged[0], DocumentChangeOperation::Edit(e) if *e == text_document_edit));
}
