//! Versioned document snapshots that combine source text, parse tree, and
//! analysis for LSP requests.

use crate::analysis::{Analysis, BindingView, FunctionInfo, MethodInstallation};
use crate::builtin_index::{ObjectData, Record};
use crate::diagnostics::suppression::{DiagnosticSuppressions, DIRECTIVE_MARKER, LINE_COMMENT};
use crate::diagnostics::{self, LiveUpdate, M2Diagnostic};
use crate::documentation::{
    collect_documentation, DocumentationBlock, DocumentationIndex, DocumentationSnippet,
};
use crate::file_load::FileLoad;
use crate::init_file::InitFileDirective;
use crate::node_metadata::SyntaxSnapshot;
use crate::object_hierarchy::{HierarchyObject, NamespaceId};
use crate::object_registry::{ObjectId, ObjectKnowledge, ObjectName, ObjectRegistry};
use crate::package_documentation::{PackageDocumentation, TagMention};
use crate::package_index::{collect_imported_packages_in_tree, PackageImport, SourceResolver};
use crate::source::{ByteRange, DocumentSource, SourceNavigation, SymbolMention, SyntaxSource};
use crate::source_package::{
    PackageDeclaration, PackageExport, PackageSessionCode, SourcePackages,
};
use crate::string_literal::LiteralSource;
use crate::syntax::{
    AssignmentSyntax, AssignmentTarget, BindingReferences, CursorSyntax, ExpressionSyntax,
    QuotedNames,
};
use crate::typesystem::{CoreType, TypeKnowledge};
use m2_syn::nodes::{Expr, ExprAssign, Symbol};
use m2_syn::visit::{self, Visit};
use std::collections::HashMap;
use std::iter;
use std::ops::BitOr;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use tower_lsp::lsp_types::{
    Position, Range as TextRange, SymbolKind, TextDocumentContentChangeEvent, Url,
};

/// Collects the contents of package-name literals identified by analysis.
struct PackageMentionCollector<'a> {
    /// Coordinates of the current syntax revision.
    source: &'a DocumentSource,
    /// Full literal ranges classified as package names.
    namespace_strings: &'a std::collections::HashSet<ByteRange>,
    /// Package-name contents in source order.
    mentions: Vec<SymbolMention>,
}

impl<'ast> Visit<'ast> for PackageMentionCollector<'_> {
    fn visit_expr(&mut self, expression: &'ast Expr) {
        if self
            .source
            .syntax_bytes(expression)
            .is_some_and(|bytes| self.namespace_strings.contains(&bytes))
        {
            if let Some(bytes) = expression.literal_content_bytes(self.source) {
                self.mentions
                    .push(SymbolMention::new(self.source.span_for_bytes(bytes)));
            }
        }
        visit::visit_expr(self, expression);
    }
}

/// Collects function literals and their enclosing parentheses.
struct LambdaRanges<'a> {
    /// Revision-specific source coordinates.
    source: &'a DocumentSnapshot,
    /// Ranges of function values.
    ranges: Vec<TextRange>,
}

impl<'ast> Visit<'ast> for LambdaRanges<'_> {
    fn visit_expr(&mut self, expression: &'ast Expr) {
        if matches!(expression.unparenthesized(), Some(Expr::Function(_))) {
            self.ranges.extend(self.source.range_for_syntax(expression));
        }
        visit::visit_expr(self, expression);
    }
}

/// What a document's analysis starts from.
#[derive(Debug, Clone, Copy)]
enum AnalysisBasis<'a> {
    /// Nothing: the whole text is analyzed, its objects in the namespace,
    /// or in a new one for a source analyzed the first time.
    Fresh(Option<u64>),
    /// The analysis of the previous revision, whose first `unchanged` bytes
    /// hold the same cells: only the cells after them are analyzed again.
    Revision {
        /// The analysis of the previous revision.
        previous: &'a Analysis,
        /// The length of the text both revisions share as the same cells.
        unchanged: usize,
    },
}

impl AnalysisBasis<'_> {
    /// The length of the text kept from the previous revision, for a revision.
    fn unchanged(self) -> Option<usize> {
        match self {
            Self::Fresh(_) => None,
            Self::Revision { unchanged, .. } => Some(unchanged),
        }
    }
}

/// One immutable source, syntax, and semantic-analysis snapshot served to LSP
/// requests.
#[derive(Debug)]
pub struct DocumentSnapshot {
    /// The properties the file's location implies, whatever its text declares.
    implied_properties: FileProperties,
    /// The implied properties with those the text declares.
    properties: FileProperties,
    /// The text, with the positions of the parse tree it is analyzed from.
    source: DocumentSource,
    /// The parse tree of the text, kept for incremental reparsing.
    tree: SyntaxSnapshot,
    /// Bindings, scopes, inferred types and method installations of the text,
    /// shared with the job analyzing the next revision.
    analysis: Arc<Analysis>,
    /// The findings of the analysis and of the package sessions, before
    /// settings and suppressions filter them.
    diagnostics: Vec<M2Diagnostic>,
    /// The packages loaded in the session: the provider's, with those the
    /// document imports, each from where its import takes effect.
    object_registry: ObjectRegistry,
    /// The documentation comments and the bindings they document.
    documentation: DocumentationIndex,
    /// Names mentioned outside code, in documentation links and export lists,
    /// sorted by position.
    symbol_mentions: Vec<SymbolMention>,
    /// Package names in strings that load packages, such as `"Graphs"` in
    /// `needsPackage "Graphs"`.
    package_mentions: Vec<SymbolMention>,
    /// The packages the document imports, each from where its import takes
    /// effect.
    imported_packages: Vec<PackageImport>,
    /// The `load`, `needs` and `input` calls of the document.
    file_loads: Vec<FileLoad>,
    /// The packages the document declares with `newPackage`, with their exports
    /// and TEST blocks.
    packages: SourcePackages,
    /// The package documentation the document writes with `doc` and `document`.
    package_documentation: PackageDocumentation,
    /// The diagnostics the document's `disable` directives hide.
    diagnostic_suppressions: DiagnosticSuppressions,
    /// The comment selecting the init file the document starts with.
    init_file_directive: Option<InitFileDirective>,
    /// The TEST blocks and documentation examples, each analyzed as the session
    /// that runs it, analyzed on first use.
    package_sessions: OnceLock<Vec<PackageSession>>,
    /// The package sessions of the previous snapshot, whose analyses unchanged
    /// sessions reuse.
    previous_sessions: Mutex<Vec<PackageSession>>,
    /// The registry the document's session starts with, as the workspace
    /// last linked it: the init file, and the source facts of the files it
    /// loads. A revision of the text is analyzed against it again, so typing
    /// never waits for the workspace.
    session_start: ObjectRegistry,
    /// The packages and source facts a package session starts from: the
    /// provider's, without an init file. A session keeps only the source facts
    /// its package exports.
    session_knowledge: ObjectRegistry,
}

/// File-wide analysis properties, declared in source comments or implied by
/// where the file is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FileProperties {
    /// Implementation code starts without the session's preloaded packages.
    pub primary_code: bool,
}

impl FileProperties {
    /// The directive command declaring a file primary code.
    const PRIMARY_CODE_COMMAND: &str = "primaryCode";

    /// The properties declared by the retained directive comments.
    fn collect(syntax: &SyntaxSnapshot) -> Self {
        Self {
            primary_code: syntax
                .cells()
                .iter()
                .flat_map(|cell| cell.trivia())
                .filter(|comment| comment.kind() == m2_syn::CommentKind::Line)
                .flat_map(|comment| comment.text().lines())
                .any(|line| {
                    line.trim_start_matches([' ', '\t'])
                        .strip_prefix(LINE_COMMENT)
                        .and_then(|body| body.trim_start().strip_prefix(DIRECTIVE_MARKER))
                        .is_some_and(|body| body.trim() == Self::PRIMARY_CODE_COMMAND)
                }),
        }
    }

    /// The properties the location of `uri` implies: primary code for the
    /// files `sources` takes for implementing the library.
    pub fn implied_by_location(uri: &Url, sources: &SourceResolver) -> Self {
        Self {
            primary_code: uri
                .to_file_path()
                .is_ok_and(|path| sources.is_primary_code_file(&path)),
        }
    }

    /// The comment declaring a file primary code, as a quick fix writes it.
    pub fn primary_code_directive() -> String {
        format!(
            "{LINE_COMMENT} {DIRECTIVE_MARKER} {}",
            Self::PRIMARY_CODE_COMMAND
        )
    }
}

/// Every property either side has.
impl BitOr for FileProperties {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self {
            primary_code: self.primary_code || other.primary_code,
        }
    }
}

/// Code run in a separate session that loaded its package — a TEST block,
/// as `check` runs it, or the examples of a documentation node, as
/// `installPackage` runs them — analyzed as that session: the code alone,
/// seeing the package only through its exports. Its snapshot shares the
/// document's LSP positions, so whatever it answers for the code holds in the
/// document as is.
#[derive(Debug, Clone)]
pub struct PackageSession {
    /// The code and the package whose exports it sees.
    pub code: PackageSessionCode,
    /// The registry the session starts with: the package's exports and the
    /// packages it exports along.
    pub knowledge: ObjectRegistry,
    /// The code analyzed on its own.
    pub snapshot: Arc<DocumentSnapshot>,
}

impl SourceNavigation for DocumentSnapshot {
    fn source(&self) -> &DocumentSource {
        &self.source
    }
}

impl SyntaxSource for DocumentSnapshot {
    fn syntax(&self) -> &SyntaxSnapshot {
        &self.tree
    }
}

/// The common first step of every reference / highlight / rename request: the
/// source occurrence under the cursor together with its scope-aware binding.
/// The occurrence may be a CST symbol or a [`SymbolMention`].
/// Resolved once per request and threaded through downstream collection.
#[derive(Debug, Clone, Copy)]
pub struct TargetSymbol<'a> {
    /// The name as written.
    pub name: &'a str,
    /// Where the occurrence is.
    pub range: TextRange,
    /// The binding the occurrence refers to.
    pub symbol: BindingView<'a>,
}

impl DocumentSnapshot {
    /// The snapshot of `text` analyzed against `knowledge_provider`, for a file
    /// whose location implies nothing; `None` when the grammar cannot be
    /// loaded or parsing fails.
    pub fn from_text(text: String, knowledge_provider: &ObjectRegistry) -> Option<Self> {
        Self::from_text_with_implied_properties(text, knowledge_provider, FileProperties::default())
    }

    /// The snapshot of `text` in a file whose location implies
    /// `implied_properties`.
    pub fn from_text_with_implied_properties(
        text: String,
        knowledge_provider: &ObjectRegistry,
        implied_properties: FileProperties,
    ) -> Option<Self> {
        Self::from_text_in_namespace(text, knowledge_provider, implied_properties, None)
    }

    /// The snapshot of `text`, a revision of the source whose objects live in
    /// `namespace`, or of a source analyzed the first time when it is `None`.
    pub fn from_text_in_namespace(
        text: String,
        knowledge_provider: &ObjectRegistry,
        implied_properties: FileProperties,
        namespace: Option<u64>,
    ) -> Option<Self> {
        let source = DocumentSource::new(text);
        let mut parsing = crate::telemetry::Timing::start(
            "document.parse",
            serde_json::json!({"source_bytes": source.text().len(), "incremental": false}),
        );
        let tree = SyntaxSnapshot::parse(source.text(), None);
        let reparsed = tree.changed_ranges().len();
        parsing.record("reparsed_cells", reparsed);
        parsing.record("reused_cells", tree.cells().len().saturating_sub(reparsed));
        drop(parsing);
        Some(Self::analyze(
            source,
            tree,
            knowledge_provider,
            Vec::new(),
            true,
            implied_properties,
            AnalysisBasis::Fresh(namespace),
        ))
    }

    /// A saved library file needed for navigation. Documentation examples and
    /// TEST sessions belong to the opened document, not the navigation cache.
    pub(crate) fn from_text_for_navigation(
        text: String,
        knowledge: &ObjectRegistry,
    ) -> Option<Self> {
        let source = DocumentSource::new(text);
        let mut parsing = crate::telemetry::Timing::start(
            "document.parse",
            serde_json::json!({"source_bytes": source.text().len(), "incremental": false}),
        );
        let tree = SyntaxSnapshot::parse(source.text(), None);
        let reparsed = tree.changed_ranges().len();
        parsing.record("reparsed_cells", reparsed);
        parsing.record("reused_cells", tree.cells().len().saturating_sub(reparsed));
        drop(parsing);
        Some(Self::analyze(
            source,
            tree,
            knowledge,
            Vec::new(),
            false,
            FileProperties::default(),
            AnalysisBasis::Fresh(None),
        ))
    }

    /// Analyze `source`, parsed as `tree`, against the packages
    /// `knowledge_provider` has loaded plus those the source imports, then
    /// the code of each of its package sessions against the same packages
    /// plus the session's, reusing the analysis of the unchanged
    /// `previous_sessions`. The file is analyzed with `implied_properties`
    /// and those its directive comments declare, from `basis`. A `full`
    /// analysis runs the whole-document checks and the package sessions.
    fn analyze(
        source: DocumentSource,
        tree: SyntaxSnapshot,
        knowledge_provider: &ObjectRegistry,
        previous_sessions: Vec<PackageSession>,
        full: bool,
        implied_properties: FileProperties,
        basis: AnalysisBasis<'_>,
    ) -> Self {
        let mut source = source;
        source.register_syntax(&tree);
        let typed_ast = &tree;
        let properties = implied_properties | FileProperties::collect(typed_ast);
        let imported_packages = collect_imported_packages_in_tree(typed_ast, &source);
        let file_loads = FileLoad::collect(typed_ast, &source);
        let baseline = if properties.primary_code {
            knowledge_provider.without_prelude()
        } else {
            knowledge_provider.clone()
        };
        let knowledge = baseline.with_imports(&imported_packages);
        let analysis_timing = crate::telemetry::Timing::start(
            "document.analysis",
            serde_json::json!({"source_bytes": source.text().len(), "full": full}),
        );
        let analysis = match basis {
            AnalysisBasis::Fresh(namespace) => {
                Analysis::new_in_namespace(typed_ast, &source, &knowledge, namespace)
            }
            AnalysisBasis::Revision {
                previous,
                unchanged,
            } => previous.revised(unchanged, typed_ast, &source, &knowledge),
        };
        drop(analysis_timing);
        let documentation_timing = crate::telemetry::Timing::start(
            "document.documentation",
            serde_json::json!({"source_bytes": source.text().len()}),
        );
        let packages = SourcePackages::collect(typed_ast, &source);
        let package_documentation = PackageDocumentation::collect(typed_ast, &source, &packages);
        let diagnostic_suppressions = DiagnosticSuppressions::collect(typed_ast, &source);
        let init_file_directive = InitFileDirective::collect(typed_ast, &source);
        drop(documentation_timing);
        let diagnostics_timing = crate::telemetry::Timing::start(
            "document.diagnostics",
            serde_json::json!({"source_bytes": source.text().len()}),
        );
        let diagnostics = diagnostics::collect(
            diagnostics::DiagnosticInputs {
                primary_code: properties.primary_code,
                analysis: &analysis,
                syntax: typed_ast,
                source: &source,
                knowledge: &knowledge,
                packages: &packages,
                documentation: &package_documentation,
            },
            !full,
            basis
                .unchanged()
                .map(|unchanged| LiveUpdate::after(&source, unchanged)),
        );
        drop(diagnostics_timing);
        let documentation_timing = crate::telemetry::Timing::start(
            "document.attached_documentation",
            serde_json::json!({"source_bytes": source.text().len()}),
        );
        let mut documentation = collect_documentation(&source, typed_ast, &analysis);
        documentation.extend_blocks(package_documentation.documentation_blocks(&analysis));
        let mut symbol_mentions = documentation
            .references()
            .iter()
            .chain(
                packages
                    .declarations()
                    .iter()
                    .flat_map(|declaration| declaration.export_mentions()),
            )
            .cloned()
            .chain(package_documentation.mentions())
            .collect::<Vec<_>>();
        symbol_mentions.sort_by_key(SymbolMention::byte_span);
        symbol_mentions.dedup_by_key(|mention| mention.byte_span());
        let namespace_strings = analysis
            .source_semantic_tokens()
            .iter()
            .filter(|token| {
                matches!(
                    token.source_role,
                    Some(crate::semantic_token::SourceSemanticRole::NamespaceArgument)
                )
            })
            .map(|token| token.span.bytes())
            .collect::<std::collections::HashSet<_>>();
        let mut package_collector = PackageMentionCollector {
            source: &source,
            namespace_strings: &namespace_strings,
            mentions: Vec::new(),
        };
        typed_ast.visit(&mut package_collector);
        let package_mentions = package_collector.mentions;
        drop(documentation_timing);
        let mut snapshot = Self {
            implied_properties,
            properties,
            source,
            tree,
            analysis: Arc::new(analysis),
            diagnostics,
            object_registry: knowledge,
            documentation,
            symbol_mentions,
            package_mentions,
            imported_packages,
            file_loads,
            packages,
            package_documentation,
            diagnostic_suppressions,
            init_file_directive,
            package_sessions: OnceLock::new(),
            previous_sessions: Mutex::new(previous_sessions),
            // `check` and `installPackage` run the code with `-q`, which
            // skips the init file.
            session_knowledge: knowledge_provider.without_init_file(),
            session_start: knowledge_provider.clone(),
        };
        if full {
            let _timing = crate::telemetry::Timing::start(
                "document.package_sessions",
                serde_json::json!({"source_bytes": snapshot.text().len()}),
            );
            let session_diagnostics = snapshot
                .package_sessions()
                .iter()
                // Examples remain analyzed for editor features, but only TEST
                // sessions contribute diagnostics to the containing document.
                .filter(|session| snapshot.packages.tests().contains(&session.code))
                .flat_map(|session| session.snapshot.diagnostics.iter().cloned())
                .collect::<Vec<_>>();
            snapshot.diagnostics.extend(session_diagnostics);
        }
        snapshot
    }

    /// Prepares save-time work using retained syntax, without holding a document lock.
    pub fn save_job(&self, knowledge: ObjectRegistry) -> impl FnOnce() -> Self + Send + 'static {
        let source = self.source.clone();
        let tree = self.tree.clone();
        let previous = self.reusable_sessions();
        let implied_properties = self.implied_properties;
        let namespace = Some(self.analysis.source_namespace());
        move || {
            Self::analyze(
                source,
                tree,
                &knowledge,
                previous,
                true,
                implied_properties,
                AnalysisBasis::Fresh(namespace),
            )
        }
    }

    /// Prepares the analysis of `source`, the text after an edit, without
    /// holding a document lock. It reparses incrementally and analyzes and
    /// checks again only the edited cell and the cells after it, as
    /// [`Analysis::revised`] and [`LiveUpdate`] select, against the session
    /// start the document was analyzed with, unless the edit changed the file
    /// properties.
    pub fn revision_job(&self, source: DocumentSource) -> impl FnOnce() -> Self + Send + 'static {
        let previous_tree = self.tree.clone();
        let previous_analysis = Arc::clone(&self.analysis);
        let previous_diagnostics = self.diagnostics.clone();
        let previous_sessions = self.reusable_sessions();
        let previous_properties = self.properties;
        let implied_properties = self.implied_properties;
        let session_start = self.session_start.clone();
        move || {
            let mut parsing = crate::telemetry::Timing::start(
                "document.parse",
                serde_json::json!({"source_bytes": source.text().len(), "incremental": true}),
            );
            let tree = SyntaxSnapshot::parse(source.text(), Some(&previous_tree));
            let reparsed = tree.changed_ranges().len();
            let unchanged = tree.unchanged_prefix(&previous_tree);
            parsing.record("reparsed_cells", reparsed);
            parsing.record("reused_cells", tree.cells().len().saturating_sub(reparsed));
            parsing.record("unchanged_bytes", unchanged);
            drop(parsing);
            if implied_properties | FileProperties::collect(&tree) != previous_properties {
                return Self::analyze(
                    source,
                    tree,
                    &session_start,
                    Vec::new(),
                    true,
                    implied_properties,
                    AnalysisBasis::Fresh(Some(previous_analysis.source_namespace())),
                );
            }
            let mut revision = Self::analyze(
                source,
                tree,
                &session_start,
                previous_sessions,
                false,
                implied_properties,
                AnalysisBasis::Revision {
                    previous: &previous_analysis,
                    unchanged,
                },
            );
            // The previous findings the update did not check again still hold;
            // positions before the first change are the same in both revisions.
            let update = LiveUpdate::after(&revision.source, unchanged);
            revision
                .diagnostics
                .extend(previous_diagnostics.into_iter().filter(|diagnostic| {
                    diagnostic.rule.code != diagnostics::catalog::UNUSED_BINDING.code
                        && !update.rechecks_finding(&diagnostic.finding)
                }));
            revision
        }
    }

    /// The package sessions a successor snapshot reuses: those analyzed, or
    /// else those this snapshot inherited.
    fn reusable_sessions(&self) -> Vec<PackageSession> {
        self.package_sessions.get().cloned().unwrap_or_else(|| {
            self.previous_sessions
                .lock()
                .expect("session cache lock")
                .clone()
        })
    }

    /// Analyze the document again if its location now implies other
    /// properties, as when the configured primary code directories change.
    /// Returns whether it was analyzed again.
    pub fn imply_properties(
        &mut self,
        implied_properties: FileProperties,
        knowledge_provider: &ObjectRegistry,
    ) -> bool {
        if implied_properties == self.implied_properties {
            return false;
        }
        let previous_sessions = self.take_sessions();
        *self = Self::analyze(
            self.source.clone(),
            self.tree.clone(),
            knowledge_provider,
            previous_sessions,
            true,
            implied_properties,
            AnalysisBasis::Fresh(Some(self.analysis.source_namespace())),
        );
        true
    }

    /// Analyze the document again if `knowledge_provider` starts its
    /// session with another init file than the one it was analyzed with, as
    /// when its directive or the settings select another, or the file
    /// changed. Returns whether it was analyzed again.
    pub fn restart_session(&mut self, knowledge_provider: &ObjectRegistry) -> bool {
        if knowledge_provider.same_session_start(&self.session_start) {
            return false;
        }
        let previous_sessions = self.take_sessions();
        *self = Self::analyze(
            self.source.clone(),
            self.tree.clone(),
            knowledge_provider,
            previous_sessions,
            true,
            self.implied_properties,
            AnalysisBasis::Fresh(Some(self.analysis.source_namespace())),
        );
        true
    }

    /// Take the package sessions out of the snapshot for reuse by its
    /// successor: those analyzed, or else those it inherited.
    fn take_sessions(&mut self) -> Vec<PackageSession> {
        std::mem::take(&mut self.package_sessions)
            .into_inner()
            .unwrap_or_else(|| {
                std::mem::take(
                    self.previous_sessions
                        .get_mut()
                        .expect("session cache lock"),
                )
            })
    }

    /// Apply the client's `changes` in order and analyze the result as
    /// [`Self::revision_job`] does. `None` when a change range lies outside
    /// the text.
    pub fn apply_changes(&mut self, changes: &[TextDocumentContentChangeEvent]) -> Option<()> {
        let source = self.source.edited(changes)?;
        if source.text() != self.text() {
            *self = self.revision_job(source)();
        }
        Some(())
    }

    /// The text analyzed.
    pub fn text(&self) -> &str {
        SourceNavigation::text(self)
    }

    /// The registry the document's session started with, before its own
    /// imports: what the workspace linked it with.
    pub fn session_start(&self) -> &ObjectRegistry {
        &self.session_start
    }

    /// The packages loaded in the document's session, its imports included, and
    /// the init file it started with.
    pub fn object_registry(&self) -> &ObjectRegistry {
        &self.object_registry
    }

    /// The file properties analysis used: those implied by the location with
    /// those the directives declare.
    pub fn properties(&self) -> FileProperties {
        self.properties
    }

    /// The semantic analysis of the text.
    pub fn analysis(&self) -> &Analysis {
        &self.analysis
    }

    /// Every finding of the analysis and the package sessions, before settings
    /// and suppressions filter them.
    pub fn diagnostics(&self) -> &[M2Diagnostic] {
        &self.diagnostics
    }

    /// What the document's directive comments silence.
    /// The comment selecting the init file the document starts with.
    pub fn init_file_directive(&self) -> Option<&InitFileDirective> {
        self.init_file_directive.as_ref()
    }

    /// The diagnostics the document's `disable` directives hide.
    pub fn diagnostic_suppressions(&self) -> &DiagnosticSuppressions {
        &self.diagnostic_suppressions
    }

    /// The packages the document imports, each from where it takes effect.
    pub fn imported_packages(&self) -> &[PackageImport] {
        &self.imported_packages
    }

    /// The files the document runs with `load`/`needs`/`input`, in source
    /// order.
    pub fn file_loads(&self) -> &[FileLoad] {
        &self.file_loads
    }

    /// The load whose file name contains `position`.
    pub fn file_load_at(&self, position: Position) -> Option<&FileLoad> {
        self.file_loads
            .iter()
            .find(|load| load.names_file_at(position))
    }

    /// The packages the document declares.
    pub fn packages(&self) -> &SourcePackages {
        &self.packages
    }

    /// The package documentation the document writes.
    pub fn package_documentation(&self) -> &PackageDocumentation {
        &self.package_documentation
    }

    /// The documentation tag the cursor at `position` is on, unless it is on
    /// a name the tag holds that names a definition: the `f` of `(f, ZZ)`, or
    /// the string `"f"`, navigate as `f`. A title, the brackets and commas of
    /// a key, and a name nothing defines navigate as the tag.
    pub fn documentation_tag_at(&self, position: Position) -> Option<&TagMention> {
        let mention = self.package_documentation.tag_mention_at(position)?;
        let names_definition = self
            .symbol_occurrence_at(position)
            .is_some_and(|(name, _)| {
                self.source_symbol_at(name, position).is_some()
                    || self
                        .object_registry()
                        .object_id_at(&ObjectName::new(name), position)
                        .is_some()
            });
        (!names_definition).then_some(mention)
    }

    /// The code the document runs in package sessions — its TEST blocks and
    /// its documentation examples — each analyzed on its own.
    pub fn package_sessions(&self) -> &[PackageSession] {
        self.package_sessions.get_or_init(|| {
            let code = self
                .packages
                .tests()
                .iter()
                .chain(self.package_documentation.example_sessions())
                .collect::<Vec<_>>();
            let registries = self
                .packages
                .declarations()
                .iter()
                .map(|package| {
                    (
                        Some(package.name.clone()),
                        self.package_session_registry(package),
                    )
                })
                .chain(iter::once((
                    None,
                    self.session_knowledge.without_source_context(),
                )))
                .collect();
            let previous =
                std::mem::take(&mut *self.previous_sessions.lock().expect("session cache lock"));
            PackageSession::analyze_all(&code, &self.source, &registries, previous)
        })
    }

    /// The registry a session that loaded `package` starts with: the globals
    /// the package exports, whether this file or one it loads defines them,
    /// and the packages it exports along, all visible from the start.
    fn package_session_registry(&self, package: &PackageDeclaration) -> ObjectRegistry {
        let exports = package
            .exports
            .iter()
            .filter_map(|export| Some((self.exported_record(package, export)?, pos!())))
            .collect();
        let exported_packages = package
            .exported_packages
            .iter()
            .map(|exported| PackageImport {
                package: exported.clone(),
                effective_from: pos!(),
            })
            .collect::<Vec<_>>();
        self.session_knowledge
            .with_source_context(exports)
            .with_imports(&exported_packages)
    }

    /// The record of the global `export` stands for, named as `export` shows
    /// it to the sessions that load `package`: the definition the package
    /// ends with in this file, else one in a file the file loads, else the
    /// bare symbol the export itself creates, as `export {"Highlight"}` makes
    /// `Spectral$Highlight` for an option name nothing assigns.
    fn exported_record(
        &self,
        package: &PackageDeclaration,
        export: &PackageExport,
    ) -> Option<Record> {
        let owner = self.package_object(package)?;
        let end = package.section.end;
        let own = self.analysis.visible_source_binding_at(
            export.definition.name(),
            end,
            &self.object_registry.at(end),
        );
        if let Some(binding) = own {
            let object = HierarchyObject {
                package: Some(owner.clone()),
                ..HierarchyObject::of_binding(self, binding, NamespaceId::Package(owner), None)
            };
            return Some(object.record(
                export.name.clone(),
                &self.object_registry,
                &HashMap::new(),
            ));
        }
        let mut record = match self
            .session_knowledge
            .get_record(&export.definition)
            .filter(|record| self.session_knowledge.is_source_object(&record.id))
        {
            Some(loaded) => loaded.clone(),
            None => Record::from_source(
                ObjectId::new(format!(
                    "{}${}",
                    package.name.name(),
                    export.definition.name()
                )),
                export.definition.clone(),
                CoreType::Symbol.object_name(),
                self.object_registry
                    .resolve_type_id(&CoreType::Symbol.object_name()),
                owner,
                ObjectData::Plain,
            ),
        };
        record.name = export.name.clone();
        Some(record)
    }

    /// The package object `newPackage` binds the name of `package` to.
    pub fn package_object(&self, package: &PackageDeclaration) -> Option<ObjectId> {
        let binding = self.analysis.binding_states().find(|binding| {
            binding.name == package.name
                && binding.state.presentation_kind == SymbolKind::NAMESPACE
                && package.contains(binding.state.span.start)
        })?;
        Some(self.analysis.binding_object_id(binding))
    }

    /// The package session whose code contains `position`, which answers for
    /// it in place of the document.
    pub fn package_session_at(&self, position: Position) -> Option<&PackageSession> {
        if !self
            .packages
            .tests()
            .iter()
            .chain(self.package_documentation.example_sessions())
            .any(|code| code.contains(position))
        {
            return None;
        }
        self.package_sessions()
            .iter()
            .find(|session| session.code.contains(position))
    }

    /// The binding of the name at `position`, in code or in a mention.
    pub fn binding_at_position(&self, position: Position) -> Option<BindingView<'_>> {
        if let Some(mention) = self.symbol_mention_at(position) {
            return self.mention_symbol(&mention);
        }
        let symbol = self.reference_symbol_at(position)?.symbol;
        self.source_binding_at(symbol.text(), position)
    }

    /// The binding `name` resolves to at `position`, if the session sees it
    /// there.
    pub fn source_binding_at(&self, name: &str, position: Position) -> Option<BindingView<'_>> {
        self.analysis
            .visible_source_binding_at(name, position, &self.object_registry.at(position))
    }

    /// The binding a later assignment of `name` gives it, for a use at
    /// `position` before it, as in a function body run only after the
    /// assignment.
    pub fn future_assignment_binding_at(
        &self,
        name: &str,
        position: Position,
    ) -> Option<BindingView<'_>> {
        self.analysis
            .future_assignment_binding_at(name, position)
            .filter(|binding| {
                Analysis::source_binding_is_visible(*binding, &self.object_registry.at(position))
            })
    }

    /// The binding `name` resolves to at `position`, as
    /// [`Self::source_binding_at`].
    pub fn source_symbol_at(&self, name: &str, position: Position) -> Option<BindingView<'_>> {
        self.source_binding_at(name, position)
    }

    /// The names quotes turn into `Symbol` objects, with their ranges, in
    /// source order.
    pub fn quoted_names(&self) -> Vec<(&str, TextRange)> {
        let mut quoted = QuotedNames::default();
        self.syntax().visit(&mut quoted);
        quoted
            .0
            .into_iter()
            .filter_map(|symbol| Some((symbol.text(), self.range_for_syntax(symbol)?)))
            .collect()
    }

    /// The name at `position` with its range and binding: what references,
    /// highlights and rename start from. A quoted name has none, since it
    /// does not read the binding.
    pub fn target_symbol_at(&self, position: Position) -> Option<TargetSymbol<'_>> {
        if self
            .quoted_names()
            .iter()
            .any(|(_, range)| range.start <= position && position <= range.end)
        {
            return None;
        }
        let mention = self.symbol_mention_at(position);
        let (name, range) = if let Some(mention) = mention.as_ref() {
            (mention.name(self.text()), mention.range())
        } else {
            let symbol = self.reference_symbol_at(position)?.symbol;
            (symbol.text(), self.range_for_syntax(symbol)?)
        };
        let symbol = if let Some(mention) = mention {
            self.mention_symbol(&mention)?
        } else {
            self.source_symbol_at(name, position)?
        };
        Some(TargetSymbol {
            name,
            range,
            symbol,
        })
    }

    /// Every symbol the document names outside of code, in source order:
    /// documentation links and the names its packages export.
    pub fn symbol_mentions(&self) -> &[SymbolMention] {
        &self.symbol_mentions
    }

    /// Package names in string arguments, kept separate from renameable symbols.
    pub fn package_mentions(&self) -> &[SymbolMention] {
        &self.package_mentions
    }

    /// The package the cursor at `position` names, with the range naming it:
    /// a package-name string, or a symbol that binds a package, or binds
    /// nothing where the document names a package of its spelling by string
    /// or `knowledge` knows one.
    pub fn package_name_at(
        &self,
        position: Position,
        knowledge: &(impl TypeKnowledge + ?Sized),
    ) -> Option<(&str, TextRange)> {
        if let Some(mention) = self
            .package_mentions
            .iter()
            .find(|mention| mention.contains(position))
        {
            return Some((mention.name(self.text()), mention.range()));
        }
        let (name, range) = self.symbol_occurrence_at(position)?;
        let is_package = match self.source_binding_at(name, position) {
            Some(binding) => binding.state.presentation_kind == SymbolKind::NAMESPACE,
            None => {
                self.names_package_by_string(name)
                    || knowledge
                        .get_record(&ObjectName::new(name))
                        .is_some_and(|record| {
                            knowledge.descends_from(&record.class, CoreType::Package)
                        })
            }
        };
        is_package.then_some((name, range))
    }

    /// Whether a package-name string of the document names `name`.
    pub fn names_package_by_string(&self, name: &str) -> bool {
        self.package_mentions
            .iter()
            .any(|mention| mention.name(self.text()) == name)
    }

    /// Every place the document names the package `name`, in source order:
    /// the strings naming it, and its symbol and documentation mentions where
    /// `name` binds the package or nothing.
    pub fn package_name_ranges(&self, name: &str) -> Vec<TextRange> {
        let is_package = |binding: Option<BindingView<'_>>| {
            binding.is_none_or(|binding| binding.state.presentation_kind == SymbolKind::NAMESPACE)
        };
        let mut references = BindingReferences::default();
        self.syntax().visit(&mut references);
        let symbols = references
            .0
            .into_iter()
            .filter(|symbol| symbol.text() == name)
            .filter_map(|symbol| self.range_for_syntax(symbol))
            .filter(|range| is_package(self.source_binding_at(name, range.start)));
        let mentions = self
            .symbol_mentions
            .iter()
            .filter(|mention| mention.name(self.text()) == name)
            .filter(|mention| is_package(self.mention_symbol(mention)))
            .map(SymbolMention::range);
        let mut ranges = self
            .package_mentions
            .iter()
            .filter(|mention| mention.name(self.text()) == name)
            .map(SymbolMention::range)
            .chain(symbols)
            .chain(mentions)
            .collect::<Vec<_>>();
        ranges.sort_by_key(|range| (range.start, range.end));
        ranges.dedup();
        ranges
    }

    /// Comment spans accepted as attached documentation.
    pub fn documentation_comment_ranges(&self) -> &[ByteRange] {
        self.documentation.comment_ranges()
    }

    /// Code examples in attached Markdown documentation.
    pub fn documentation_example_ranges(&self) -> &[ByteRange] {
        self.documentation.example_ranges()
    }

    /// The code snippets of the documentation comments, analyzed with the
    /// document.
    pub fn documentation_snippets(&self) -> &[DocumentationSnippet] {
        self.documentation.snippets()
    }

    #[cfg(test)]
    pub fn documentation_blocks(&self) -> &[DocumentationBlock] {
        self.documentation.blocks()
    }

    /// The statement declaring the state `binding` is in, as written: the
    /// code a hover shows for it. `None` when the declaration is the name
    /// alone, as for a parameter.
    pub fn declaration_code(&self, binding: BindingView<'_>) -> Option<&str> {
        if binding.state.definition_range == binding.state.span {
            return None;
        }
        self.statement_code_at(binding.state.span.start)
    }

    /// The statement installing the method `installation`, as written.
    pub fn installation_code(&self, installation: &MethodInstallation) -> Option<&str> {
        self.statement_code_at(installation.span.start)
    }

    /// The code of the statement at `position`: the innermost assignment
    /// whose target holds it — `x := 1`, not the function body around it —
    /// or else its cell, without the comments around it, which document it
    /// rather than being its code.
    fn statement_code_at(&self, position: Position) -> Option<&str> {
        let byte = self.byte_for_position(position)?;
        let assignment = self
            .enclosing_expressions(position)
            .into_iter()
            .rev()
            .find(|expression| {
                matches!(expression, Expr::Assign(assignment)
                    if self.syntax_bytes(assignment.left.as_ref()).is_some_and(|target| target.contains(&byte)))
            });
        if let Some(assignment) = assignment {
            return self.text().get(self.syntax_bytes(assignment)?);
        }
        self.syntax().cells_at(byte).find_map(|cell| {
            let bytes = self.syntax_bytes(&cell.elems)?;
            bytes
                .contains(&byte)
                .then(|| self.text().get(bytes))
                .flatten()
        })
    }

    /// The documentation comment attached to `binding`.
    pub fn documentation_for_binding(
        &self,
        binding: BindingView<'_>,
    ) -> Option<&DocumentationBlock> {
        self.documentation.for_binding(binding)
    }

    /// The documentation comment attached to the method installation
    /// `installation`.
    pub fn documentation_for_installation(
        &self,
        installation: crate::analysis::MethodInstallationId,
    ) -> Option<&DocumentationBlock> {
        self.documentation.for_installation(installation)
    }

    /// The mention outside code containing `position`.
    pub fn symbol_mention_at(&self, position: Position) -> Option<SymbolMention> {
        self.symbol_mentions
            .iter()
            .find(|mention| mention.contains(position))
            .cloned()
    }

    /// The binding `mention` refers to: the one its name resolves to at its
    /// position, or else the global the name is assigned to anywhere, since a
    /// mention, unlike code, may precede the definition it names.
    pub fn mention_symbol(&self, mention: &SymbolMention) -> Option<BindingView<'_>> {
        self.analysis
            .mention_symbol_at(mention.name(self.text()), mention.range().start)
            .filter(|binding| {
                Analysis::source_binding_is_visible(
                    *binding,
                    &self.object_registry.at(mention.range().start),
                )
            })
    }

    /// The name at `position`, in code or in a mention, with its range.
    pub fn symbol_occurrence_at(&self, position: Position) -> Option<(&str, TextRange)> {
        if let Some(mention) = self.symbol_mention_at(position) {
            return Some((mention.name(self.text()), mention.range()));
        }
        let symbol = self.reference_symbol_at(position)?.symbol;
        Some((symbol.text(), self.range_for_syntax(symbol)?))
    }

    /// The function the name at `position` is bound to.
    pub fn callable_at_position(&self, position: Position) -> Option<&FunctionInfo> {
        let binding = self.binding_at_position(position)?;
        self.analysis.function_for_binding(binding)
    }

    /// The ranges of the values that are functions, `x -> …`, possibly
    /// parenthesized.
    pub fn lambda_value_ranges(&self) -> Vec<TextRange> {
        let mut visitor = LambdaRanges {
            source: self,
            ranges: Vec::new(),
        };
        self.syntax().visit(&mut visitor);
        visitor.ranges
    }

    /// The syntax enclosing `position`: the expressions around it and the
    /// symbol written there.
    pub fn cursor_syntax(&self, position: Position) -> CursorSyntax<'_> {
        let Some(byte) = self.byte_for_position(position) else {
            return CursorSyntax::default();
        };
        CursorSyntax::at(self.syntax().cells_at(byte), byte, self)
    }

    /// The expressions enclosing `position`, outermost first.
    pub fn enclosing_expressions(&self, position: Position) -> Vec<&Expr> {
        self.cursor_syntax(position).expressions
    }

    /// The symbol under the cursor that reads or binds a name; `None` on a
    /// member key, which names itself.
    pub fn reference_symbol_at(&self, position: Position) -> Option<SymbolAt<'_>> {
        let cursor = self.cursor_syntax(position);
        let symbol = cursor.symbol?;
        let expression = cursor
            .innermost()
            .filter(|expression| matches!(expression, Expr::Symbol(written) if std::ptr::eq(written, symbol)));
        let outer =
            &cursor.expressions[..cursor.expressions.len() - usize::from(expression.is_some())];
        let parent = outer.last().copied();
        (!cursor.member_key).then_some(SymbolAt {
            symbol,
            expression,
            parent,
        })
    }

    /// The `:=` installation whose method function the cursor rests on: the
    /// assignment `f ZZ := …` for a cursor on its `f`.
    pub fn installing_assignment_at(&self, position: Position) -> Option<&ExprAssign> {
        let byte = self.byte_for_position(position)?;
        self.enclosing_expressions(position)
            .into_iter()
            .rev()
            .find_map(|expression| {
                let Expr::Assign(assignment) = expression else {
                    return None;
                };
                let parts = assignment.parts();
                let method = match parts.target {
                    AssignmentTarget::Method { method, .. } => method,
                    _ => return None,
                };
                self.syntax_bytes(method)
                    .is_some_and(|bytes| bytes.contains(&byte))
                    .then_some(assignment)
            })
            .filter(|assignment| {
                self.analysis()
                    .installation_for(*assignment, self)
                    .is_some()
            })
    }
}

impl PackageSession {
    /// The sessions running `code`, out of `source`, each analyzed alone
    /// against the registry `registries` holds for its package. A session
    /// whose code, positions, and registry match one of `previous` keeps that
    /// analysis; the others are analyzed in parallel.
    fn analyze_all(
        code: &[&PackageSessionCode],
        source: &DocumentSource,
        registries: &HashMap<Option<ObjectName>, ObjectRegistry>,
        mut previous: Vec<PackageSession>,
    ) -> Vec<PackageSession> {
        let mut sessions = Vec::with_capacity(code.len());
        let mut pending = Vec::new();
        for (ordinal, session_code) in code.iter().copied().enumerate() {
            let isolated_source = session_code.isolated_source(source.text());
            let knowledge = &registries[&session_code.package];
            match previous.iter().position(|session| {
                session.code.package == session_code.package
                    && session.knowledge.same_environment(knowledge)
                    && session.snapshot.text() == isolated_source
            }) {
                Some(unchanged) => {
                    let mut kept = previous.swap_remove(unchanged);
                    kept.code = session_code.clone();
                    sessions.push((ordinal, kept));
                }
                None => pending.push((ordinal, session_code, isolated_source, knowledge)),
            }
        }

        let workers = thread::available_parallelism()
            .map_or(1, usize::from)
            .min(pending.len());
        let queue = Mutex::new(pending.into_iter());
        let analyzed = Mutex::new(Vec::new());
        thread::scope(|scope| {
            for _ in 0..workers {
                thread::Builder::new()
                    .stack_size(crate::RUNTIME_THREAD_STACK_BYTES)
                    .spawn_scoped(scope, || loop {
                        // Taken in its own statement, so the lock is released
                        // before the code is analyzed.
                        let next_code = queue.lock().expect("queue lock").next();
                        let Some((ordinal, session_code, isolated_source, knowledge)) = next_code
                        else {
                            break;
                        };
                        if let Some(session) =
                            Self::analyze(session_code, isolated_source, knowledge)
                        {
                            analyzed
                                .lock()
                                .expect("analyzed lock")
                                .push((ordinal, session));
                        }
                    })
                    .expect("package session analysis worker starts");
            }
        });
        sessions.extend(analyzed.into_inner().expect("analyzed lock"));
        sessions.sort_by_key(|(ordinal, _)| *ordinal);
        sessions.into_iter().map(|(_, session)| session).collect()
    }

    /// `code`, isolated as `isolated_source`, analyzed against `knowledge`.
    fn analyze(
        code: &PackageSessionCode,
        isolated_source: String,
        knowledge: &ObjectRegistry,
    ) -> Option<Self> {
        let snapshot = DocumentSnapshot::from_text(isolated_source, knowledge)?;
        Some(Self {
            code: code.clone(),
            knowledge: knowledge.clone(),
            snapshot: Arc::new(snapshot),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_first_pass_builds_scope_and_binding_graphs() {
        let document = DocumentSnapshot::from_text(
            "outer = 1\nlocalValue := 2\nf = x -> x\nfor i from 0 to 1 do i\n".to_string(),
            &ObjectRegistry::default(),
        )
        .expect("the document should parse");

        assert_eq!(document.analysis.binding_states().count(), 5);
        assert_eq!(document.analysis.scope_count(), 5);
    }

    #[test]
    fn typed_first_pass_handles_new_installations() {
        let source = concat!(
            "M = new Type of BasicList\n",
            "new Type of BasicList from Function := (target, parent, convert) -> hashTable {}\n",
            "new M from (ZZ, ZZ) := (target, left, right) -> {left, right}\n",
            "new M := target -> {}\n",
        );
        let document = DocumentSnapshot::from_text(source.to_string(), &ObjectRegistry::default())
            .expect("the document should parse");

        assert_eq!(document.analysis.scope_count(), 4);
    }

    #[test]
    fn document_keeps_working_when_typed_syntax_rejects_incomplete_source() {
        let document =
            DocumentSnapshot::from_text("value = (\n".to_string(), &ObjectRegistry::default())
                .expect("Tree-sitter should retain an incomplete document");

        assert!(document
            .analysis
            .bindings()
            .any(|binding| binding.name.name() == "value"));
        assert_eq!(document.text(), "value = (\n");
    }

    #[test]
    fn incremental_changes_rebuild_analysis() {
        let mut document =
            DocumentSnapshot::from_text("value = 1\n".to_string(), &ObjectRegistry::default())
                .expect("the document should parse");
        document
            .apply_changes(&[TextDocumentContentChangeEvent {
                range: Some(TextRange::new(Position::new(0, 8), Position::new(0, 9))),
                range_length: None,
                text: "\"text\"".to_string(),
            }])
            .expect("the incremental change should parse");

        let binding = document
            .analysis
            .binding_states()
            .find(|binding| binding.name.name() == "value")
            .expect("the edited binding should be analyzed");
        assert_eq!(
            binding.state.inferred_type,
            Some(crate::typesystem::InferredType::exact("String"))
        );
    }

    #[test]
    fn package_tests_follow_edits_inside_and_around_them() {
        let text = "newPackage \"Pkg\"\nTEST ///\nfirst = 1\n///\nendPackage \"Pkg\"\n";
        let mut document =
            DocumentSnapshot::from_text(text.to_string(), &ObjectRegistry::default())
                .expect("the document should parse");
        let edit = |line, character, text: &str| TextDocumentContentChangeEvent {
            range: Some(TextRange::new(
                Position::new(line, character),
                Position::new(line, character),
            )),
            range_length: None,
            text: text.to_string(),
        };

        document
            .apply_changes(&[edit(4, 17, "\nafter = 2")])
            .expect("an edit after the TEST block should parse");
        assert_eq!(
            document.package_sessions()[0].snapshot.text().trim(),
            "first = 1"
        );

        document
            .apply_changes(&[edit(0, 0, "before = 0\n")])
            .expect("an edit before the TEST block should parse");
        assert_eq!(
            document.package_sessions()[0].code.fragments[0].range.start,
            Position::new(2, 8)
        );

        document
            .apply_changes(&[edit(3, 0, "second = 2\n")])
            .expect("an edit inside the TEST block should parse");
        let test = &document.package_sessions()[0];
        assert!(test
            .snapshot
            .analysis()
            .bindings()
            .any(|binding| binding.name.name() == "second"));
    }
}

#[cfg(test)]
mod snapshot_scheduling_tests {
    use super::*;

    #[test]
    fn batched_changes_and_save_share_unmodified_cell_syntax() {
        let knowledge = ObjectRegistry::default();
        let mut document =
            DocumentSnapshot::from_text("x = 1\ny = 2\n".into(), &knowledge).unwrap();
        let before = document.tree.clone();
        document
            .apply_changes(&[
                TextDocumentContentChangeEvent {
                    range: Some(TextRange::new(pos!(0, 4), pos!(0, 5))),
                    range_length: None,
                    text: String::new(),
                },
                TextDocumentContentChangeEvent {
                    range: Some(TextRange::new(pos!(0, 4), pos!(0, 4))),
                    range_length: None,
                    text: "1234".into(),
                },
            ])
            .unwrap();
        assert_eq!(document.text(), "x = 1234\ny = 2\n");
        assert!(document.tree.cells()[1].shares_parse_with(&before.cells()[1]));
        let saved = document.save_job(knowledge)();
        assert_eq!(saved.tree.cells().len(), document.tree.cells().len());
        assert!(saved
            .tree
            .cells()
            .iter()
            .zip(document.tree.cells())
            .all(|(saved, original)| saved.shares_parse_with(original)));
    }

    #[test]
    fn save_refreshes_document_checks_while_input_keeps_local_checks() {
        let knowledge = ObjectRegistry::default();
        let mut document = DocumentSnapshot::from_text("value = 1\n".into(), &knowledge).unwrap();
        document
            .apply_changes(&[TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: "f = x -> (unused := x; x)\n".into(),
            }])
            .unwrap();
        assert!(!document
            .diagnostics()
            .iter()
            .any(|d| d.rule.code == diagnostics::catalog::UNUSED_BINDING.code));
        let saved = document.save_job(knowledge)();
        assert!(saved
            .diagnostics()
            .iter()
            .any(|d| d.finding.message == "Unused variable unused"));
    }

    #[test]
    fn live_updates_recheck_everything_after_the_edit() {
        let knowledge = ObjectRegistry::load(crate::catalog::test_corpus());
        let mut document = DocumentSnapshot::from_text(
            "-- points\np = method()\np ZZ := n -> n + 1\n".into(),
            &knowledge,
        )
        .unwrap();
        let codomain_lines = |document: &DocumentSnapshot| {
            document
                .diagnostics()
                .iter()
                .filter(|d| d.rule.code == diagnostics::catalog::INSTALL_CODOMAIN_MISSING.code)
                .map(|d| d.finding.range.start.line)
                .collect::<Vec<_>>()
        };
        assert_eq!(codomain_lines(&document), vec![2]);

        document
            .apply_changes(&[TextDocumentContentChangeEvent {
                range: Some(TextRange::new(pos!(0, 9), pos!(0, 9))),
                range_length: None,
                text: " in the plane\n-- and space".into(),
            }])
            .unwrap();
        assert_eq!(
            codomain_lines(&document),
            vec![3],
            "an edit above re-checks the code below it"
        );
    }

    #[test]
    fn live_updates_keep_local_findings_in_the_unchanged_prefix() {
        let knowledge = ObjectRegistry::default();
        let mut document =
            DocumentSnapshot::from_text("x = (1 + )\ny = 2\n".into(), &knowledge).unwrap();
        document
            .apply_changes(&[TextDocumentContentChangeEvent {
                range: Some(TextRange::new(pos!(1, 4), pos!(1, 5))),
                range_length: None,
                text: "3".into(),
            }])
            .unwrap();
        assert!(document
            .diagnostics()
            .iter()
            .any(|d| d.rule.code == diagnostics::catalog::SYNTAX_ERROR.code
                && d.finding.range.start.line == 0));
    }
}

/// A symbol under the cursor, with the expressions around it.
#[derive(Debug, Clone, Copy)]
pub struct SymbolAt<'a> {
    /// The symbol.
    pub symbol: &'a Symbol,
    /// The symbol as an expression, when it is written in expression
    /// position rather than as a parameter or assignment target.
    pub expression: Option<&'a Expr>,
    /// The innermost expression containing the symbol, other than the
    /// symbol itself.
    pub parent: Option<&'a Expr>,
}
