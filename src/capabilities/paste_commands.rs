//! The commands pasting Macaulay2's package, documentation and test
//! skeletons at the cursor, and the code actions offering them in a file
//! that has no code yet.
//!
//! ```m2
//! -- a file holding only this comment is offered all five skeletons
//! ```

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::Path;

use serde_json::json;
use strum::{EnumIter, EnumString, IntoEnumIterator, IntoStaticStr};
use tower_lsp::lsp_types::{
    CodeAction, CodeActionKind, Command, Position, Range, TextDocumentIdentifier,
    TextDocumentPositionParams, TextEdit, Url, WorkspaceEdit,
};

use crate::document::DocumentSnapshot;
use crate::source::SyntaxSource;

/// The skeletons the paste commands insert: the values SimpleDoc exports
/// under the same names, and Macaulay2's own example package.
#[derive(Debug)]
pub struct PasteTemplates;

impl PasteTemplates {
    /// `packageTemplate "PackageName"`.
    pub const PACKAGE_TEMPLATE: &str = include_str!("../data/templates/package_template.m2");
    /// The package name [`Self::PACKAGE_TEMPLATE`] was instantiated with,
    /// replaced by the name of the file receiving it.
    pub const PACKAGE_NAME: &str = "PackageName";
    /// `FirstPackage.m2`, the package Macaulay2 ships as its example.
    pub const EXAMPLE_PACKAGE: &str = include_str!("../data/templates/example_package.m2");
    /// `docExample`.
    pub const DOC_EXAMPLE: &str = include_str!("../data/templates/doc_example.m2");
    /// `docTemplate`.
    pub const DOC_TEMPLATE: &str = include_str!("../data/templates/doc_template.m2");
    /// `testExample`.
    pub const TEST_EXAMPLE: &str = include_str!("../data/templates/test_example.m2");
}

/// A `workspace/executeCommand` inserting a skeleton. Each takes one
/// `TextDocumentPositionParams` argument, the cursor receiving the text:
///
/// ```json
/// {"command": "m2-ls.pasteDocTemplate",
///  "arguments": [{"textDocument": {"uri": "file:///A.m2"},
///                 "position": {"line": 0, "character": 0}}]}
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumIter, EnumString, IntoStaticStr)]
#[non_exhaustive]
pub enum PasteCommand {
    /// A whole package with empty fields, named after the file.
    #[strum(serialize = "m2-ls.pastePackageTemplate")]
    PackageTemplate,
    /// A small complete package: one method, its documentation and tests.
    #[strum(serialize = "m2-ls.pasteExamplePackage")]
    ExamplePackage,
    /// A filled-in `doc ///…///` node using every SimpleDoc section.
    #[strum(serialize = "m2-ls.pasteDocExample")]
    DocExample,
    /// A `doc ///…///` node with every section left empty.
    #[strum(serialize = "m2-ls.pasteDocTemplate")]
    DocTemplate,
    /// A `TEST ///…///` holding one assertion.
    #[strum(serialize = "m2-ls.pasteTestExample")]
    TestExample,
}

impl PasteCommand {
    /// The command identifier sent over the protocol.
    pub fn name(self) -> &'static str {
        self.into()
    }

    /// The label of the code action offering the command.
    fn title(self) -> &'static str {
        match self {
            Self::PackageTemplate => "Paste packageTemplate",
            Self::ExamplePackage => "Paste example package",
            Self::DocExample => "Paste docExample",
            Self::DocTemplate => "Paste docTemplate",
            Self::TestExample => "Paste testExample",
        }
    }

    /// The skeleton pasted into the file `uri`. Only the package template
    /// depends on the file: a package has to be named as its file is, so
    /// `Foo.m2` receives `newPackage("Foo", …)`.
    fn text(self, uri: &Url) -> String {
        let template = match self {
            Self::PackageTemplate => PasteTemplates::PACKAGE_TEMPLATE,
            Self::ExamplePackage => PasteTemplates::EXAMPLE_PACKAGE,
            Self::DocExample => PasteTemplates::DOC_EXAMPLE,
            Self::DocTemplate => PasteTemplates::DOC_TEMPLATE,
            Self::TestExample => PasteTemplates::TEST_EXAMPLE,
        };
        let path = uri.to_file_path().ok();
        let file_name = path
            .as_deref()
            .and_then(Path::file_stem)
            .and_then(OsStr::to_str);
        match (self, file_name) {
            (Self::PackageTemplate, Some(name)) => {
                template.replace(PasteTemplates::PACKAGE_NAME, name)
            }
            _ => template.into(),
        }
    }

    /// The edit inserting the skeleton at `target`.
    pub fn edit(self, target: &TextDocumentPositionParams) -> WorkspaceEdit {
        let uri = &target.text_document.uri;
        let insertion = TextEdit::new(Range::new(target.position, target.position), self.text(uri));
        WorkspaceEdit::new(HashMap::from([(uri.clone(), vec![insertion])]))
    }

    /// A code action invoking the command at `target`.
    fn action(self, target: &TextDocumentPositionParams) -> CodeAction {
        CodeAction {
            title: self.title().into(),
            kind: Some(CodeActionKind::EMPTY),
            command: Some(Command::new(
                self.title().into(),
                self.name().into(),
                Some(vec![json!(target)]),
            )),
            ..CodeAction::default()
        }
    }

    /// Every paste command as a code action at `position`, offered only
    /// while `document` holds nothing but whitespace and comments.
    pub fn code_actions(
        document: &DocumentSnapshot,
        uri: &Url,
        position: Position,
    ) -> Vec<CodeAction> {
        if document.syntax().has_code() {
            return Vec::new();
        }
        let target =
            TextDocumentPositionParams::new(TextDocumentIdentifier::new(uri.clone()), position);
        Self::iter()
            .map(|command| command.action(&target))
            .collect()
    }
}
