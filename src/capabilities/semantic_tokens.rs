//! LSP encoding of semantic-token candidates registered in document analysis.

mod regex;

use self::regex::RegexTokens;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

use crate::analysis::BindingView;
use crate::document::{DocumentSnapshot, PackageSession};
use crate::documentation::DocumentationSnippet;
use crate::object_registry::{ObjectKnowledge, ObjectName, ObjectRegistry};
use crate::package_documentation::{DocumentationMarkupKind, ItemRole, TextStyle};
use crate::semantic_token::{
    classify_source_semantic_token, local_symbol_semantic_token, CompiledCallableKind,
    M2SemanticToken, M2SemanticTokenModifier, M2SemanticTokenType, SemanticTokenKnowledge,
    SourceSemanticRole, SourceSemanticToken, SourceSemanticTokenContext,
};
use crate::settings::{DefaultLibraryMode, DefaultLibrarySetting, SemanticTokenSettings};
use crate::source::{ByteRange, DocumentSpan, SourceNavigation, SymbolMention, SyntaxSource};
use crate::source_package::CodeFragment;
use crate::string_literal::LiteralSource;
use crate::typesystem::{CoreType, TypeKnowledge};
use crate::workspace_index::{WorkspaceDefinitionKnowledge, WorkspaceIndex, WorkspaceView};
use m2_syn::nodes::ExprDebug;
use m2_syn::visit::{self, Visit};
use tower_lsp::lsp_types::Range as TextRange;
use tower_lsp::lsp_types::*;

/// Collects semantic tokens from the supplied syntax and semantic context.
pub fn collect_semantic_tokens(
    document: &DocumentSnapshot,
    builtins: &ObjectRegistry,
    workspace_index: &WorkspaceIndex,
    uri: &Url,
    settings: &SemanticTokenSettings,
    augments_syntax_tokens: bool,
) -> Vec<SemanticToken> {
    let classifier = SemanticTokenClassifier {
        document,
        builtins,
        workspace_index: &WorkspaceView::Document(workspace_index),
        settings,
        uri,
    };
    let session_workspace = WorkspaceView::PackageSession(workspace_index);
    let session_classifiers = document
        .package_sessions()
        .iter()
        .map(|session| SessionTokenClassifier {
            session,
            classifier: SemanticTokenClassifier {
                document: &session.snapshot,
                builtins: session.snapshot.object_registry(),
                workspace_index: &session_workspace,
                settings,
                uri,
            },
        })
        .collect::<Vec<_>>();
    let mut string_spans = classifier.export_spans();
    string_spans.extend(classifier.documentation_spans());
    string_spans.sort_by_key(|span| span.bytes().start);
    let mut emitter = SemanticTokenEmitter::new(document, settings);

    for source_token in document.analysis().source_semantic_tokens() {
        if emitter.emit_embedded_tokens(
            source_token,
            &session_classifiers,
            &string_spans,
            augments_syntax_tokens,
        ) {
            continue;
        }
        let bytes = source_token.span.bytes();
        let first = string_spans.partition_point(|span| span.bytes().start < bytes.start);
        let markup = string_spans[first..]
            .iter()
            .take_while(|span| span.bytes().start == bytes.start)
            .find(|span| span.bytes() == bytes);
        if let Some(span) = markup {
            emitter.push(span.clone());
        } else if let Some(span) = classifier.semantic_span(
            source_token,
            augments_syntax_tokens && !emitter.has_context(&bytes),
        ) {
            emitter.push(span);
        }
    }

    emitter.finish()
}

/// The classifier of one package session's code, whose own analysis decides
/// the tokens of the code embedded in the document's strings.
struct SessionTokenClassifier<'a> {
    /// Package-loading context for the current document or example.
    session: &'a PackageSession,
    /// Role classifier combining document, workspace, and catalog knowledge.
    classifier: SemanticTokenClassifier<'a, WorkspaceView<'a>>,
}

impl SessionTokenClassifier<'_> {
    /// The tokens of the session's code lying inside `container`, a byte
    /// range of the document, placed in the document. Its literals and
    /// operators are among them: syntax highlighting sees only the string
    /// holding the code.
    fn spans_inside(
        &self,
        document: &DocumentSnapshot,
        container: &ByteRange,
    ) -> Vec<SemanticSpan> {
        let inside = |fragment: &CodeFragment| {
            container.start <= fragment.bytes.start && fragment.bytes.end <= container.end
        };
        if !self.session.code.fragments.iter().any(inside) {
            return Vec::new();
        }
        self.session
            .snapshot
            .analysis()
            .source_semantic_tokens()
            .iter()
            .flat_map(|token| {
                if token.source_role == Some(SourceSemanticRole::RegularExpression) {
                    let bytes = token.span.bytes();
                    let Some(text) = self.session.snapshot.text().get(bytes.clone()) else {
                        return Vec::new();
                    };
                    RegexTokens::new(text, bytes)
                        .runs()
                        .into_iter()
                        .map(|(bytes, kind)| SemanticSpan {
                            source: self.session.snapshot.span_for_bytes(bytes),
                            token: M2SemanticToken::new(kind),
                        })
                        .collect::<Vec<_>>()
                } else {
                    self.classifier
                        .semantic_span(token, false)
                        .into_iter()
                        .collect()
                }
            })
            .filter_map(|span| {
                let bytes = document.bytes_for_range(span.range())?;
                (container.start <= bytes.start && bytes.end <= container.end).then(|| {
                    SemanticSpan {
                        source: document.span_for_bytes(bytes),
                        token: span.token,
                    }
                })
            })
            .collect()
    }
}

/// Accumulates ordered protocol tokens while tracking relative coordinates.
struct SemanticTokenEmitter<'a> {
    /// Immutable document snapshot being queried.
    document: &'a DocumentSnapshot,
    /// Current client-configured settings for this feature.
    settings: &'a SemanticTokenSettings,
    /// Protocol tokens accumulated in source order.
    tokens: Vec<SemanticToken>,
    /// Position of the previously emitted token for relative encoding.
    previous: Position,
    /// Source regions paired with inherited semantic modifiers.
    contexts: Vec<(ByteRange, M2SemanticTokenModifier)>,
}

impl<'a> SemanticTokenEmitter<'a> {
    /// Constructs this value from the supplied dependencies and initial state.
    fn new(document: &'a DocumentSnapshot, settings: &'a SemanticTokenSettings) -> Self {
        let documentation = document.package_documentation();
        let mut contexts = documentation
            .documentation_ranges()
            .iter()
            .chain(document.documentation_comment_ranges())
            .cloned()
            .map(|bytes| (bytes, M2SemanticTokenModifier::Documentation))
            .collect::<Vec<_>>();
        contexts.extend(
            documentation
                .example_ranges()
                .iter()
                .chain(document.documentation_example_ranges())
                .cloned()
                .map(|bytes| (bytes, M2SemanticTokenModifier::Example)),
        );
        contexts.extend(
            documentation
                .example_ranges()
                .iter()
                .chain(document.documentation_example_ranges())
                .cloned()
                .map(|bytes| (bytes, M2SemanticTokenModifier::InjectedCode)),
        );
        document.syntax().visit(&mut TestContexts {
            document,
            contexts: &mut contexts,
        });
        Self {
            document,
            settings,
            tokens: Vec::new(),
            previous: pos!(),
            contexts,
        }
    }

    /// Emit a string or comment `source_token` that embeds code or markup:
    /// the code of package sessions (TEST blocks, documentation examples) as
    /// their own analysis classifies it, the `string_spans` inside it — the
    /// names export strings list, the code and SimpleDoc section keywords of
    /// documentation strings — and documentation snippets, and the rest of
    /// the container as the string or comment it is. Returns `false`,
    /// emitting nothing, when the container embeds nothing.
    fn emit_embedded_tokens(
        &mut self,
        source_token: &SourceSemanticToken,
        sessions: &[SessionTokenClassifier<'_>],
        string_spans: &[SemanticSpan],
        augments_syntax_tokens: bool,
    ) -> bool {
        let Some(base_type) = source_token.syntax_token_type.filter(|token_type| {
            matches!(
                token_type,
                M2SemanticTokenType::Comment | M2SemanticTokenType::String
            )
        }) else {
            return false;
        };
        let source_bytes = source_token.span.bytes();
        let Some(text) = self.document.text().get(source_bytes.clone()) else {
            return false;
        };
        if source_token.source_role == Some(SourceSemanticRole::RegularExpression) {
            for (bytes, kind) in RegexTokens::new(text, source_bytes).runs() {
                self.push(SemanticSpan {
                    source: self.document.span_for_bytes(bytes),
                    token: M2SemanticToken::new(kind),
                });
            }
            return true;
        }

        let inside =
            |bytes: ByteRange| source_bytes.start <= bytes.start && bytes.end <= source_bytes.end;

        let mut spans = sessions
            .iter()
            .flat_map(|session| session.spans_inside(self.document, &source_bytes))
            .collect::<Vec<_>>();
        let first_inside =
            string_spans.partition_point(|span| span.bytes().start < source_bytes.start);
        spans.extend(
            string_spans[first_inside..]
                .iter()
                .take_while(|span| span.bytes().start < source_bytes.end)
                .filter(|span| span.bytes().end <= source_bytes.end)
                .cloned(),
        );
        spans.extend(
            self.document
                .documentation_snippets()
                .iter()
                .filter(|snippet| inside(snippet.span()))
                .map(|snippet| documentation_snippet_semantic_span(self.document, snippet)),
        );
        let is_documentation = self.has_context(&source_bytes);
        let base_token = M2SemanticToken::new(base_type);
        if spans.is_empty() && !is_documentation {
            return false;
        }
        spans.sort_by_key(|span| {
            let bytes = span.bytes();
            (
                bytes.start,
                bytes.end,
                span.token.token_type == M2SemanticTokenType::String,
            )
        });
        // Two readings of the same text with one type — a document tag that
        // is also link text — are one token carrying both readings' modifiers.
        spans.dedup_by(|later, earlier| {
            let same = later.bytes() == earlier.bytes()
                && later.token.token_type == earlier.token.token_type;
            if same {
                earlier.token.modifiers |= later.token.modifiers;
            }
            same
        });

        let emit_base = !augments_syntax_tokens
            || base_type.emit_alongside_syntax_highlighting()
            || is_documentation;
        let mut boundaries = vec![source_bytes.start, source_bytes.end];
        for span in &spans {
            let bytes = span.bytes();
            boundaries.extend([bytes.start, bytes.end]);
        }
        boundaries.sort_unstable();
        boundaries.dedup();

        // Prefer the most specific span where markup nests or contains code.
        let mut active = BinaryHeap::new();
        let mut next_span = 0;
        // A run is extended only by the same token from the same source, so
        // code embedded in prose never absorbs the text beside it.
        let mut run: Option<(ByteRange, (M2SemanticToken, Option<usize>))> = None;
        let mut emitted = false;
        for segment in boundaries.windows(2) {
            let bytes = segment[0]..segment[1];
            while next_span < spans.len() && spans[next_span].bytes().start <= bytes.start {
                active.push(Reverse((spans[next_span].bytes().len(), next_span)));
                next_span += 1;
            }
            while active
                .peek()
                .is_some_and(|Reverse((_, index))| spans[*index].bytes().end <= bytes.start)
            {
                active.pop();
            }
            let token = active
                .peek()
                .map(|Reverse((_, index))| (spans[*index].token, Some(*index)))
                .or_else(|| emit_base.then_some((base_token, None)));
            if let (Some((previous, previous_token)), Some(token)) = (&mut run, token) {
                if previous.end == bytes.start && *previous_token == token {
                    previous.end = bytes.end;
                    continue;
                }
            }
            if let Some((previous, (token, _))) = run.take() {
                emitted |= self.push(SemanticSpan {
                    source: self.document.span_for_bytes(previous),
                    token,
                });
            }
            run = token.map(|token| (bytes, token));
        }
        if let Some((bytes, (token, _))) = run {
            emitted |= self.push(SemanticSpan {
                source: self.document.span_for_bytes(bytes),
                token,
            });
        }

        emitted
    }

    /// Whether this value has context.
    fn has_context(&self, bytes: &ByteRange) -> bool {
        self.contexts
            .iter()
            .any(|(context, _)| context.start <= bytes.start && bytes.end <= context.end)
    }

    /// Appends a nonempty semantic span after splitting it into valid line-local protocol tokens.
    /// Invalid byte ranges, including endpoints inside UTF-8 characters, are skipped.
    fn push(&mut self, span: SemanticSpan) -> bool {
        let bytes = span.bytes();
        if self.document.text().get(bytes.clone()).is_none() {
            return false;
        }
        let mut boundaries = vec![bytes.start, bytes.end];
        for (context, _) in &self.contexts {
            boundaries.extend(
                [context.start, context.end]
                    .into_iter()
                    .filter(|boundary| bytes.start < *boundary && *boundary < bytes.end),
            );
        }
        boundaries.sort_unstable();
        boundaries.dedup();
        let mut emitted = false;
        for segment in boundaries.windows(2) {
            let bytes = segment[0]..segment[1];
            let token = self
                .contexts
                .iter()
                .filter(|(context, _)| context.start <= bytes.start && bytes.end <= context.end)
                .fold(span.token, |token, (_, modifier)| {
                    token.with_modifier(*modifier)
                });
            let source = self.document.span_for_bytes(bytes);
            emitted |= self.push_ranges(self.document.visible_ranges(&source), token);
        }
        emitted
    }

    /// Emit `token` over nonempty single-line ranges in document order.
    /// Skip malformed or out-of-order ranges instead of underflowing delta coordinates.
    fn push_ranges(&mut self, ranges: Vec<TextRange>, token: M2SemanticToken) -> bool {
        let mut emitted = false;
        let (token_type, token_modifiers_bitset) = token.encode(self.settings);
        for range in ranges {
            if range.start < self.previous
                || range.start.line != range.end.line
                || range.start.character >= range.end.character
            {
                continue;
            }
            let delta_line = range.start.line - self.previous.line;
            let delta_start = if delta_line == 0 {
                range.start.character - self.previous.character
            } else {
                range.start.character
            };
            self.tokens.push(SemanticToken {
                delta_line,
                delta_start,
                length: range.end.character - range.start.character,
                token_type,
                token_modifiers_bitset,
            });
            self.previous = range.start;
            emitted = true;
        }
        emitted
    }

    /// Consumes the emitter and returns its accumulated protocol tokens.
    fn finish(self) -> Vec<SemanticToken> {
        self.tokens
    }
}

/// Adds TEST expression spans to the semantic modifier contexts.
struct TestContexts<'a> {
    /// Source coordinates for the retained syntax.
    document: &'a DocumentSnapshot,
    /// Modifier ranges accumulated for this request.
    contexts: &'a mut Vec<(ByteRange, M2SemanticTokenModifier)>,
}

impl<'ast> Visit<'ast> for TestContexts<'_> {
    fn visit_expr_debug(&mut self, expression: &'ast ExprDebug) {
        if matches!(expression.keyword, m2_syn::nodes::DebugKeyword::Test(_)) {
            if let Some(bytes) = self.document.syntax_bytes(expression) {
                self.contexts.push((bytes, M2SemanticTokenModifier::Test));
            }
            {
                if let Some(body) = expression
                    .expr
                    .as_deref()
                    .and_then(|value| value.literal_content_bytes(self.document.source()))
                {
                    self.contexts
                        .push((body, M2SemanticTokenModifier::InjectedCode));
                }
            }
        }
        visit::visit_expr_debug(self, expression);
    }
}

/// A semantic classification paired with the document span it covers.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SemanticSpan {
    /// Source data supplying text and coordinate conversions.
    source: DocumentSpan,
    /// Operator or semantic token represented by this item.
    token: M2SemanticToken,
}

impl SemanticSpan {
    /// Original UTF-8 byte interval covered by this semantic span.
    pub fn bytes(&self) -> ByteRange {
        self.source.bytes()
    }
    /// LSP UTF-16 extent of the represented source item.
    pub fn range(&self) -> TextRange {
        self.source.range()
    }
}

/// Maps a token inside extracted documentation code back into the document's source coordinates.
fn documentation_snippet_semantic_span(
    document: &DocumentSnapshot,
    snippet: &DocumentationSnippet,
) -> SemanticSpan {
    SemanticSpan {
        source: document.span_for_bytes(snippet.span()),
        token: if snippet.is_wikilink {
            M2SemanticToken::new(M2SemanticTokenType::Property)
                .with_modifier(M2SemanticTokenModifier::Wikilink)
        } else {
            M2SemanticToken::new(M2SemanticTokenType::Property)
        },
    }
}

/// Combines local, workspace, and catalog roles for source tokens.
struct SemanticTokenClassifier<'a, W: ?Sized> {
    /// Immutable document snapshot being queried.
    document: &'a DocumentSnapshot,
    /// Builtin object registry used when source knowledge is insufficient.
    builtins: &'a ObjectRegistry,
    /// Cross-file facts supplementing the current document.
    workspace_index: &'a W,
    /// Current client-configured settings for this feature.
    settings: &'a SemanticTokenSettings,
    /// Document location associated with the request.
    uri: &'a Url,
}

impl<W> SemanticTokenClassifier<'_, W>
where
    W: WorkspaceDefinitionKnowledge + ?Sized,
{
    /// Apply the current library policy to runtime facts and the binding's
    /// defining package. Package origin belongs to the binding; assigning a
    /// Core value to a local does not make that local part of Core.
    fn apply_library_policy(
        &self,
        token: M2SemanticToken,
        package: Option<&str>,
    ) -> M2SemanticToken {
        let selected = match &self.settings.default_library {
            DefaultLibrarySetting::Mode(mode) => match mode {
                DefaultLibraryMode::CompiledFunction => {
                    token.compiled_callable == Some(CompiledCallableKind::Function)
                }
                DefaultLibraryMode::Compiled => token.compiled_callable.is_some(),
                DefaultLibraryMode::Core => package == Some("Core"),
                DefaultLibraryMode::Prelude => package.is_some_and(|package| {
                    self.builtins
                        .default_loaded()
                        .iter()
                        .any(|preloaded| preloaded == package)
                }),
                DefaultLibraryMode::AllPackages => package.is_some(),
                DefaultLibraryMode::None => false,
            },
            DefaultLibrarySetting::Selectors(packages) => {
                packages.iter().any(|selected| match selected.as_str() {
                    "CompiledFunction" => {
                        token.compiled_callable == Some(CompiledCallableKind::Function)
                    }
                    "Compiled" => token.compiled_callable.is_some(),
                    "Core" => package == Some("Core"),
                    "Prelude" => package.is_some_and(|package| {
                        self.builtins
                            .default_loaded()
                            .iter()
                            .any(|preloaded| preloaded == package)
                    }),
                    "AllPackages" => package.is_some(),
                    "None" => false,
                    _ => package == Some(selected.as_str()),
                })
            }
        };
        token.with_modifier_state(M2SemanticTokenModifier::DefaultLibrary, selected)
    }

    /// Resolve the package owning this occurrence's binding in the same order
    /// as token classification: source bindings, indexed globals, then workspace
    /// definitions. Function parameters and locals have no package origin.
    fn symbol_package(
        &self,
        name: &str,
        position: Position,
        binding: Option<&BindingView<'_>>,
    ) -> Option<ObjectName> {
        if matches!(
            &self.settings.default_library,
            DefaultLibrarySetting::Mode(
                DefaultLibraryMode::CompiledFunction
                    | DefaultLibraryMode::Compiled
                    | DefaultLibraryMode::None
            )
        ) {
            return None;
        }
        if let Some(binding) = binding {
            if binding.is_local() {
                return None;
            }
            return self
                .document
                .packages()
                .declaration_at(binding.range.start)
                .map(|package| package.name.clone())
                .or_else(|| {
                    self.workspace_index
                        .package_at(self.uri, binding.range.start)
                });
        }
        let knowledge = self.builtins.at(position);
        knowledge
            .get_record(&ObjectName::new(name))
            .and_then(|record| {
                if self.document.object_registry().is_source_object(&record.id) {
                    self.workspace_index.defining_package(name, self.uri)
                } else {
                    knowledge.package_name(&record.package).map(ObjectName::new)
                }
            })
            .or_else(|| self.workspace_index.defining_package(name, self.uri))
    }

    /// The token of what the name `mention` writes names: the binding it
    /// resolves to, an indexed object, or a workspace definition.
    fn mention_token(&self, mention: &SymbolMention) -> Option<M2SemanticToken> {
        let (start, end) = mention.byte_span();
        let name = self.document.text().get(start..end)?;
        let knowledge = self.builtins.at(mention.range().start);
        let binding = self.document.mention_symbol(mention);
        let names_local = binding.as_ref().is_some_and(|binding| binding.is_local());
        let package = self.symbol_package(name, mention.range().start, binding.as_ref());
        binding
            .map(|binding| local_symbol_semantic_token(&binding, &knowledge))
            .or_else(|| knowledge.semantic_token(name))
            .or_else(|| self.workspace_index.semantic_token(name, self.uri))
            .map(|token| {
                self.apply_library_policy(
                    token.with_binding_protection(
                        !names_local && self.is_protected_global(name, mention.range().start),
                    ),
                    package.as_ref().map(ObjectName::name),
                )
            })
            .map(|token| {
                self.with_indexed_library_modifiers(token, name, mention.range().start, names_local)
            })
    }

    /// The names export strings list, as the objects their definitions
    /// name, including declarations that follow the export list and
    /// exported synonyms. A name defined nowhere is the symbol the export
    /// creates. The package's own source never protects them: the package
    /// manager does that when it links the package.
    fn export_spans(&self) -> Vec<SemanticSpan> {
        let mut spans = Vec::new();
        for (package, export) in self
            .document
            .packages()
            .declarations()
            .iter()
            .flat_map(|package| package.exports.iter().map(move |export| (package, export)))
        {
            let named = self
                .mention_token(&export.definition_mention)
                .unwrap_or_else(|| M2SemanticToken::new(M2SemanticTokenType::Symbol));
            let Some(token) = self
                .apply_library_policy(named, Some(package.name.name()))
                .with_binding_protection(false)
                .within_string()
            else {
                continue;
            };
            spans.push(SemanticSpan {
                source: export.definition_literal.clone(),
                token,
            });
            if export.name != export.definition {
                spans.push(SemanticSpan {
                    source: export.name_literal.clone(),
                    token,
                });
            }
        }
        spans
    }

    /// The token of a name `mention` written in a documentation string. A
    /// name naming nothing known, or a plain variable, stays part of the
    /// string, unless it is a documentation tag, which is always marked.
    fn named_in_string(&self, mention: &SymbolMention, is_tag: bool) -> Option<M2SemanticToken> {
        self.mention_token(mention)
            .and_then(M2SemanticToken::within_string)
            .or_else(|| is_tag.then(|| M2SemanticToken::new(M2SemanticTokenType::String)))
    }

    /// The marked spans of the document's documentation strings: section
    /// keywords, and the tokens of the code they embed, its names as what
    /// they name. Unresolved code names remain variable tokens.
    fn documentation_spans(&self) -> Vec<SemanticSpan> {
        self.document
            .package_documentation()
            .markup()
            .iter()
            .filter_map(|markup| {
                let source = self.document.span_for_bytes(markup.bytes.clone());
                let is_tag = self.document.package_documentation().is_tag(markup);
                let token = match markup.kind {
                    DocumentationMarkupKind::SectionKeyword => {
                        M2SemanticToken::new(M2SemanticTokenType::Keyword)
                    }
                    DocumentationMarkupKind::TextMarkup => {
                        M2SemanticToken::new(M2SemanticTokenType::Macro)
                    }
                    DocumentationMarkupKind::LinkConstructor => {
                        M2SemanticToken::new(M2SemanticTokenType::Annotation)
                    }
                    DocumentationMarkupKind::OptionName => {
                        let name = self.document.text().get(markup.bytes.clone())?;
                        let binding = self
                            .document
                            .mention_symbol(&SymbolMention::new(source.clone()));
                        let package =
                            self.symbol_package(name, source.range().start, binding.as_ref());
                        self.apply_library_policy(
                            M2SemanticToken::option_name(
                                name,
                                &self.builtins.at(source.range().start),
                            ),
                            package.as_ref().map(ObjectName::name),
                        )
                    }
                    DocumentationMarkupKind::Styled(style) => {
                        M2SemanticToken::new(M2SemanticTokenType::String).with_modifier(match style
                        {
                            TextStyle::Strong => M2SemanticTokenModifier::Strong,
                            TextStyle::Emphasis => M2SemanticTokenModifier::Emphasis,
                            TextStyle::Monospace => M2SemanticTokenModifier::Monospace,
                            TextStyle::Url => M2SemanticTokenModifier::Url,
                            TextStyle::Tex => M2SemanticTokenModifier::Tex,
                        })
                    }
                    DocumentationMarkupKind::Name => {
                        if self
                            .document
                            .package_session_at(source.range().start)
                            .is_some()
                        {
                            return None;
                        }
                        self.mention_token(&SymbolMention::new(source.clone()))
                            .unwrap_or_else(|| M2SemanticToken::new(M2SemanticTokenType::Variable))
                    }
                    DocumentationMarkupKind::QuotedName { start, end } => self.named_in_string(
                        &SymbolMention::new(self.document.span_for_bytes(start..end)),
                        is_tag,
                    )?,
                    DocumentationMarkupKind::ItemName(ItemRole::Input) => {
                        M2SemanticToken::new(M2SemanticTokenType::Parameter)
                    }
                    DocumentationMarkupKind::ItemName(ItemRole::Output) => {
                        M2SemanticToken::new(M2SemanticTokenType::Variable)
                    }
                    DocumentationMarkupKind::Syntax(token_type) => M2SemanticToken::new(token_type),
                };
                let token = token.with_modifier_state(M2SemanticTokenModifier::DocumentTag, is_tag);
                Some(SemanticSpan { source, token })
            })
            .collect()
    }

    /// The token `source_token` of the classifier's document is emitted as.
    /// Tokens whose byte ranges do not select valid document text are skipped.
    fn semantic_span(
        &self,
        source_token: &SourceSemanticToken,
        augments_syntax_tokens: bool,
    ) -> Option<SemanticSpan> {
        let position = source_token.span.range().start;
        let source_text = self.document.text().get(source_token.span.bytes())?;
        let binding = source_token
            .is_symbol
            .then(|| {
                self.document
                    .source_symbol_at(source_text, position)
                    .map(|symbol| (symbol, position == symbol.range.start))
            })
            .flatten();
        let emit_syntax = !augments_syntax_tokens
            || source_token
                .syntax_token_type
                .is_some_and(M2SemanticTokenType::emit_alongside_syntax_highlighting);
        let names_global = binding
            .as_ref()
            .is_none_or(|(binding, _)| !binding.is_local())
            && source_token.source_role != Some(SourceSemanticRole::PropertyKey);
        let package = source_token
            .is_symbol
            .then(|| {
                self.symbol_package(
                    source_text,
                    position,
                    binding.as_ref().map(|(binding, _)| binding),
                )
            })
            .flatten();
        self.classify(source_token, binding, emit_syntax)
            .map(|token| self.apply_library_policy(token, package.as_ref().map(ObjectName::name)))
            .map(|token| {
                if source_token.is_symbol {
                    token.with_binding_protection(
                        names_global && self.is_protected_global(source_text, position),
                    )
                } else {
                    token
                }
            })
            .map(|token| {
                if source_token.is_symbol {
                    self.with_indexed_library_modifiers(token, source_text, position, names_global)
                } else {
                    token
                }
            })
            .map(|token| SemanticSpan {
                source: source_token.span.clone(),
                token,
            })
    }

    /// Classifies indexed library bindings for occurrences that name the global
    /// binding: a local shadow or the `key` of `H.key` names something else and
    /// inherits nothing from it. A package name is reassignable like any
    /// unprotected global, but it names a namespace, not a setting, so it never
    /// carries [`LibraryConfigParam`](M2SemanticTokenModifier::LibraryConfigParam),
    /// however the occurrence is classified — `symbol Text` quotes the `Text`
    /// package's name.
    fn with_indexed_library_modifiers(
        &self,
        token: M2SemanticToken,
        name: &str,
        position: Position,
        names_global: bool,
    ) -> M2SemanticToken {
        let knowledge = self.builtins.at(position);
        let record = names_global
            .then(|| knowledge.get_record(&ObjectName::new(name)))
            .flatten()
            .filter(|record| !self.document.object_registry().is_source_object(&record.id));
        token
            .with_modifier_state(
                M2SemanticTokenModifier::LibraryConst,
                record.is_some_and(|record| record.protected),
            )
            .with_modifier_state(
                M2SemanticTokenModifier::LibraryConfigParam,
                record.is_some_and(|record| {
                    !record.protected && !knowledge.descends_from(&record.class, CoreType::Package)
                }),
            )
    }

    /// Whether package exports or indexed facts protect this global binding.
    /// An explicit export in the document takes precedence over indexed names.
    fn is_protected_global(&self, name: &str, position: Position) -> bool {
        if self.document.properties().primary_code {
            return false;
        }
        let declares_export = self
            .document
            .packages()
            .declarations()
            .iter()
            .flat_map(|package| &package.exports)
            .any(|export| export.name.name() == name);
        !declares_export
            && (self.workspace_index.is_protected_export(name)
                || self.builtins.at(position).is_protected_global(name))
    }

    /// Combines source, workspace, and catalog facts to classify this semantic token.
    fn classify(
        &self,
        source_token: &SourceSemanticToken,
        binding: Option<(BindingView<'_>, bool)>,
        emit_syntax: bool,
    ) -> Option<M2SemanticToken> {
        let source_text = self.document.text().get(source_token.span.bytes())?;
        let position = source_token.span.range().start;
        let knowledge = self.builtins.at(position);
        let token = classify_source_semantic_token(
            SourceSemanticTokenContext {
                source_text,
                source_token,
                binding: binding.as_ref().map(|(binding, _)| binding),
                is_declaration: binding.is_some_and(|(_, is_declaration)| is_declaration),
                workspace_token: (!source_token.is_condition_value)
                    .then(|| self.workspace_index.semantic_token(source_text, self.uri))
                    .flatten(),
                emit_syntax,
            },
            &knowledge,
        );
        if !source_token.is_condition_value {
            return token;
        }
        match token {
            Some(token)
                if matches!(
                    token.token_type,
                    M2SemanticTokenType::Function | M2SemanticTokenType::Method
                ) =>
            {
                Some(M2SemanticToken::new(M2SemanticTokenType::Variable))
            }
            None if source_token.is_expression_symbol => {
                Some(M2SemanticToken::new(M2SemanticTokenType::Variable))
            }
            token => token,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::DocumentSnapshot;
    use crate::meta::BindingRole;
    use crate::object_registry::ObjectRegistry;
    use crate::semantic_token::{
        local_symbol_semantic_token, M2SemanticToken, M2SemanticTokenModifier,
        M2SemanticTokenModifiers, M2SemanticTokenType,
    };
    use crate::settings::ServerSettings;
    use crate::typesystem::TypeKnowledge;
    use crate::workspace_index::WorkspaceIndex;
    use strum::IntoEnumIterator;

    const OPTION_MODIFIER: u32 = M2SemanticTokenModifier::OptionalParameter.bit();
    const DECLARATION_MODIFIER: u32 = M2SemanticTokenModifier::Declaration.bit();
    const DEFAULT_LIBRARY_MODIFIER: u32 = M2SemanticTokenModifier::DefaultLibrary.bit();
    /// Protected indexed library export modifier.
    const LIBRARY_CONST_MODIFIER: u32 = M2SemanticTokenModifier::LibraryConst.bit();
    const READONLY_MODIFIER: u32 = M2SemanticTokenModifier::Readonly.bit();

    fn document(text: &str, builtins: &ObjectRegistry) -> DocumentSnapshot {
        DocumentSnapshot::from_text(text.to_string(), builtins).expect("fixture should parse")
    }

    /// Invalid spans must not panic in either classifier or embedded-token paths.
    #[test]
    fn invalid_semantic_spans_are_skipped() {
        let builtins = ObjectRegistry::default();
        let document = document("x = \"é\"\n", &builtins);
        let workspace = WorkspaceIndex::default();
        let settings = ServerSettings::defaults().semantic_tokens.clone();
        let uri = Url::parse("file:///invalid-spans.m2").expect("valid fixture URI");
        let classifier = SemanticTokenClassifier {
            document: &document,
            builtins: &builtins,
            workspace_index: &workspace,
            settings: &settings,
            uri: &uri,
        };
        let mut emitter = SemanticTokenEmitter::new(&document, &settings);
        let original = &document.analysis().source_semantic_tokens()[0];
        let reversed = (2..3).end..(2..3).start;
        for bytes in [0..document.text().len() + 1, 100..101, 6..7, reversed] {
            let mut token = original.clone();
            token.span = document.span_for_bytes(bytes);
            for augments_syntax in [false, true] {
                assert!(classifier.semantic_span(&token, augments_syntax).is_none());
                assert!(classifier
                    .classify(&token, None, !augments_syntax)
                    .is_none());
                token.syntax_token_type = Some(M2SemanticTokenType::String);
                token.source_role = Some(SourceSemanticRole::RegularExpression);
                assert!(!emitter.emit_embedded_tokens(&token, &[], &[], augments_syntax));
            }
            assert!(!emitter.push(SemanticSpan {
                source: token.span,
                token: M2SemanticToken::new(M2SemanticTokenType::Variable),
            }));
        }
        assert!(emitter.finish().is_empty());
        assert!(classifier.semantic_span(original, false).is_some());
    }

    /// Malformed or stale coordinates cannot underflow protocol token deltas.
    #[test]
    fn invalid_semantic_coordinates_are_skipped() {
        let builtins = ObjectRegistry::default();
        let document = document("x = 1\nx\n", &builtins);
        let settings = ServerSettings::defaults().semantic_tokens.clone();
        let mut emitter = SemanticTokenEmitter::new(&document, &settings);
        let token = M2SemanticToken::new(M2SemanticTokenType::Variable);
        assert!(emitter.push_ranges(vec![TextRange::new(pos!(1, 0), pos!(1, 1))], token));
        for range in [
            TextRange::new(pos!(0, 0), pos!(0, 1)),
            TextRange::new(pos!(1, 2), pos!(1, 1)),
            TextRange::new(pos!(1, 1), pos!(1, 1)),
            TextRange::new(pos!(1, 1), pos!(2, 0)),
        ] {
            assert!(!emitter.push_ranges(vec![range], token));
        }
        assert_eq!(emitter.finish().len(), 1);
    }

    /// `symbol` and `list` are spelled the same as the grammar's *named* node
    /// kinds for identifiers and list expressions, so a kind-string-only match
    /// classified them as expressions and let a builtin lookup recolor them.
    /// They must read as keywords wherever they appear, exactly like `global`.
    #[test]
    fn keywords_colliding_with_node_kinds_stay_keywords() {
        let text = concat!(
            "protect symbol clearAll\n",
            "protect global clearAll\n",
            "f(symbol foo)\n",
            "a = symbol b\n",
            "squares = for i to 3 list i^2\n",
        );
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        // `augments_syntax_tokens` is off so plain keywords are emitted too;
        // the modifier tokens below are emitted either way.
        let tokens = collect_tokens(&document, &builtins, false);

        for (line, keyword, expected) in [
            (0, "symbol", M2SemanticTokenType::QuoteModifier),
            (1, "global", M2SemanticTokenType::QuoteModifier),
            (2, "symbol", M2SemanticTokenType::QuoteModifier),
            (3, "symbol", M2SemanticTokenType::QuoteModifier),
            (4, "list", M2SemanticTokenType::Keyword),
        ] {
            let source_line = text.lines().nth(line).expect("fixture line");
            let character = source_line.find(keyword).expect("keyword in fixture") as u32;
            assert_eq!(
                token_type_at(&tokens, line as u32, character),
                Some(expected as u32),
                "`{keyword}` on line {line} must classify as {expected:?}"
            );
        }
    }

    /// Collect tokens for a single isolated document — no other workspace files,
    /// so the cross-file classification step contributes nothing.
    fn collect_tokens(
        document: &DocumentSnapshot,
        builtins: &ObjectRegistry,
        augments_syntax_tokens: bool,
    ) -> Vec<SemanticToken> {
        let workspace_index = WorkspaceIndex::default();
        let uri = Url::parse("file:///fixture.m2").expect("valid fixture uri");
        collect_semantic_tokens(
            document,
            builtins,
            &workspace_index,
            &uri,
            &ServerSettings::defaults().semantic_tokens.clone(),
            augments_syntax_tokens,
        )
    }

    fn token_at(tokens: &[SemanticToken], line: u32, character: u32) -> Option<&SemanticToken> {
        let mut token_line = 0;
        let mut token_start = 0;
        for token in tokens {
            if token.delta_line == 0 {
                token_start += token.delta_start;
            } else {
                token_line += token.delta_line;
                token_start = token.delta_start;
            }
            if token_line == line
                && character >= token_start
                && character < token_start + token.length
            {
                return Some(token);
            }
        }
        None
    }

    fn token_type_at(tokens: &[SemanticToken], line: u32, character: u32) -> Option<u32> {
        token_at(tokens, line, character).map(|token| token.token_type)
    }

    #[test]
    fn multi_line_string_token_is_split_per_line() {
        // A raw string spans two lines. The LSP protocol forbids a token from
        // crossing a line boundary, so it must be emitted as one token per line.
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let text = "x := ///alpha\nbeta///\n";
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);

        let line_lengths = text
            .match_indices('\n')
            .map(|(byte, _)| document.position_for_byte(byte).character)
            .chain(std::iter::once(
                document.position_for_byte(text.len()).character,
            ))
            .collect::<Vec<_>>();

        // Decode the delta-encoded stream to absolute positions and assert every
        // token fits within its own source line.
        let mut line = 0u32;
        let mut start = 0u32;
        for token in &tokens {
            if token.delta_line > 0 {
                line += token.delta_line;
                start = token.delta_start;
            } else {
                start += token.delta_start;
            }
            assert!(
                start + token.length <= line_lengths[line as usize],
                "token at line {line} col {start} len {} runs past the {}-wide line",
                token.length,
                line_lengths[line as usize]
            );
        }

        let string_tokens = tokens
            .iter()
            .filter(|token| token.token_type == M2SemanticTokenType::String as u32)
            .count();
        assert!(
            string_tokens >= 2,
            "the two-line raw string must yield a token per line, got {string_tokens}"
        );
    }

    #[test]
    fn cross_file_type_reference_is_highlighted_as_a_type() {
        // An M2 type defined at the top level of another workspace file
        // highlights as a type where it is referenced, even though it is neither
        // a local binding nor a builtin in the referencing file.
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let workspace_index = WorkspaceIndex::default();
        let defs_uri = Url::parse("file:///defs.m2").expect("valid uri");
        workspace_index.index_file(&defs_uri, "TokenStream = new Type of List\n", &builtins);

        let main_uri = Url::parse("file:///main.m2").expect("valid uri");
        let text = "load \"defs.m2\"\nTokenStream\n";
        workspace_index.index_file(&main_uri, text, &builtins);
        let document = document(text, &builtins);
        let tokens = collect_semantic_tokens(
            &document,
            &builtins,
            &workspace_index,
            &main_uri,
            &ServerSettings::defaults().semantic_tokens.clone(),
            false,
        );

        let type_token = M2SemanticTokenType::Type as u32;
        assert!(
            tokens.iter().any(|token| token.token_type == type_token),
            "expected a type token for the cross-file type reference, got {tokens:?}"
        );
    }

    #[test]
    fn cross_file_lookup_excludes_the_current_file() {
        // The current file's own definitions come from its live analysis, not the
        // workspace index, so a self-reference must not be sourced cross-file.
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let workspace_index = WorkspaceIndex::default();
        let main_uri = Url::parse("file:///main.m2").expect("valid uri");
        workspace_index.index_file(&main_uri, "TokenStream = new Type of List\n", &builtins);
        // Excluding main.m2 leaves no other definition, so nothing is contributed.
        assert!(workspace_index
            .semantic_token("TokenStream", &main_uri)
            .is_none());
    }

    #[test]
    fn semantic_tokens_classify_parameter_body_references_as_parameters() {
        let text = "f := x -> x";
        let builtins = ObjectRegistry::default();
        let document = document(text, &builtins);

        let tokens = collect_tokens(&document, &builtins, false);

        assert_eq!(
            tokens
                .iter()
                .map(|token| token.token_type)
                .collect::<Vec<_>>(),
            vec![
                M2SemanticTokenType::Function as u32,
                M2SemanticTokenType::Operator as u32,
                M2SemanticTokenType::Parameter as u32,
                M2SemanticTokenType::Operator as u32,
                M2SemanticTokenType::Parameter as u32,
            ]
        );
        assert_eq!(
            tokens[2].token_modifiers_bitset & DECLARATION_MODIFIER,
            DECLARATION_MODIFIER
        );
        assert_eq!(tokens[4].token_modifiers_bitset & DECLARATION_MODIFIER, 0);
    }

    #[test]
    fn local_copy_of_a_parameter_remains_a_variable() {
        let text = "\
matchingMacroClose = (src, bodyStart, outerName) -> (
    nestedNames := {};
    k := bodyStart;
)";
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);

        assert_eq!(
            token_type_at(&tokens, 2, 4),
            Some(M2SemanticTokenType::Variable as u32)
        );
    }

    #[test]
    fn typed_parameter_references_remain_parameters() {
        let text = "f ZZ := x -> x";
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);

        let tokens = collect_tokens(&document, &builtins, false);

        assert_eq!(
            tokens
                .iter()
                .map(|token| token.token_type)
                .collect::<Vec<_>>(),
            vec![
                M2SemanticTokenType::TypeAnnotation as u32,
                M2SemanticTokenType::Operator as u32,
                M2SemanticTokenType::Parameter as u32,
                M2SemanticTokenType::Operator as u32,
                M2SemanticTokenType::Parameter as u32,
            ]
        );
        assert_eq!(
            tokens[2].token_modifiers_bitset & DECLARATION_MODIFIER,
            DECLARATION_MODIFIER
        );
        assert_eq!(tokens[4].token_modifiers_bitset & DECLARATION_MODIFIER, 0);
    }

    #[test]
    fn semantic_tokens_include_recognized_syntax_tokens() {
        let text = "-- hi\nif x then 42 + 1 else \"no\"\nlocal y";
        let builtins = ObjectRegistry::default();

        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);

        assert_eq!(
            tokens
                .iter()
                .map(|token| token.token_type)
                .collect::<Vec<_>>(),
            vec![
                M2SemanticTokenType::Comment as u32,
                M2SemanticTokenType::Keyword as u32,
                M2SemanticTokenType::Variable as u32,
                M2SemanticTokenType::Keyword as u32,
                M2SemanticTokenType::Number as u32,
                M2SemanticTokenType::Operator as u32,
                M2SemanticTokenType::Number as u32,
                M2SemanticTokenType::Keyword as u32,
                M2SemanticTokenType::String as u32,
                M2SemanticTokenType::QuoteModifier as u32,
                // `y` in `local y` — quoted, so a symbol rather than a value.
                M2SemanticTokenType::Symbol as u32,
            ]
        );
    }

    #[test]
    fn semantic_tokens_color_wikilinks_as_properties() {
        let text = "x := 1\n-- use [[x]] and [[ideal]]\ny := 2\n";
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);

        let local = token_at(&tokens, 1, 9).expect("local documentation reference is tokenized");
        assert_eq!(local.token_type, M2SemanticTokenType::Property as u32);
        assert_eq!(
            local.token_modifiers_bitset,
            M2SemanticTokenModifier::Wikilink.bit() | M2SemanticTokenModifier::Documentation.bit()
        );

        let builtin =
            token_at(&tokens, 1, 19).expect("builtin documentation reference is tokenized");
        assert_eq!(builtin.token_type, M2SemanticTokenType::Property as u32);
        assert_eq!(
            builtin.token_modifiers_bitset,
            M2SemanticTokenModifier::Wikilink.bit() | M2SemanticTokenModifier::Documentation.bit()
        );

        assert_eq!(
            token_at(&tokens, 1, 8).map(|token| token.token_type),
            Some(M2SemanticTokenType::Comment as u32),
            "the wiki-link delimiter remains comment-colored"
        );
    }

    #[test]
    fn semantic_tokens_keep_wikilinks_when_augmenting_syntax() {
        let text = "x := 1\n-- use [[x]]\ny := 2\n";
        let builtins = ObjectRegistry::default();
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, true);

        assert_eq!(
            token_at(&tokens, 1, 9).map(|token| token.token_type),
            Some(M2SemanticTokenType::Property as u32)
        );
        let comment = token_at(&tokens, 1, 8).expect("documentation comment is highlighted");
        assert_eq!(comment.token_type, M2SemanticTokenType::Comment as u32);
        assert_eq!(
            comment.token_modifiers_bitset,
            M2SemanticTokenModifier::Documentation.bit()
        );
    }

    #[test]
    fn semantic_tokens_use_one_property_color_for_complete_comment_code() {
        let text = concat!(
            "-- inspect `instance(t, Comment)`\n",
            "Comment = new Type of HashTable\n",
            "t := 1\n",
            "instance := x -> x\n",
        );
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, true);
        let line = text.lines().next().unwrap();

        assert_eq!(
            token_type_at(&tokens, 0, line.find("instance").unwrap() as u32),
            Some(M2SemanticTokenType::Property as u32)
        );
        assert_eq!(
            token_type_at(&tokens, 0, line.find("(t").unwrap() as u32 + 1),
            Some(M2SemanticTokenType::Property as u32)
        );
        assert_eq!(
            token_type_at(&tokens, 0, line.find("Comment").unwrap() as u32),
            Some(M2SemanticTokenType::Property as u32)
        );
    }

    #[test]
    fn comment_code_does_not_create_document_bindings() {
        let text = "-- example `ghost := x -> x`\ndocumented := 1\nghost\n";
        let builtins = ObjectRegistry::default();
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, true);
        let comment_line = text.lines().next().unwrap();

        assert_eq!(
            token_type_at(&tokens, 0, comment_line.find("ghost").unwrap() as u32),
            Some(M2SemanticTokenType::Property as u32)
        );
        assert_eq!(
            token_type_at(&tokens, 2, 0),
            Some(M2SemanticTokenType::Variable as u32),
            "the isolated snippet assignment must not bind the real document symbol"
        );
    }

    #[test]
    fn comment_code_uses_one_property_color_when_augmenting() {
        let text = "-- example `if true then 1 + 2 else \"x\"`\ndocumented := 1\n";
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, true);
        let line = text.lines().next().unwrap();

        for fragment in ["if", "true", "then", "1", "+", "2", "else", "\"x\""] {
            assert_eq!(
                token_type_at(&tokens, 0, line.find(fragment).unwrap() as u32),
                Some(M2SemanticTokenType::Property as u32)
            );
        }
    }

    #[test]
    fn semantic_tokens_classify_binding_qualifiers_as_modifiers() {
        // Each line is a quote: the qualifier is a modifier keyword and the name
        // it quotes is produced as a `Symbol` rather than evaluated.
        let text = "global x\nlocal y\nsymbol z\nthreadLocal w\nthreadVariable q";
        let builtins = ObjectRegistry::default();

        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);

        assert_eq!(
            tokens
                .iter()
                .map(|token| token.token_type)
                .collect::<Vec<_>>(),
            [[
                M2SemanticTokenType::QuoteModifier as u32,
                M2SemanticTokenType::Symbol as u32,
            ]; 5]
                .concat()
        );
    }

    #[test]
    fn quoted_operators_and_punctuation_are_symbols_too() {
        // Anything can follow a quote, not only names: operators, punctuation,
        // and even a lone opening bracket. M2 hands them all back as symbols —
        // `class(symbol +)` is `Keyword` — so the rule keys on the quote's
        // operand rather than on that operand being an identifier.
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        for quoted in ["+", "==", ",", "(", "{", "#", ".."] {
            let text = format!("a = symbol {quoted}\n");
            let document = document(&text, &builtins);
            let tokens = collect_tokens(&document, &builtins, true);

            assert_eq!(
                token_type_at(&tokens, 0, "a = symbol ".len() as u32),
                Some(M2SemanticTokenType::Symbol as u32),
                "`symbol {quoted}` must classify its operand as a symbol"
            );
        }
    }

    #[test]
    fn quoted_names_are_symbols_whatever_they_are_bound_to() {
        // A quote produces the name as a `Symbol` instead of evaluating it, so
        // the quoted occurrence must outrank the binding it would otherwise
        // resolve to — here a local function.
        let text = concat!(
            "f = x -> x\n",
            "a = symbol f\n",
            "b = global f\n",
            "c = local f\n",
            "d = threadVariable f\n",
            "e = threadLocal f\n",
        );
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, true);

        assert_eq!(
            token_type_at(&tokens, 0, 0),
            Some(M2SemanticTokenType::Function as u32),
            "the binding itself is still a function"
        );
        for line in 1..=5u32 {
            let source_line = text.lines().nth(line as usize).expect("fixture line");
            let character = source_line.rfind('f').expect("quoted name") as u32;
            assert_eq!(
                token_type_at(&tokens, line, character),
                Some(M2SemanticTokenType::Symbol as u32),
                "the quoted name on line {line} must classify as a symbol"
            );
        }
    }

    #[test]
    fn semantic_tokens_classify_debug_keywords() {
        let text = "step 1\nfinish 2";
        let builtins = ObjectRegistry::default();
        let document = document(text, &builtins);

        let tokens = collect_tokens(&document, &builtins, false);

        assert_eq!(
            tokens
                .iter()
                .map(|token| token.token_type)
                .collect::<Vec<_>>(),
            vec![
                M2SemanticTokenType::Keyword as u32,
                M2SemanticTokenType::Number as u32,
                M2SemanticTokenType::Keyword as u32,
                M2SemanticTokenType::Number as u32,
            ]
        );
    }

    #[test]
    fn semantic_tokens_do_not_classify_booleans_as_keywords() {
        let text = "if true then false else true";
        let builtins = ObjectRegistry::default();

        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);

        assert_eq!(
            tokens
                .iter()
                .map(|token| token.token_type)
                .collect::<Vec<_>>(),
            vec![
                M2SemanticTokenType::Keyword as u32,
                M2SemanticTokenType::Keyword as u32,
                M2SemanticTokenType::Keyword as u32,
            ]
        );
    }

    #[test]
    fn semantic_tokens_do_not_guess_string_roles_from_callable_names() {
        let text = "match(\"a+\", s)\nreplace(\"a+\", \"b\", s)\nseparate(\"a+\", s)";
        let builtins = ObjectRegistry::default();

        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);

        assert_eq!(
            tokens
                .iter()
                .map(|token| token.token_type)
                .filter(|token_type| *token_type == M2SemanticTokenType::String as u32)
                .collect::<Vec<_>>(),
            vec![
                M2SemanticTokenType::String as u32,
                M2SemanticTokenType::String as u32,
                M2SemanticTokenType::String as u32,
                M2SemanticTokenType::String as u32,
            ]
        );
    }

    #[test]
    fn semantic_tokens_classify_package_argument_strings_as_namespaces() {
        let text = concat!(
            "loadPackage \"Graphs\"\n",
            "installPackage(\"Normaliz\")\n",
            "uninstallPackage \"Foo\"\n",
            "needsPackage \"Core\"\n",
            "export \"thing\"\n",
            "endPackage \"Pkg\"\n",
            "newPackage(\"Pkg\")\n",
            "importFrom(\"Pkg\")\n",
            "exportFrom {\"Pkg\"}\n",
            "print \"ordinary\""
        );
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());

        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);

        assert_eq!(
            tokens
                .iter()
                .map(|token| token.token_type)
                .filter(|token_type| {
                    *token_type == M2SemanticTokenType::Package as u32
                        || *token_type == M2SemanticTokenType::String as u32
                })
                .collect::<Vec<_>>(),
            vec![
                M2SemanticTokenType::Package as u32, // loadPackage "Graphs"
                M2SemanticTokenType::Package as u32, // installPackage("Normaliz")
                M2SemanticTokenType::Package as u32, // uninstallPackage "Foo"
                M2SemanticTokenType::Package as u32, // needsPackage "Core"
                M2SemanticTokenType::String as u32,  // export "thing" — a symbol name
                M2SemanticTokenType::Package as u32, // endPackage "Pkg"
                M2SemanticTokenType::Package as u32, // newPackage("Pkg")
                M2SemanticTokenType::Package as u32, // importFrom("Pkg") — first arg
                M2SemanticTokenType::String as u32,  // exportFrom {"Pkg"} — list element
                M2SemanticTokenType::String as u32,  // print "ordinary"
            ]
        );
    }

    #[test]
    fn semantic_tokens_classify_loaded_file_paths_as_namespaces() {
        let text = concat!(
            "load \"foo.m2\"\n",
            "needs(\"../lib/bar.m2\")\n",
            "input ///baz.m2///\n",
            "print \"ordinary.m2\"\n",
        );
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());

        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);

        assert_eq!(
            tokens
                .iter()
                .map(|token| token.token_type)
                .filter(|token_type| {
                    *token_type == M2SemanticTokenType::Package as u32
                        || *token_type == M2SemanticTokenType::String as u32
                })
                .collect::<Vec<_>>(),
            vec![
                M2SemanticTokenType::Package as u32, // load "foo.m2"
                M2SemanticTokenType::Package as u32, // needs("../lib/bar.m2")
                M2SemanticTokenType::Package as u32, // input ///baz.m2///
                M2SemanticTokenType::String as u32,  // print "ordinary.m2"
            ]
        );
        assert!(
            document.package_mentions().is_empty(),
            "a loaded file is not a package to navigate to"
        );
    }

    #[test]
    fn new_package_binds_its_name_as_a_package() {
        // `newPackage "P"` binds the global `P` to the package it creates, even
        // from inside a function, so later references resolve as namespaces.
        let text = concat!(
            "newPackage(\"Pkg\", Version => \"0.1\")\n",
            "Pkg\n",
            "create = () -> newPackage \"Inner\"\n",
            "Inner\n",
        );
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, true);

        for line in [1, 3] {
            let token = token_at(&tokens, line, 0).expect("package reference is highlighted");
            assert_eq!(token.token_type, M2SemanticTokenType::Package as u32);
        }
    }

    #[test]
    fn cross_file_package_reference_is_highlighted_as_a_namespace() {
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let workspace_index = WorkspaceIndex::default();
        let package_uri = Url::parse("file:///Pkg.m2").expect("valid uri");
        workspace_index.index_file(&package_uri, "newPackage \"Pkg\"\n", &builtins);

        let main_uri = Url::parse("file:///main.m2").expect("valid uri");
        let text = "needsPackage \"Pkg\"\nPkg\n";
        workspace_index.index_file(&main_uri, text, &builtins);
        let document = document(text, &builtins);
        let tokens = collect_semantic_tokens(
            &document,
            &builtins,
            &workspace_index,
            &main_uri,
            &ServerSettings::defaults().semantic_tokens.clone(),
            false,
        );

        assert_eq!(
            token_type_at(&tokens, 1, 0),
            Some(M2SemanticTokenType::Package as u32)
        );
    }

    #[test]
    fn namespace_argument_selection_skips_muted_parts_but_not_empty_slots() {
        let text = concat!(
            "loadPackage(ignored;\"AfterMuted\")\n",
            "loadPackage(,\"AfterNull\")\n",
            "loadPackage(\"Muted\";)\n",
        );
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);

        assert_eq!(
            tokens
                .iter()
                .map(|token| token.token_type)
                .filter(|token_type| {
                    *token_type == M2SemanticTokenType::Package as u32
                        || *token_type == M2SemanticTokenType::String as u32
                })
                .collect::<Vec<_>>(),
            vec![
                M2SemanticTokenType::Package as u32,
                M2SemanticTokenType::String as u32,
                M2SemanticTokenType::String as u32,
            ]
        );
    }

    #[test]
    fn semantic_tokens_keep_exported_symbol_names_as_strings() {
        // `export`/`exportMutable` arguments name symbols defined in this package,
        // not modules. For `importFrom`/`exportFrom` only the first argument (the
        // package) is a namespace; the imported/exported symbol names are not.
        let text = concat!(
            "export {\"installMacro\", \"expandSource\"}\n",
            "exportMutable {\"state\"}\n",
            "importFrom(\"Core\", {\"first\", \"second\"})\n",
            "exportFrom(\"Pkg\", \"only\")\n",
        );
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());

        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);

        assert_eq!(
            tokens
                .iter()
                .map(|token| token.token_type)
                .filter(|token_type| {
                    *token_type == M2SemanticTokenType::Package as u32
                        || *token_type == M2SemanticTokenType::String as u32
                })
                .collect::<Vec<_>>(),
            vec![
                M2SemanticTokenType::String as u32,  // "installMacro"
                M2SemanticTokenType::String as u32,  // "expandSource"
                M2SemanticTokenType::String as u32,  // "state"
                M2SemanticTokenType::Package as u32, // importFrom "Core" — the package
                M2SemanticTokenType::String as u32,  // "first" — imported symbol
                M2SemanticTokenType::String as u32,  // "second" — imported symbol
                M2SemanticTokenType::Package as u32, // exportFrom "Pkg" — the package
                M2SemanticTokenType::String as u32,  // "only" — exported symbol
            ]
        );
    }

    #[test]
    fn only_protected_globals_are_marked_readonly() {
        let text = concat!(
            "newPackage \"Pkg\"\n",
            "exportMutable {\"counter\"}\n",
            "counter = 1\n",
            "bump = () -> counter = counter + 1\n",
            "shadow = counter -> counter\n",
            "debugLevel = 2\n",
            "protectedName\n",
            "export {\"fixed\"}\n",
            "fixed = 1\n",
            "shadowFixed = fixed -> fixed\n",
            "fixed\n",
        );
        let builtins = ObjectRegistry::load(concat!(
            "{\"kind\":\"symbol\",\"name\":\"debugLevel\",\"protected\":false}\n",
            "{\"kind\":\"symbol\",\"name\":\"protectedName\"}\n",
        ));
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);
        let is_readonly = |line: u32, column: u32| {
            token_at(&tokens, line, column)
                .unwrap_or_else(|| panic!("a token at {line}:{column}"))
                .token_modifiers_bitset
                & READONLY_MODIFIER
                != 0
        };

        assert!(!is_readonly(2, 0), "its definition");
        assert!(!is_readonly(3, 13), "an assignment in a function");
        assert!(!is_readonly(3, 23), "a use");
        assert!(!is_readonly(4, 9), "a parameter of the same name is local");
        assert!(!is_readonly(4, 20), "a use of that parameter");
        assert!(!is_readonly(5, 0), "an unprotected library global");
        assert!(is_readonly(6, 0), "a protected library global");
        assert!(!is_readonly(8, 0), "a package's own export definition");
        assert!(!is_readonly(10, 0), "a package's own export reference");
        assert!(
            !is_readonly(9, 14),
            "a parameter shadowing a protected export"
        );
        assert!(!is_readonly(9, 23), "the shadowing parameter's reference");

        let index = ObjectRegistry::load(crate::catalog::test_corpus());
        let indexed = DocumentSnapshot::from_text("debugLevel = 1\nideal 1\n".into(), &index)
            .expect("fixture should parse");
        let tokens = collect_tokens(&indexed, &index, false);
        let modifiers = |line| token_at(&tokens, line, 0).unwrap().token_modifiers_bitset;
        assert_eq!(
            modifiers(0) & READONLY_MODIFIER,
            0,
            "Core's debugLevel is mutable"
        );
        assert_ne!(
            modifiers(1) & READONLY_MODIFIER,
            0,
            "Core's ideal is protected"
        );
    }

    #[test]
    fn export_strings_use_the_roles_of_forward_definitions_and_synonyms() {
        let text = concat!(
            "newPackage \"Pkg\"\n",
            "export {\"f\", \"Alias\" => \"g\", \"marker\"}\n",
            "exportMutable {\"counter\", \"hook\"}\n",
            "f = x -> x\n",
            "g = method()\n",
            "counter = 1\n",
            "hook = x -> x\n",
            "f 1\n",
        );
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        for augments_syntax in [false, true] {
            let tokens = collect_tokens(&document, &builtins, augments_syntax);
            for (line, name, role) in [
                (1, "f", M2SemanticTokenType::Function),
                (1, "Alias", M2SemanticTokenType::Method),
                (1, "g", M2SemanticTokenType::Method),
                (1, "marker", M2SemanticTokenType::Symbol),
            ] {
                let text_line = text.lines().nth(line).unwrap();
                let column = text_line.find(&format!("\"{name}\"")).unwrap() as u32;
                let token = token_at(&tokens, line as u32, column).unwrap();
                assert_eq!(
                    token.token_type, role as u32,
                    "{name}, augments_syntax={augments_syntax}"
                );
                assert_eq!(token.length, name.len() as u32 + 2, "quotes included");
                assert_eq!(token.token_modifiers_bitset & DECLARATION_MODIFIER, 0);
            }
            // Plain mutable variables keep the surrounding string's style;
            // callable exports retain their function type without `readonly`.
            let counter_column = text.lines().nth(2).unwrap().find("counter").unwrap() as u32;
            assert_eq!(
                token_type_at(&tokens, 2, counter_column),
                Some(M2SemanticTokenType::String as u32)
            );
            let hook_column = text.lines().nth(2).unwrap().find("hook").unwrap() as u32;
            let hook = token_at(&tokens, 2, hook_column).unwrap();
            assert_eq!(hook.token_type, M2SemanticTokenType::Function as u32);
            assert_eq!(hook.token_modifiers_bitset & READONLY_MODIFIER, 0);
            assert_eq!(
                token_type_at(&tokens, 7, 0),
                Some(M2SemanticTokenType::Function as u32)
            );
        }
    }

    #[test]
    fn exported_functions_defined_in_loaded_files_receive_function_tokens() {
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let text = "newPackage \"Pkg\"\nexport {\"helper\"}\nload \"helper.m2\"\n";
        let document = document(text, &builtins);
        let workspace = WorkspaceIndex::default();
        workspace.index_file(
            &Url::parse("file:///helper.m2").unwrap(),
            "helper = x -> x\n",
            &builtins,
        );
        workspace.index_file(&Url::parse("file:///Pkg.m2").unwrap(), text, &builtins);
        let tokens = collect_semantic_tokens(
            &document,
            &builtins,
            &workspace,
            &Url::parse("file:///Pkg.m2").unwrap(),
            &ServerSettings::defaults().semantic_tokens.clone(),
            true,
        );
        let token = token_at(&tokens, 1, 8).unwrap();
        assert_eq!(token.token_type, M2SemanticTokenType::Function as u32);
        assert_eq!(token.length, 8);
    }

    #[test]
    fn semantic_tokens_classify_lookup_string_keys_as_properties() {
        // A string on the right of `#` / `#?` is a literal key (property). A
        // symbol key (`h#k`) is evaluated, so it stays an ordinary reference.
        let text = "a = h#\"first\"\nb = h#?\"second\"\nc = \"plain\"\n";
        let builtins = ObjectRegistry::default();
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);

        assert_eq!(
            tokens
                .iter()
                .map(|token| token.token_type)
                .filter(|token_type| {
                    *token_type == M2SemanticTokenType::Property as u32
                        || *token_type == M2SemanticTokenType::String as u32
                })
                .collect::<Vec<_>>(),
            vec![
                M2SemanticTokenType::Property as u32, // h#"first"
                M2SemanticTokenType::Property as u32, // h#?"second"
                M2SemanticTokenType::String as u32,   // "plain"
            ]
        );
    }

    #[test]
    fn semantic_tokens_classify_dot_access_keys_as_properties() {
        // `name` is also a global variable, yet the quoted global key in `R.name`
        // and `R.?name` must still win as a property over any other role.
        let text = "name = 5\nx = R.name\ny = R.?name\n";
        let builtins = ObjectRegistry::default();
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);

        let property_count = tokens
            .iter()
            .filter(|token| token.token_type == M2SemanticTokenType::Property as u32)
            .count();
        // Exactly the two dot-access keys, not the `name = 5` binding on line 1.
        assert_eq!(property_count, 2);
    }

    #[test]
    fn string_valued_locals_remain_variables() {
        let text = "s := 1\nt := toString s\nt\n";
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);

        let tokens = collect_tokens(&document, &builtins, true);

        assert_eq!(
            tokens
                .iter()
                .filter(|token| token.token_type == M2SemanticTokenType::String as u32)
                .count(),
            0,
            "ordinary locals should not be recolored as string literals from inferred type"
        );
    }

    #[test]
    fn commands_are_functions() {
        let text = "saveClearAll := clearAll\nclearAll = new Command from { () -> () }\nprotect symbol clearAll";
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, true);

        assert_eq!(
            tokens
                .iter()
                .filter(|token| token.token_type == M2SemanticTokenType::Function as u32)
                .count(),
            4,
            "direct, aliased, and rebound commands plus protect are functions"
        );
        let quoted = token_at(&tokens, 2, 15).expect("the quoted clearAll is highlighted");
        assert_eq!(
            quoted.token_type,
            M2SemanticTokenType::Symbol as u32,
            "`symbol clearAll` names the symbol, so the Command binding does not apply"
        );
        let original = token_at(&tokens, 0, 16).expect("indexed clearAll is highlighted");
        assert_eq!(original.token_type, M2SemanticTokenType::Function as u32);
        assert_eq!(
            original.token_modifiers_bitset,
            (READONLY_MODIFIER | LIBRARY_CONST_MODIFIER)
        );
        let protect = token_at(&tokens, 2, 0).expect("protect is highlighted");
        assert_eq!(protect.token_type, M2SemanticTokenType::Function as u32);
        assert_eq!(
            protect.token_modifiers_bitset,
            DEFAULT_LIBRARY_MODIFIER | (READONLY_MODIFIER | LIBRARY_CONST_MODIFIER)
        );
    }

    #[test]
    fn manipulators_are_functions() {
        let text = "endl";
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, true);
        let token = token_at(&tokens, 0, 0).expect("endl should have a semantic token");

        assert_eq!(token.token_type, M2SemanticTokenType::Function as u32);
        assert_eq!(
            token.token_modifiers_bitset,
            (READONLY_MODIFIER | LIBRARY_CONST_MODIFIER)
        );
    }

    #[test]
    fn scripted_functors_are_functions() {
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let token = builtins
            .get_semantic_token("HH")
            .expect("HH should have builtin metadata");

        assert_eq!(token.token_type, M2SemanticTokenType::Function);
    }

    #[test]
    fn files_are_ordinary_variables() {
        let text = "stdio";
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, true);
        let token = token_at(&tokens, 0, 0).expect("stdio should have a semantic token");

        assert_eq!(token.token_type, M2SemanticTokenType::Variable as u32);
        assert_eq!(
            token.token_modifiers_bitset,
            (READONLY_MODIFIER | LIBRARY_CONST_MODIFIER)
        );
    }

    #[test]
    fn indexed_noncompiled_values_keep_library_origin_without_marking_local_aliases() {
        let text = "true\nlocalValue := true\nlocalValue";
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, true);

        let indexed = token_at(&tokens, 0, 0).expect("indexed true should be highlighted");
        assert_eq!(indexed.token_type, M2SemanticTokenType::Boolean as u32);
        assert_eq!(
            indexed.token_modifiers_bitset,
            (READONLY_MODIFIER | LIBRARY_CONST_MODIFIER)
        );

        let declaration = token_at(&tokens, 1, 0).expect("local declaration should be highlighted");
        assert_eq!(declaration.token_modifiers_bitset, DECLARATION_MODIFIER);
        let reference = token_at(&tokens, 2, 0).expect("local reference should be highlighted");
        assert_eq!(reference.token_modifiers_bitset, 0);
    }

    #[test]
    fn imported_index_tokens_use_scoped_role_without_core_provenance() {
        let corpus = concat!(
            "{\"kind\":\"meta\",\"default_loaded\":[\"Core\"]}\n",
            "{\"kind\":\"type\",\"name\":\"MethodFunction\",",
            "\"package\":\"$Core$Core\",\"class\":\"$Core$Type\",",
            "\"parent\":\"$Core$Function\",\"ancestors\":[\"$Core$Function\",\"$Core$Thing\"]}\n",
            "{\"kind\":\"methodFunction\",\"name\":\"pkgFn\",",
            "\"package\":\"$Pkg$Pkg\",\"class\":\"$Core$MethodFunction\",",
            "\"methods\":[{\"domain\":[],\"typicalValue\":null}]}\n",
        );
        let provider = ObjectRegistry::load(corpus);
        let text = "needsPackage \"Pkg\"\npkgFn";
        let document =
            DocumentSnapshot::from_text(text.to_string(), &provider).expect("fixture should parse");
        let workspace_index = WorkspaceIndex::default();
        let uri = Url::parse("file:///fixture.m2").expect("valid fixture uri");

        let tokens = collect_semantic_tokens(
            &document,
            document.object_registry(),
            &workspace_index,
            &uri,
            &ServerSettings::defaults().semantic_tokens.clone(),
            true,
        );
        let token = token_at(&tokens, 1, 0).expect("imported pkgFn should be highlighted");
        assert_eq!(token.token_type, M2SemanticTokenType::Method as u32);
        assert_eq!(token.token_modifiers_bitset & DEFAULT_LIBRARY_MODIFIER, 0);

        let document = DocumentSnapshot::from_text("pkgFn".to_string(), &provider)
            .expect("unimported fixture should parse");
        let tokens = collect_semantic_tokens(
            &document,
            document.object_registry(),
            &workspace_index,
            &uri,
            &ServerSettings::defaults().semantic_tokens.clone(),
            true,
        );
        let token = token_at(&tokens, 0, 0).expect("unassigned pkgFn should be highlighted");
        assert_eq!(token.token_type, M2SemanticTokenType::Variable as u32);
        assert_eq!(token.token_modifiers_bitset, 0);
    }

    #[test]
    fn parameter_references_use_parameter_semantic_token_type() {
        let symbol = crate::meta::Meta {
            symbol_kind: Some(SymbolKind::VARIABLE),
            binding_role: Some(BindingRole::Parameter),
            ..crate::meta::Meta::default()
        };
        let builtins = ObjectRegistry::default();

        assert_eq!(
            local_symbol_semantic_token(&symbol, &builtins).token_type,
            M2SemanticTokenType::Parameter
        );
    }

    #[test]
    fn builtin_type_tokens_do_not_use_custom_type_modifier() {
        assert_eq!(
            M2SemanticToken::new(M2SemanticTokenType::Type).modifiers,
            M2SemanticTokenModifiers::default()
        );
    }

    #[test]
    fn builtin_function_role_does_not_bake_in_provenance_modifier() {
        assert_eq!(
            M2SemanticToken::new(M2SemanticTokenType::Function).modifiers,
            M2SemanticTokenModifiers::default()
        );
    }

    #[test]
    fn builtin_constructor_like_names_do_not_emit_constructor_modifier() {
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let token = builtins
            .get_semantic_token("toString")
            .expect("toString should have builtin metadata");

        assert_eq!(token.token_type, M2SemanticTokenType::Method);
    }

    #[test]
    fn option_table_keys_in_function_bodies_are_optional_parameters() {
        let text = concat!(
            "g = method(Options => {verbose => false})\n",
            "g ZZ := o -> n -> o.verbose\n",
            "h = {quiet => 1} >> o -> x -> (o.quiet, o#quiet)\n",
            "q = r -> r.other\n",
        );
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);
        let optional = M2SemanticTokenModifier::OptionalParameter.bit();

        for (line, needle, occurrence) in [
            (0, "verbose", 0),
            (1, "verbose", 0),
            (2, "quiet", 0),
            (2, "quiet", 1),
            (2, "quiet", 2),
        ] {
            let text_line = text.lines().nth(line).unwrap();
            let column = text_line.match_indices(needle).nth(occurrence).unwrap().0 as u32;
            let token = token_at(&tokens, line as u32, column).unwrap();
            assert_eq!(token.token_type, M2SemanticTokenType::Property as u32);
            assert_eq!(
                token.token_modifiers_bitset & optional,
                optional,
                "{line}:{column}"
            );
        }
        let other = token_at(
            &tokens,
            3,
            text.lines().nth(3).unwrap().find("other").unwrap() as u32,
        )
        .unwrap();
        assert_eq!(other.token_modifiers_bitset & optional, 0);
    }

    #[test]
    fn only_keys_denoting_symbols_are_optional_parameters() {
        // A protected symbol and an unresolved name are symbols, so they are
        // keys. A name bound to a function, a string, and a local are values
        // there and keep their own tokens. Keys are options only in the
        // parenthesized arguments of a function taking options.
        let text = concat!(
            "local1 = 3\n",
            "f = method(Options => {Strategy => 1, myKey => 1, Degree => 1})\n",
            "f(x, Strategy => 4, myKey => 7, degree => 1, \"Degree\" => 2, local1 => 5)\n",
            "f {Braced => 1}; g(x, Unknown => 1); new Enum from {Variant => ZZ}",
        );
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);
        let optional = M2SemanticTokenModifier::OptionalParameter.bit();
        let token = |line: u32, key: &str| {
            let column = text.lines().nth(line as usize).unwrap().find(key).unwrap();
            token_at(&tokens, line, column as u32).unwrap()
        };
        let at = |key: &str| token(2, key);

        for key in ["Braced", "Unknown", "Variant"] {
            assert_eq!(token(3, key).token_modifiers_bitset & optional, 0, "{key}");
        }
        for key in ["Strategy", "myKey"] {
            let token = at(key);
            assert_eq!(
                token.token_type,
                M2SemanticTokenType::Property as u32,
                "{key}"
            );
            assert_eq!(token.token_modifiers_bitset & optional, optional, "{key}");
        }
        for key in ["degree", "\"Degree\"", "local1"] {
            assert_eq!(at(key).token_modifiers_bitset & optional, 0, "{key}");
        }
        assert_eq!(
            at("\"Degree\"").token_type,
            M2SemanticTokenType::String as u32
        );
    }

    #[test]
    fn option_keys_keep_option_and_binding_protection_modifiers() {
        let text = concat!(
            "f = method(Options => {Strategy => null, custom => null})\n",
            "f(x, Strategy => Linear, custom => 7)",
        );
        let call = text.lines().nth(1).unwrap();
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);

        let builtin = token_at(
            &tokens,
            1,
            call.find("Strategy").expect("fixture contains Strategy") as u32,
        )
        .expect("builtin option key is highlighted");
        assert_eq!(
            builtin.token_modifiers_bitset,
            OPTION_MODIFIER | (READONLY_MODIFIER | LIBRARY_CONST_MODIFIER)
        );

        let custom = token_at(
            &tokens,
            1,
            call.find("custom").expect("fixture contains custom") as u32,
        )
        .expect("custom option key is highlighted");
        assert_eq!(custom.token_modifiers_bitset, OPTION_MODIFIER);
        let value = token_at(&tokens, 1, call.find("Linear").unwrap() as u32)
            .expect("the option value retains its normal token");
        assert_eq!(value.token_type, M2SemanticTokenType::Symbol as u32);
        assert_eq!(
            value.token_modifiers_bitset,
            (READONLY_MODIFIER | LIBRARY_CONST_MODIFIER)
        );
    }

    #[test]
    fn local_types_use_type_tokens_and_binding_sites_are_declarations() {
        let text = "TokenStream = new Type of List\nTokenStream\n";
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);

        let declaration = token_at(&tokens, 0, 0).expect("type declaration is highlighted");
        assert_eq!(declaration.token_type, M2SemanticTokenType::Type as u32);
        assert_eq!(
            declaration.token_modifiers_bitset & DECLARATION_MODIFIER,
            DECLARATION_MODIFIER
        );

        let reference = token_at(&tokens, 1, 0).expect("type reference is highlighted");
        assert_eq!(reference.token_type, M2SemanticTokenType::Type as u32);
        assert_eq!(reference.token_modifiers_bitset & DECLARATION_MODIFIER, 0);
    }

    #[test]
    fn semantic_tokens_never_emit_zero_length_entries() {
        let text = "f ZZ := x -> x";
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);

        assert!(tokens.iter().all(|token| token.length > 0));
    }

    /// A library functor is a function of the `functor` kind, and the other
    /// kinds that library objects can have are marked the same way.
    #[test]
    fn library_objects_carry_their_algebraic_kind() {
        let text = "HH\nZZ\nMatrix\n";
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);
        let kind = |line| {
            let token = token_at(&tokens, line, 0).expect("highlighted");
            (token.token_type, token.token_modifiers_bitset)
        };
        let (token_type, modifiers) = kind(0);
        assert_eq!(token_type, M2SemanticTokenType::Function as u32);
        assert_ne!(modifiers & M2SemanticTokenModifier::Functor.bit(), 0);
        let (token_type, modifiers) = kind(1);
        assert_eq!(token_type, M2SemanticTokenType::Type as u32);
        assert_ne!(modifiers & M2SemanticTokenModifier::Ring.bit(), 0);
        let (_, modifiers) = kind(2);
        assert_eq!(modifiers & M2SemanticTokenModifier::Morphism.bit(), 0);
    }

    /// A value of an algebraic kind carries it: a ring is a type that is also a
    /// `ring`, an ideal or module a `module`, a matrix a `morphism`. Elements,
    /// which only live over a ring, are `algebraic`; numbers and lists are not.
    #[test]
    fn values_living_over_a_ring_are_algebraic_and_rings_stay_types() {
        let text = concat!(
            "R = QQ[x,y]\n",
            "I = ideal(x^2,y)\n",
            "Q = R/I\n",
            "M = Q^2\n",
            "x\n",
            "A = matrix {{x}}\n",
            "f = x^2\n",
            "n = 3\n",
            "L = {1}\n",
        );
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);
        let algebraic = M2SemanticTokenModifier::Algebraic.bit();
        let ring = M2SemanticTokenModifier::Ring.bit();
        let module = M2SemanticTokenModifier::Module.bit();
        let morphism = M2SemanticTokenModifier::Morphism.bit();

        for (line, token_type, modifiers) in [
            (0, M2SemanticTokenType::Type, ring),
            (1, M2SemanticTokenType::Variable, module),
            (2, M2SemanticTokenType::Type, ring),
            (3, M2SemanticTokenType::Variable, module),
            (4, M2SemanticTokenType::Variable, algebraic),
            (5, M2SemanticTokenType::Variable, morphism),
            (6, M2SemanticTokenType::Variable, algebraic),
            (7, M2SemanticTokenType::Variable, 0),
            (8, M2SemanticTokenType::Variable, 0),
        ] {
            let token = token_at(&tokens, line, 0)
                .unwrap_or_else(|| panic!("line {line} should be highlighted"));
            assert_eq!(token.token_type, token_type as u32, "line {line}");
            assert_eq!(
                token.token_modifiers_bitset & !DECLARATION_MODIFIER,
                modifiers,
                "line {line}"
            );
        }
    }

    #[test]
    fn ring_generators_have_the_algebraic_modifier_on_declarations_and_references() {
        let text = "R = RR[x, y]\nx\ny\nz = x\nz\nx = 7\nx\n";
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);
        let generator = M2SemanticTokenModifier::Algebraic.bit();

        for (line, column) in [(0, 7), (0, 10), (1, 0), (2, 0), (3, 4)] {
            let token = token_at(&tokens, line, column).expect("generator is highlighted");
            assert_eq!(
                token.token_modifiers_bitset & generator,
                generator,
                "{line}:{column}"
            );
        }
        for (line, column) in [(0, 0), (3, 0), (4, 0), (6, 0)] {
            let token = token_at(&tokens, line, column).expect("value is highlighted");
            assert_eq!(
                token.token_modifiers_bitset & generator,
                0,
                "{line}:{column}"
            );
        }
    }

    #[test]
    fn indexed_generator_tokens_cover_only_registered_entries() {
        let text = "R = QQ[x_0 .. x_2]\nx_1\nx\nx_3\nx_0 + x_2\n";
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);
        let generator = M2SemanticTokenModifier::Algebraic.bit();

        for (line, column) in [(0, 7), (0, 14), (1, 0), (4, 0), (4, 6)] {
            let token = token_at(&tokens, line, column).expect("generator is highlighted");
            assert_eq!(
                token.token_modifiers_bitset & generator,
                generator,
                "{line}:{column}"
            );
            assert_eq!(token.length, 3, "the whole indexed variable is highlighted");
        }
        for line in [2, 3] {
            let token = token_at(&tokens, line, 0).expect("table is highlighted");
            assert_eq!(token.token_modifiers_bitset & generator, 0);
        }
        let standard_tokens = collect_semantic_tokens(
            &document,
            &builtins,
            &WorkspaceIndex::default(),
            &Url::parse("file:///fixture.m2").unwrap(),
            &SemanticTokenSettings {
                standard_only: true,
                ..ServerSettings::defaults().semantic_tokens.clone()
            },
            false,
        );
        // Under `standardOnly` an algebraic variable is a variable.
        assert!(standard_tokens
            .iter()
            .all(|token| token.token_modifiers_bitset & generator == 0));
        assert_eq!(
            token_at(&standard_tokens, 1, 0).map(|token| token.token_type),
            Some(M2SemanticTokenType::Variable as u32)
        );
    }

    /// A subscript spelling one object of the kind of one of its parts reads
    /// as one token: `3_R` a number, `RR_53` a ring. Any other subscript
    /// keeps its parts, with `_` a plain operator: a generator of `R` in
    /// `R_0`, a number in `L_0`. A member access `L#0` marks its operator an
    /// accessor and its literal selector a member. The membership tests `#?`
    /// and `.?` select nothing and are plain operators.
    #[test]
    fn constant_subscripts_are_single_tokens_and_accesses_keep_their_parts() {
        let text = "R = QQ[x, y]\n3_R + R_0\nRR_53\nL = {1, 2}\nL_0\nR_i\nL#0\nL#?0\nL.?k\n";
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);
        let generator = M2SemanticTokenModifier::Algebraic.bit();
        let access = M2SemanticTokenModifier::MemberAccess.bit();

        for (line, column, length, token_type) in [
            (1, 0, 3, M2SemanticTokenType::Number),
            (2, 0, 5, M2SemanticTokenType::Type),
        ] {
            let token = token_at(&tokens, line, column).expect("subscript is highlighted");
            assert_eq!(token.length, length, "{line}:{column} is one token");
            assert_eq!(token.token_type, token_type as u32, "{line}:{column}");
        }
        for (line, column, token_type, modifiers) in [
            (
                1,
                6,
                M2SemanticTokenType::Type,
                M2SemanticTokenModifier::Ring.bit(),
            ),
            (1, 7, M2SemanticTokenType::Operator, 0),
            (1, 8, M2SemanticTokenType::Variable, generator),
            (4, 1, M2SemanticTokenType::Operator, 0),
            (4, 2, M2SemanticTokenType::Number, 0),
            (5, 1, M2SemanticTokenType::Operator, 0),
            (6, 1, M2SemanticTokenType::Operator, access),
            (6, 2, M2SemanticTokenType::Property, 0),
        ] {
            let token = token_at(&tokens, line, column).expect("access part is highlighted");
            assert_eq!(token.length, 1, "{line}:{column} is one part");
            assert_eq!(token.token_type, token_type as u32, "{line}:{column}");
            assert_eq!(token.token_modifiers_bitset, modifiers, "{line}:{column}");
        }
        for line in [7, 8] {
            let token = token_at(&tokens, line, 1).expect("membership test is highlighted");
            assert_eq!(token.length, 2, "{line}: the whole operator");
            assert_eq!(token.token_type, M2SemanticTokenType::Operator as u32);
            assert_eq!(token.token_modifiers_bitset, 0, "{line}: no memberAccess");
        }
    }

    #[test]
    fn document_options_and_values_are_documentation_with_standard_types() {
        use crate::package_documentation::DocumentOption;

        let builtins = ObjectRegistry::default();
        for option in DocumentOption::iter() {
            let text = format!("document {{ {option} => {{\"value\"}} }}\n");
            let document = document(&text, &builtins);
            for augments_syntax in [false, true] {
                let tokens = collect_tokens(&document, &builtins, augments_syntax);
                let tag = token_at(&tokens, 0, "document { ".len() as u32).unwrap();
                assert_eq!(
                    tag.token_type,
                    M2SemanticTokenType::Keyword as u32,
                    "{option}"
                );
                assert_eq!(
                    tag.token_modifiers_bitset,
                    M2SemanticTokenModifier::Documentation.bit(),
                    "{option}"
                );
                let value = token_at(&tokens, 0, text.find("value").unwrap() as u32).unwrap();
                // A bare name in an item list names the item.
                let expected_type = match option {
                    DocumentOption::Key | DocumentOption::SeeAlso => M2SemanticTokenType::String,
                    DocumentOption::Inputs => M2SemanticTokenType::Parameter,
                    DocumentOption::Outputs => M2SemanticTokenType::Variable,
                    _ => M2SemanticTokenType::String,
                };
                assert_eq!(value.token_type, expected_type as u32, "{option}");
                let tag_modifier =
                    if matches!(option, DocumentOption::Key | DocumentOption::SeeAlso) {
                        M2SemanticTokenModifier::DocumentTag.bit()
                    } else {
                        0
                    };
                assert_eq!(
                    value.token_modifiers_bitset,
                    tag_modifier | M2SemanticTokenModifier::Documentation.bit(),
                    "{option}"
                );
            }
        }
    }

    #[test]
    fn every_simple_doc_section_is_a_documentation_annotation() {
        use crate::package_documentation::SimpleDocKeyword;

        let text = concat!(
            "doc ///\nNode\n",
            "  Key\n    page\n  Headline\n    title\n",
            "  Usage\n    f x\n  Inputs\n    x:ZZ\n  Outputs\n    :ZZ\n",
            "  Consequences\n    Item\n      result\n",
            "  Description\n    Text\n      prose\n    Example\n      1\n",
            "    CannedExample\n      2\n    Tree\n      page\n    Pre\n      text\n",
            "    Code\n      PARA \"text\"\n",
            "  Synopsis\n    Heading\n      title\n    BaseFunction\n      f\n",
            "  Acknowledgement\n    thanks\n  Contributors\n    authors\n",
            "  References\n    reference\n  Citation\n    citation\n",
            "  Caveat\n    warning\n  SeeAlso\n    page\n  Subnodes\n    page\n",
            "  SourceCode\n    f\n  ExampleFiles\n    data.txt\n///\n",
        );
        let builtins = ObjectRegistry::default();
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, true);
        let documentation = M2SemanticTokenModifier::Documentation.bit();
        for keyword in SimpleDocKeyword::iter() {
            let markup = document
                .package_documentation()
                .markup()
                .iter()
                .find(|markup| {
                    matches!(markup.kind, DocumentationMarkupKind::SectionKeyword)
                        && text[markup.bytes.clone()] == keyword.to_string()
                })
                .unwrap_or_else(|| panic!("missing section {keyword}"));
            let position = document.position_for_byte(markup.bytes.start);
            let token = token_at(&tokens, position.line, position.character).unwrap();
            assert_eq!(
                token.token_type,
                M2SemanticTokenType::Keyword as u32,
                "{keyword}"
            );
            assert_eq!(
                token.token_modifiers_bitset & documentation,
                documentation,
                "{keyword}"
            );
        }
    }

    /// Quoted links and styled literals include both quote characters.
    #[test]
    fn documentation_literal_highlights_include_quotes() {
        let text = r#"doc ///
Key
  page
Description
  Text
    @TO "Matrix"@ and @TT "code"@.
///
"#;
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, true);
        for (literal, kind) in [
            (r#""Matrix""#, M2SemanticTokenType::Type),
            (r#""code""#, M2SemanticTokenType::String),
        ] {
            let position = document.position_for_byte(text.find(literal).unwrap());
            let token = token_at(&tokens, position.line, position.character).unwrap();
            assert_eq!(token.token_type, kind as u32);
            assert_eq!(token.length, literal.len() as u32);
        }
    }

    /// SimpleDoc retains markup boundaries and separates transcript prompts and output from code.
    #[test]
    fn simple_doc_markup_and_transcript_boundaries() {
        let text = r#"doc ///
Key
  page
Description
  Text
    @TO "Matrix"@ and {\tt curated}, then @TO Matrix@.
  CannedExample
    i1 : matrix {{1,2}}
    o1 = file://result/123
    output continues 456
    i2 : (3 + 4)
///
"#;
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        for augments in [false, true] {
            let tokens = collect_tokens(&document, &builtins, augments);
            for (needle, kind) in [
                ("@TO", M2SemanticTokenType::Macro),
                ("@ and", M2SemanticTokenType::Macro),
                (r"{\tt", M2SemanticTokenType::Macro),
                ("curated", M2SemanticTokenType::String),
                ("i1 :", M2SemanticTokenType::String),
                ("o1 =", M2SemanticTokenType::String),
                ("456", M2SemanticTokenType::String),
                ("{{", M2SemanticTokenType::Delimiter),
                (",2", M2SemanticTokenType::Punctuation),
                ("(3", M2SemanticTokenType::Delimiter),
                ("3 +", M2SemanticTokenType::Number),
            ] {
                let position = document.position_for_byte(text.find(needle).unwrap());
                let token = token_at(&tokens, position.line, position.character).unwrap();
                assert_eq!(
                    token.token_type, kind as u32,
                    "{needle}, augments={augments}"
                );
            }
        }
    }

    #[test]
    fn nested_hypertext_and_tex_values_are_text_in_their_specific_styles() {
        let text = concat!(
            "document {Key => \"page\", BOLD {\"bold\", ITALIC \"italic\"},\n",
            "  ///plain {\\tt typed}///, \"escaped {\\\\bf strong}\"}\n",
        );
        let builtins = ObjectRegistry::default();
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, true);
        let markup = M2SemanticTokenModifier::Documentation.bit();
        for (needle, style) in [
            ("bold", M2SemanticTokenModifier::Strong),
            ("italic", M2SemanticTokenModifier::Emphasis),
            ("typed", M2SemanticTokenModifier::Monospace),
            ("strong", M2SemanticTokenModifier::Strong),
        ] {
            let position = document.position_for_byte(text.find(needle).unwrap());
            let token = token_at(&tokens, position.line, position.character).unwrap();
            assert_eq!(
                token.token_type,
                M2SemanticTokenType::String as u32,
                "{needle}"
            );
            assert_eq!(
                token.token_modifiers_bitset,
                markup | style.bit(),
                "{needle}"
            );
        }
    }

    #[test]
    fn hypertext_examples_inside_simple_doc_keep_code_types_and_context() {
        let text = "doc ///\nKey\n  page\nDescription\n  Text\n    @EXAMPLE \"303\"@\n///\n";
        let builtins = ObjectRegistry::default();
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, true);
        let position = document.position_for_byte(text.find("303").unwrap());
        let token = token_at(&tokens, position.line, position.character).unwrap();
        assert_eq!(token.token_type, M2SemanticTokenType::Number as u32);
        assert_eq!(
            token.token_modifiers_bitset,
            M2SemanticTokenModifier::Documentation.bit()
                | M2SemanticTokenModifier::Example.bit()
                | M2SemanticTokenModifier::InjectedCode.bit()
        );
    }

    #[test]
    fn documentation_context_reaches_examples_comments_and_tests_without_leaking() {
        let text = concat!(
            "-- attached documentation\n",
            "f = x -> x\n",
            "\n",
            "doc ///\n",
            "Key\n",
            "  f\n",
            "Description\n",
            "  Example\n",
            "    123\n",
            "  CannedExample\n",
            "    456\n",
            "///\n",
            "document {Key => f, EXAMPLE \"789\"}\n",
            "TEST ///101///\n",
            "outside = 202\n",
        );
        let builtins = ObjectRegistry::default();
        let document = document(text, &builtins);
        for augments_syntax in [false, true] {
            let tokens = collect_tokens(&document, &builtins, augments_syntax);
            let documentation = M2SemanticTokenModifier::Documentation.bit();
            let example = M2SemanticTokenModifier::Example.bit()
                | M2SemanticTokenModifier::InjectedCode.bit();
            let test = M2SemanticTokenModifier::Test.bit();
            assert_eq!(
                token_at(&tokens, 0, 0).unwrap().token_modifiers_bitset,
                documentation
            );
            for (line, column) in [
                (8, 4),
                (10, 4),
                (
                    12,
                    text.lines().nth(12).unwrap().find("789").unwrap() as u32,
                ),
            ] {
                let token = token_at(&tokens, line, column)
                    .unwrap_or_else(|| panic!("missing token at {line}:{column}"));
                assert_eq!(
                    token.token_type,
                    M2SemanticTokenType::Number as u32,
                    "{line}"
                );
                assert_eq!(
                    token.token_modifiers_bitset,
                    documentation | example,
                    "{line}"
                );
            }
            let token = token_at(&tokens, 13, 8).unwrap();
            assert_eq!(token.token_type, M2SemanticTokenType::Number as u32);
            assert_eq!(
                token.token_modifiers_bitset,
                test | M2SemanticTokenModifier::InjectedCode.bit()
            );
            for line in [1, 14] {
                let token = token_at(&tokens, line, 0).unwrap();
                assert_eq!(
                    token.token_modifiers_bitset & (documentation | example | test),
                    0
                );
            }
        }
    }

    #[test]
    fn algebraic_type_names_are_type_tokens() {
        let text = "PolynomialRing\nIdeal\nRingElement\n";
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);

        for line in 0..=2 {
            let token = token_at(&tokens, line, 0).expect("type name should be highlighted");
            assert_eq!(token.token_type, M2SemanticTokenType::Type as u32);
            assert_eq!(
                token.token_modifiers_bitset,
                (READONLY_MODIFIER | LIBRARY_CONST_MODIFIER)
            );
        }
    }

    #[test]
    fn legend_lists_every_variant_in_declaration_order() {
        let legend = M2SemanticToken::legend();
        for removed in ["command", "unresolved", "mutable"] {
            assert!(!legend
                .token_modifiers
                .iter()
                .any(|modifier| modifier.as_str() == removed));
        }

        assert_eq!(
            legend.token_types,
            M2SemanticTokenType::iter()
                .map(|token_type| token_type.lsp_type())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            legend.token_modifiers,
            M2SemanticTokenModifier::iter()
                .map(|modifier| modifier.lsp_modifier())
                .collect::<Vec<_>>()
        );
        for (index, token_type) in M2SemanticTokenType::iter().enumerate() {
            assert_eq!(token_type as usize, index, "{token_type:?}");
        }
        for (index, modifier) in M2SemanticTokenModifier::iter().enumerate() {
            assert_eq!(modifier.bit(), 1 << index, "{modifier:?}");
        }
    }

    /// Context modifiers collapse to their documented standard categories.
    #[test]
    fn standard_only_maps_context_modifiers() {
        use M2SemanticTokenModifier::*;
        let settings = SemanticTokenSettings {
            standard_only: true,
            ..ServerSettings::defaults().semantic_tokens.clone()
        };
        for modifier in M2SemanticTokenModifier::iter() {
            let expected = match modifier {
                Example | DocumentTag | Strong | Emphasis | Monospace | Url | File | Directory
                | Wikilink | Tex | Documentation => Documentation.bit(),
                Nonsense | Algebraic | Ring | Module | Morphism | Complex | Functor | Structure
                | Space | Abstract => Abstract.bit(),
                Declaration | DefaultLibrary | Readonly => modifier.bit(),
                _ => 0,
            };
            let token = M2SemanticToken::new(M2SemanticTokenType::Variable).with_modifier(modifier);
            assert_eq!(token.encode(&settings).1, expected, "{modifier:?}");
        }
    }

    #[test]
    fn standard_only_sends_only_standard_modifiers() {
        let standard_only = SemanticTokenSettings {
            standard_only: true,
            ..ServerSettings::defaults().semantic_tokens.clone()
        };
        let legend = M2SemanticToken::legend();
        let token = M2SemanticToken::new(M2SemanticTokenType::Function)
            .with_modifier(M2SemanticTokenModifier::OptionalParameter)
            .with_modifier(M2SemanticTokenModifier::DefaultLibrary)
            .with_modifier(M2SemanticTokenModifier::Readonly);

        assert_eq!(
            token.encode(&ServerSettings::defaults().semantic_tokens.clone()),
            (
                M2SemanticTokenType::Function as u32,
                DEFAULT_LIBRARY_MODIFIER | READONLY_MODIFIER | OPTION_MODIFIER
            )
        );
        let (token_type, modifiers) = token.encode(&standard_only);
        assert_eq!(
            legend.token_types[token_type as usize],
            SemanticTokenType::FUNCTION
        );
        assert_eq!(
            modifiers,
            DEFAULT_LIBRARY_MODIFIER | READONLY_MODIFIER,
            "option is custom, defaultLibrary and readonly are standard"
        );
        let (symbol_type, _) =
            M2SemanticToken::new(M2SemanticTokenType::Symbol).encode(&standard_only);
        assert_eq!(
            legend.token_types[symbol_type as usize],
            SemanticTokenType::ENUM_MEMBER
        );
        for token_type in M2SemanticTokenType::iter() {
            assert_eq!(
                M2SemanticToken::new(token_type).encode(&standard_only).0,
                if matches!(token_type, M2SemanticTokenType::EscapeSequence) {
                    M2SemanticTokenType::String as u32
                } else if matches!(token_type, M2SemanticTokenType::Boolean) {
                    M2SemanticTokenType::Variable as u32
                } else if matches!(
                    token_type,
                    M2SemanticTokenType::Delimiter | M2SemanticTokenType::Punctuation
                ) {
                    M2SemanticTokenType::Operator as u32
                } else {
                    token_type as u32
                }
            );
        }
    }

    #[test]
    fn compiled_runtime_facts_are_retained_regardless_of_package() {
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let mut compiled_functions = 0;

        for record in builtins.records_by_precedence() {
            let name = record.name.name();
            let token = builtins
                .get_semantic_token(name)
                .unwrap_or_else(|| panic!("{name} should have semantic metadata"));
            let is_compiled = ["CompiledFunction", "CompiledFunctionClosure"]
                .into_iter()
                .any(|parent| {
                    builtins.is_subtype(
                        &record.class,
                        &crate::object_registry::ObjectName::new(parent),
                    )
                });
            assert_eq!(token.compiled_callable.is_some(), is_compiled, "{name}");
            assert_eq!(
                token.modifiers.contains(M2SemanticTokenModifier::Readonly),
                record.protected,
                "{name}"
            );
            if is_compiled {
                compiled_functions += 1;
            }
        }
        assert!(compiled_functions > 0);
    }

    #[test]
    fn library_callables_are_classified_by_runtime_class() {
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let command = M2SemanticToken::new(M2SemanticTokenType::Function);
        for (name, expected) in [
            ("source", M2SemanticToken::new(M2SemanticTokenType::Method)),
            ("flatten", M2SemanticToken::new(M2SemanticTokenType::Method)),
            ("gcd", M2SemanticToken::new(M2SemanticTokenType::Method)),
            ("det", M2SemanticToken::new(M2SemanticTokenType::Method)),
            ("print", M2SemanticToken::new(M2SemanticTokenType::Function)),
            ("lines", M2SemanticToken::new(M2SemanticTokenType::Function)),
            ("id", M2SemanticToken::new(M2SemanticTokenType::Function)),
            ("Ext", M2SemanticToken::new(M2SemanticTokenType::Function)),
            ("exit", command),
            ("endl", command),
        ] {
            assert_eq!(
                builtins
                    .get_semantic_token(name)
                    .map(|token| token.token_type),
                Some(expected.token_type),
                "{name}"
            );
        }
    }

    #[test]
    fn method_installation_types_emit_type_parameters() {
        let text = "Ring Element := x -> x";
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());

        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);
        let token_types: Vec<u32> = tokens.iter().map(|t| t.token_type).collect();

        let type_param = M2SemanticTokenType::TypeAnnotation as u32;
        assert!(
            token_types.contains(&type_param),
            "Ring in method installation should be TypeParameter, got {:?}",
            token_types
        );
    }

    #[test]
    fn explicit_method_codomain_outranks_option_field_classification() {
        let text = "\
p = method(TypicalValue => List)
p(ZZ) := Array => x -> [x]
";
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());

        let document = document(text, &builtins);
        let tokens = collect_tokens(&document, &builtins, false);

        assert_eq!(
            token_type_at(&tokens, 1, 9),
            Some(M2SemanticTokenType::Annotation as u32),
            "the explicit Array codomain is an annotation, not a type parameter"
        );
        assert_eq!(
            token_type_at(&tokens, 1, 2),
            Some(M2SemanticTokenType::TypeAnnotation as u32),
            "the domain stays a type parameter"
        );
    }
}
