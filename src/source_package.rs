//! Packages declared in Macaulay2 source: each `newPackage` section with the
//! symbols it exports, the packages it exports along with them, and the TEST
//! blocks it registers, along with the code Macaulay2 runs in separate
//! sessions that load a package.
//!
//! A section runs from `newPackage "P"` to the `endPackage "P"` closing it.
//! Inside it, global assignments land in the package's private dictionary, so
//! only the names its `export`/`exportMutable` calls list are visible to the
//! sessions that load the package; after `endPackage` the file is back in the
//! `User` package and its globals are public again. A package still open at
//! the end of its file is closed by Macaulay2 from a file-exit hook, so its
//! section then runs to the end of the file.

use m2_syn::nodes::{Expr, ExprBinary, ExprDebug, Literal};
use m2_syn::visit::{self, Visit};
use strum::{Display, EnumString, IntoStaticStr};
use tower_lsp::lsp_types::{Position, Range as TextRange};

use crate::macaulay2::Macaulay2Conventions;
use crate::node_metadata::SyntaxSnapshot;
use crate::object_registry::ObjectName;
use crate::package_index::{
    collect_imported_packages_in_tree, PackageImportSlot, PackageLoadingOption,
};
use crate::source::{ByteRange, DocumentSpan, SourceNavigation, SymbolMention};
use crate::string_literal::LiteralSource;
use crate::syntax::ExpressionSyntax;

/// The function that closes the package a `newPackage` section declares.
const PACKAGE_CLOSER: &str = "endPackage";

/// What the sessions loading a package may do with a symbol it exports,
/// decided by the function exporting it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EnumString, IntoStaticStr, Display)]
#[non_exhaustive]
pub enum ExportAccess {
    /// `export`: the symbol is protected, so assigning it outside the
    /// package is an error.
    #[strum(serialize = "export")]
    Protected,
    /// `exportMutable`: the sessions may assign the symbol.
    #[strum(serialize = "exportMutable")]
    Mutable,
}

/// The packages one source file declares, in source order, and the TEST blocks
/// they register.
#[derive(Debug, Default)]
pub struct SourcePackages {
    /// Package declarations encountered in source order.
    declarations: Vec<PackageDeclaration>,
    /// TEST blocks paired with the package session in which they execute.
    tests: Vec<PackageSessionCode>,
    /// Exports outside a local declaration, whose package may be supplied by a loader.
    fragment_exports: Vec<PackageExport>,
}

/// One `newPackage` section of a source file.
#[derive(Debug, Clone)]
pub struct PackageDeclaration {
    /// The package name, which `newPackage` also binds as a global symbol.
    pub name: ObjectName,
    /// From the `newPackage` call through its closing `endPackage` call, or
    /// up to the next section or the end of the file when it is never closed.
    pub section: TextRange,
    /// The symbols the section exports, in source order.
    pub exports: Vec<PackageExport>,
    /// The packages its `PackageExports` option loads along with it.
    pub exported_packages: Vec<ObjectName>,
    /// Where its `newPackage` call imports one more package; `None` when its
    /// `PackageImports` is given by an expression other than a list.
    pub import_slot: Option<PackageImportSlot>,
}

/// One symbol a package exports. `"S" => "f"` exports `S` as a synonym of the
/// package's `f`; a plain `"f"` names the symbol itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageExport {
    /// The name the importing sessions see.
    pub name: ObjectName,
    /// The package global the exported name stands for.
    pub definition: ObjectName,
    /// The string that exports the name.
    pub range: TextRange,
    /// The public name inside its export string.
    pub name_mention: SymbolMention,
    /// The name of [`Self::definition`] inside its string, a use of the
    /// package global.
    pub definition_mention: SymbolMention,
    /// The whole string literal of [`Self::name`], quotes included.
    pub name_literal: DocumentSpan,
    /// The whole string literal of [`Self::definition`], quotes included.
    pub definition_literal: DocumentSpan,
    /// Whether the sessions may assign the symbol.
    pub access: ExportAccess,
}

/// Code Macaulay2 runs in a separate session that has loaded a package, so
/// the code sees the package only through its exports: the body of a
/// `TEST ///…///` block, which `check` runs, or the examples of one
/// documentation node, which `installPackage` runs one after another in a
/// single session.
///
/// The code is a sequence of fragments of the file, such as the lines of every
/// `Example` section of a SimpleDoc node. Analyzed alone, in
/// [`Self::isolated_source`], it is that session, and whatever answers for it
/// there answers for the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageSessionCode {
    /// The package the session loads; `None` for code in a file declaring no
    /// package, such as documentation or tests a package loads from its own
    /// directory.
    pub package: Option<ObjectName>,
    /// The fragments of the file the session runs, in source order.
    pub fragments: Vec<CodeFragment>,
}

/// One contiguous piece of code inside a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeFragment {
    /// The bytes of the fragment.
    pub bytes: ByteRange,
    /// The span of [`Self::bytes`].
    pub range: TextRange,
}

impl CodeFragment {
    /// The fragment covering `bytes` of `source`.
    pub fn new(bytes: ByteRange, source: &(impl SourceNavigation + ?Sized)) -> Self {
        Self {
            range: source.range_for_bytes(bytes.clone()),
            bytes,
        }
    }

    /// Whether `position` lies in the fragment, its end included.
    pub fn contains(&self, position: Position) -> bool {
        self.range.start <= position && position <= self.range.end
    }
}

impl PackageSessionCode {
    /// The fragments, out of `text`, the file they are in, placed at the same
    /// LSP positions as in the file: everything between them is blank, kept
    /// only as the line breaks and as many spaces as UTF-16 units lead up to
    /// each fragment on its first line.
    pub fn isolated_source(&self, text: &str) -> String {
        let mut isolated = String::new();
        let mut end = Position::new(0, 0);
        for fragment in &self.fragments {
            let start = fragment.range.start;
            assert!(
                end <= start,
                "the fragments of session code are ordered and disjoint"
            );
            if start.line > end.line {
                isolated.extend(std::iter::repeat_n('\n', (start.line - end.line) as usize));
                end.character = 0;
            }
            isolated.extend(std::iter::repeat_n(
                ' ',
                (start.character - end.character) as usize,
            ));
            isolated.push_str(&text[fragment.bytes.clone()]);
            end = fragment.range.end;
        }
        isolated
    }

    /// Whether `position` lies in one of the fragments.
    pub fn contains(&self, position: Position) -> bool {
        self.fragments
            .iter()
            .any(|fragment| fragment.contains(position))
    }
}

/// The package-structure calls of a source file, in source order, before they
/// are grouped into sections.
enum PackageCall {
    /// A declaration and its exported package names.
    Declaration {
        /// Source bytes of the constructor call.
        bytes: ByteRange,
        /// Name of the package being opened.
        name: ObjectName,
        /// Packages exported by this declaration.
        exported_packages: Vec<ObjectName>,
        /// Where the call imports one more package.
        import_slot: Option<PackageImportSlot>,
    },
    /// A package closing call and its name.
    Closing {
        /// Source bytes of the closing call.
        bytes: ByteRange,
        /// Name of the package being closed.
        name: ObjectName,
    },
    /// A source declaration exporting names.
    Export {
        /// Position of the export argument.
        start: Position,
        /// Exported symbol facts.
        exports: Vec<PackageExport>,
    },
    /// A TEST block and its literal body.
    Test {
        /// Position of the TEST keyword.
        start: Position,
        /// Source bytes containing the test code.
        body: ByteRange,
    },
}

impl SourcePackages {
    /// The packages declared in the retained typed syntax.
    pub fn collect(syntax: &SyntaxSnapshot, source: &(impl SourceNavigation + ?Sized)) -> Self {
        let mut collector = PackageCallCollector {
            source,
            calls: Vec::new(),
        };
        syntax.visit(&mut collector);
        let calls = collector.calls;
        let declaration_starts = calls
            .iter()
            .filter_map(|call| match call {
                PackageCall::Declaration { bytes, .. } => Some(bytes.start),
                _ => None,
            })
            .chain(std::iter::once(source.text().len()))
            .collect::<Vec<_>>();
        let mut declarations = Vec::new();
        for call in &calls {
            let PackageCall::Declaration {
                bytes,
                name,
                exported_packages,
                import_slot,
            } = call
            else {
                continue;
            };
            let next_section_start = declaration_starts
                .iter()
                .copied()
                .find(|start| *start > bytes.start)
                .expect("the end of the file follows every section");
            let section_end = calls
                .iter()
                .find_map(|closing| match closing {
                    PackageCall::Closing {
                        bytes: closing,
                        name: closed,
                    } if closed == name
                        && closing.start > bytes.start
                        && closing.start < next_section_start =>
                    {
                        Some(closing.end)
                    }
                    _ => None,
                })
                .unwrap_or(next_section_start);
            declarations.push(PackageDeclaration {
                name: name.clone(),
                section: source.range_for_bytes(bytes.start..section_end),
                exports: Vec::new(),
                exported_packages: exported_packages.clone(),
                import_slot: import_slot.clone(),
            });
        }
        let mut packages = Self {
            declarations,
            tests: Vec::new(),
            fragment_exports: Vec::new(),
        };
        for call in calls {
            match call {
                PackageCall::Export { start, exports } => {
                    if let Some(declaration) = packages.declaration_at_mut(start) {
                        declaration.exports.extend(exports);
                    } else {
                        packages.fragment_exports.extend(exports);
                    }
                }
                PackageCall::Test { start, body } => {
                    if let Some(package) = packages.session_package_at(start) {
                        packages.tests.push(PackageSessionCode {
                            package,
                            fragments: vec![CodeFragment::new(body, source)],
                        });
                    }
                }
                PackageCall::Declaration { .. } | PackageCall::Closing { .. } => {}
            }
        }
        packages
    }

    /// Exports whose owning package must be determined from the file's loaders.
    /// These do not become public package items in a standalone script.
    pub fn fragment_exports(&self) -> &[PackageExport] {
        &self.fragment_exports
    }

    /// Every package the file declares, in source order.
    pub fn declarations(&self) -> &[PackageDeclaration] {
        &self.declarations
    }

    /// The TEST blocks the file's packages register, in source order.
    pub fn tests(&self) -> &[PackageSessionCode] {
        &self.tests
    }

    /// The package whose session runs code written at `position`, such as a
    /// TEST block or a documentation example: the package whose section
    /// contains it, or no package in a file that declares none. `None` when
    /// the file declares packages but `position` lies outside of them, where
    /// Macaulay2 has no package open to register the code with.
    pub fn session_package_at(&self, position: Position) -> Option<Option<ObjectName>> {
        if self.declarations.is_empty() {
            return Some(None);
        }
        self.declaration_at(position)
            .map(|declaration| Some(declaration.name.clone()))
    }

    /// The package whose section contains `position`: the one global
    /// definitions made there belong to.
    pub fn declaration_at(&self, position: Position) -> Option<&PackageDeclaration> {
        self.declarations
            .iter()
            .find(|declaration| declaration.contains(position))
    }

    /// The exports the file alone shows to apply at `position`: those of the
    /// section containing it or, in a file declaring no package, the file's
    /// fragment exports, whose package a loader supplies.
    pub fn exports_at(&self, position: Position) -> &[PackageExport] {
        if self.declarations.is_empty() {
            return &self.fragment_exports;
        }
        self.declaration_at(position)
            .map_or(&[], |declaration| &declaration.exports)
    }

    /// Where code at `position` imports one more package: into the
    /// `PackageImports` of the package section containing it or, outside
    /// every section, as a statement on the line after the last import
    /// before `position`, else on the line of the file's first statement.
    pub fn import_slot_at(
        &self,
        position: Position,
        syntax: &SyntaxSnapshot,
        source: &(impl SourceNavigation + ?Sized),
    ) -> Option<PackageImportSlot> {
        if let Some(declaration) = self.declaration_at(position) {
            return declaration.import_slot.clone();
        }
        let after_imports = collect_imported_packages_in_tree(syntax, source)
            .into_iter()
            .map(|import| import.effective_from)
            .filter(|end| *end <= position)
            .max()
            .map(|end| end.line + 1);
        let first_statement = || {
            syntax
                .cells()
                .iter()
                .find(|cell| cell.syntax().is_some())
                .map(|cell| source.range_for_bytes(cell.document_range()).start.line)
        };
        after_imports
            .or_else(first_statement)
            .map(PackageImportSlot::statement)
    }

    /// Mutable access to the package declaration active at the supplied source position.
    fn declaration_at_mut(&mut self, position: Position) -> Option<&mut PackageDeclaration> {
        self.declarations
            .iter_mut()
            .find(|declaration| declaration.contains(position))
    }
}

impl PackageExport {
    /// Whether the export is a synonym, `"S" => "f"`, rather than a symbol
    /// exported by its own name.
    pub fn is_synonym(&self) -> bool {
        self.name_literal != self.definition_literal
    }
}

impl PackageDeclaration {
    /// Whether `position` lies in the section.
    pub fn contains(&self, position: Position) -> bool {
        self.section.start <= position && position <= self.section.end
    }

    /// The uses of package globals its exports make by naming them.
    pub fn export_mentions(&self) -> impl Iterator<Item = &SymbolMention> {
        self.exports.iter().map(|export| &export.definition_mention)
    }

    /// The export of `name`, when the package exports it.
    pub fn export_named(&self, name: &str) -> Option<&PackageExport> {
        self.exports
            .iter()
            .find(|export| export.name.name() == name)
    }
}

/// Collects package structure from generated call and TEST syntax.
struct PackageCallCollector<'source, S: ?Sized> {
    /// Text and coordinates for this syntax revision.
    source: &'source S,
    /// Recognized calls in traversal order.
    calls: Vec<PackageCall>,
}

impl<S: SourceNavigation + ?Sized> PackageCallCollector<'_, S> {
    /// The export entries denoted by a typed argument.
    fn exported_symbols(&self, argument: &Expr, access: ExportAccess) -> Vec<PackageExport> {
        let elements = argument
            .collection_elements()
            .unwrap_or_else(|| vec![Some(argument)]);
        elements
            .into_iter()
            .flatten()
            .filter_map(|element| {
                let (name, definition) = match element {
                    Expr::Option(option) => (option.key.as_ref(), option.value.as_ref()),
                    _ => (element, element),
                };
                let mention = |literal: &Expr| {
                    Some(SymbolMention::new(
                        self.source
                            .span_for_bytes(literal.literal_content_bytes(self.source)?),
                    ))
                };
                Some(PackageExport {
                    name: ObjectName::new(name.literal_source(self.source)?),
                    definition: ObjectName::new(definition.literal_source(self.source)?),
                    range: self.source.range_for_syntax(name)?,
                    name_mention: mention(name)?,
                    definition_mention: mention(definition)?,
                    name_literal: self.source.span_for_bytes(self.source.syntax_bytes(name)?),
                    definition_literal: self
                        .source
                        .span_for_bytes(self.source.syntax_bytes(definition)?),
                    access,
                })
            })
            .collect()
    }
}

impl<'ast, S: SourceNavigation + ?Sized> Visit<'ast> for PackageCallCollector<'_, S> {
    fn visit_expr_binary(&mut self, call: &'ast ExprBinary) {
        if !matches!(call.op, m2_syn::nodes::BinaryOperator::Space(_)) {
            return visit::visit_expr_binary(self, call);
        }
        if let (Some(head), Some(bytes)) = (call.left.symbol_name(), self.source.syntax_bytes(call))
        {
            let argument = call.right.arguments().into_iter().next().flatten();
            if let Some(argument) = argument {
                if head == Macaulay2Conventions::PACKAGE_CONSTRUCTOR {
                    if let Some(name) = argument
                        .literal_source(self.source)
                        .filter(|name| !name.is_empty())
                    {
                        let exported_packages = PackageLoadingOption::Exports
                            .typed_package_names(call, self.source)
                            .into_iter()
                            .filter_map(|literal| literal.literal_source(self.source))
                            .map(ObjectName::new)
                            .collect();
                        self.calls.push(PackageCall::Declaration {
                            bytes,
                            name: ObjectName::new(name),
                            exported_packages,
                            import_slot: PackageImportSlot::of_declaration(call, self.source),
                        });
                    }
                } else if head == PACKAGE_CLOSER {
                    if let Some(name) = argument.literal_source(self.source) {
                        self.calls.push(PackageCall::Closing {
                            bytes,
                            name: ObjectName::new(name),
                        });
                    }
                } else if let Ok(access) = head.parse::<ExportAccess>() {
                    if let Some(range) = self.source.range_for_syntax(argument) {
                        self.calls.push(PackageCall::Export {
                            start: range.start,
                            exports: self.exported_symbols(argument, access),
                        });
                    }
                }
            }
        }
        visit::visit_expr_binary(self, call);
    }

    fn visit_expr_debug(&mut self, debug: &'ast ExprDebug) {
        if matches!(debug.keyword, m2_syn::nodes::DebugKeyword::Test(_)) {
            if let Some(body @ Expr::Literal(Literal::RawString(_))) = debug.expr.as_deref() {
                if let (Some(range), Some(body)) = (
                    self.source.range_for_syntax(debug),
                    body.literal_content_bytes(self.source),
                ) {
                    self.calls.push(PackageCall::Test {
                        start: range.start,
                        body,
                    });
                }
            }
        }
        visit::visit_expr_debug(self, debug);
    }
}

#[cfg(test)]
mod tests {
    use super::SourcePackages;
    use crate::node_metadata::SyntaxSnapshot;
    use crate::source::DocumentSource;

    fn packages(text: &str) -> SourcePackages {
        let mut source = DocumentSource::new(text.to_string());
        let tree = SyntaxSnapshot::parse(text, None);
        source.register_syntax(&tree);
        SourcePackages::collect(&tree, &source)
    }

    #[test]
    fn reads_sections_exports_and_tests() {
        let packages = packages(concat!(
            "newPackage(\"Pkg\", Version => \"0.1\", PackageExports => {\"Graphs\"})\n",
            "export {\"pub\", \"Syn\" => \"pub\"}\n",
            "exportMutable \"counter\"\n",
            "pub = x -> x\n",
            "TEST ///\nassert(pub 1 == 1)\n///\n",
            "endPackage \"Pkg\"\n",
            "TEST ///after///\n",
        ));
        let [package] = packages.declarations() else {
            panic!("one package expected");
        };
        assert_eq!(package.name.name(), "Pkg");
        assert_eq!(
            package.section.end.line, 7,
            "the section ends at endPackage"
        );
        assert_eq!(
            package
                .exports
                .iter()
                .map(|export| (export.name.name(), export.definition.name()))
                .collect::<Vec<_>>(),
            [("pub", "pub"), ("Syn", "pub"), ("counter", "counter")]
        );
        assert_eq!(package.exported_packages.len(), 1);
        let [test] = packages.tests() else {
            panic!("only the TEST inside the section is registered");
        };
        assert_eq!(test.fragments[0].range.start.line, 4);
    }

    #[test]
    fn an_unclosed_section_runs_to_the_next_declaration() {
        let packages = packages("newPackage \"A\"\nendPackage \"B\"\nnewPackage \"B\"\n");
        let [first, second] = packages.declarations() else {
            panic!("two packages expected");
        };
        assert_eq!(first.section.end, second.section.start);
        assert_eq!(
            second.section.end.line, 3,
            "the last section runs to the end"
        );
    }
}
