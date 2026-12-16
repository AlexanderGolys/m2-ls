//! Hover rendering for local analysis results and indexed builtin records.

pub mod layout;

/// When set, a hover over a builtin object ends with everything the index
/// and the call-site analysis know, for diagnosing wrong types.
const HOVER_DEBUG_ENV: &str = "M2_LS_HOVER_DEBUG";

/// What follows a signature in hover whose codomain is deduced, not stated.
const DEDUCED_CODOMAIN_COMMENT: &str = "  -- deduced";

use m2_syn::nodes::{BinaryOperator, Expr};
use m2_syn::{Span, Spanned};
use tower_lsp::lsp_types::*;

use crate::analysis::BindingView;
use crate::analysis::{
    Analysis, CallSignatureFacts, CallStaticFacts, CodomainOrigin, FunctionInfo, InferenceSession,
    InfixSyntax, KnownValue, MethodInstallation, MethodOptions, RingLineage, TypeChecker,
};
use crate::document::{DocumentSnapshot, SymbolAt};
use crate::object_registry::{ObjectKnowledge, ObjectName};
use crate::record_lsp::LspKnowledge;
use crate::record_lsp::{
    call_debug_lines, record_debug_lines, record_hover_with_package_and_usage,
    signature_usage_from_facts,
};
use crate::semantic_token::{local_symbol_semantic_token, SemanticTokenKnowledge};
use crate::source::{SourceNavigation, SyntaxSource};
use crate::workspace_index::{WorkspaceDefinitionKnowledge, WorkspaceDocumentationKnowledge};
use layout::HoverLayout;

/// The hover at `position` of the document `uri`: a local symbol renders
/// everything the analysis knows of its binding and of the function it
/// holds; a builtin/package object renders its record from the partition
/// that owns it (with call-context signature specialization); a name of
/// another file of the workspace renders what that file makes it. Each shows
/// the documentation page of the name, wherever in the workspace it is
/// written.
pub fn hover_response<W>(
    document: &DocumentSnapshot,
    uri: &Url,
    position: Position,
    knowledge: &(impl LspKnowledge + SemanticTokenKnowledge + ?Sized),
    workspace: &W,
) -> Option<Hover>
where
    W: WorkspaceDefinitionKnowledge + WorkspaceDocumentationKnowledge + ?Sized,
{
    let text = document.text();
    let analysis = document.analysis();

    if let Some(mention) = document.symbol_mention_at(position) {
        let name = mention.name(text);
        let mut hover = if let Some(binding) = document
            .mention_symbol(&mention)
            .filter(|_| !catalog_defines(document, name, knowledge))
        {
            BindingHover {
                name,
                binding,
                function: document.callable_at_position(position),
                pinned: None,
                code: document.declaration_code(binding),
                documentation: document
                    .documentation_for_binding(binding)
                    .map(|documentation| documentation.hover_markdown().to_string())
                    .or_else(|| workspace.documentation(name)),
                occurrence: OccurrenceValue::default(),
            }
            .into_hover(analysis, knowledge)
        } else if let Some((package, record)) =
            knowledge.get_record_with_package(&ObjectName(name.to_string()))
        {
            if record.callable().is_some()
                && document.object_registry().is_source_object(&record.id)
            {
                workspace_symbol_hover(name, uri, workspace)?
            } else {
                record_hover_with_package_and_usage(record, Some(&package), knowledge, None)
            }
        } else {
            workspace_symbol_hover(name, uri, workspace)?
        };
        hover.range = Some(mention.range());
        return Some(hover);
    }

    let hovered = HoveredSyntax::at(document, position)?;
    let node_text = hovered.text(document)?;

    if let Some(binding) = document
        .source_symbol_at(node_text, position)
        .filter(|_| !catalog_defines(document, node_text, knowledge))
    {
        let local_installation_signature =
            document
                .installing_assignment_at(position)
                .and_then(|assignment| {
                    analysis.local_method_installation_signature(assignment, document)
                });
        let pinned = local_installation_signature.map(|(_, signature)| signature);
        let documentation = pinned
            .and_then(|installation| document.documentation_for_installation(installation.id))
            .or_else(|| document.documentation_for_binding(binding))
            .map(|documentation| documentation.hover_markdown().to_string())
            .or_else(|| workspace.documentation(node_text));
        let occurrence = match hovered {
            HoveredSyntax::Symbol(SymbolAt {
                expression: Some(expression),
                ..
            }) => OccurrenceValue::of(expression, document, knowledge),
            _ => OccurrenceValue::default(),
        };
        return Some(
            BindingHover {
                name: node_text,
                binding,
                function: local_installation_signature
                    .map(|(method, _)| method)
                    .or_else(|| document.callable_at_position(position)),
                pinned,
                code: pinned
                    .and_then(|installation| document.installation_code(installation))
                    .or_else(|| document.declaration_code(binding)),
                documentation,
                occurrence,
            }
            .into_hover(analysis, knowledge),
        );
    }

    // Render from the partition that owns the record so an imported package
    // object shows its own documentation/signatures, not only a Core lookup.
    let Some((package, record)) =
        knowledge.get_record_with_package(&ObjectName(node_text.to_string()))
    else {
        return workspace_symbol_hover(node_text, uri, workspace);
    };
    if record.callable().is_some() && document.object_registry().is_source_object(&record.id) {
        return workspace_symbol_hover(node_text, uri, workspace);
    }
    let evidence = call_evidence_for_hover(&hovered, node_text, document, analysis, knowledge);
    let signature_usage = evidence.as_ref().and_then(|(_, signature_facts)| {
        signature_usage_from_facts(knowledge, record, signature_facts)
    });
    let mut hover = record_hover_with_package_and_usage(
        record,
        Some(&package),
        knowledge,
        signature_usage.as_ref(),
    );
    if std::env::var_os(HOVER_DEBUG_ENV).is_some() {
        let mut lines = record_debug_lines(record, knowledge);
        if let Some((facts, signature_facts)) = &evidence {
            lines.push("call:".to_string());
            lines.extend(call_debug_lines(
                knowledge,
                &facts.argument_types,
                signature_facts,
            ));
        }
        if let HoverContents::Markup(content) = &mut hover.contents {
            content.value = format!(
                "```text\n{}\n```\n\n---\n\n{}",
                lines.join("\n"),
                content.value
            );
        }
    }
    Some(hover)
}

/// Whether `name` is an object of the catalog that the document, as library
/// implementation code, defines itself: hover describes the catalog's object
/// rather than the document's assignment of it.
fn catalog_defines(
    document: &DocumentSnapshot,
    name: &str,
    knowledge: &(impl LspKnowledge + ?Sized),
) -> bool {
    document.properties().primary_code
        && knowledge
            .get_record_with_package(&ObjectName::new(name))
            .is_some_and(|(_, record)| !document.object_registry().is_source_object(&record.id))
}

/// What the cursor rests on for hover, with the expression around it.
enum HoveredSyntax<'a> {
    /// A symbol reading or binding a name.
    Symbol(SymbolAt<'a>),
    /// The operator of a binary operation.
    BinaryOperator {
        /// The operation it combines operands with.
        operation: &'a Expr,
        /// Where the operator is written.
        span: Span,
    },
    /// The operator of a prefix or postfix operation.
    UnaryOperator(Span),
}

impl<'a> HoveredSyntax<'a> {
    /// The hoverable syntax at `position`: a symbol that is no member key,
    /// or an operator token.
    fn at(document: &'a DocumentSnapshot, position: Position) -> Option<Self> {
        if let Some(symbol) = document.reference_symbol_at(position) {
            return Some(Self::Symbol(symbol));
        }
        let byte = document.byte_for_position(position)?;
        let covers = |span: &Span| {
            document
                .syntax_bytes(span)
                .is_some_and(|bytes| bytes.contains(&byte))
        };
        let innermost = *document.enclosing_expressions(position).last()?;
        match innermost {
            Expr::Prefix(prefix) => prefix.op.try_span().filter(covers).map(Self::UnaryOperator),
            Expr::Postfix(postfix) => postfix
                .op
                .try_span()
                .filter(covers)
                .map(Self::UnaryOperator),
            _ => {
                let span = innermost.infix_operands()?.operator_span.filter(covers)?;
                Some(Self::BinaryOperator {
                    operation: innermost,
                    span,
                })
            }
        }
    }

    /// The hovered source text.
    fn text<'source>(&self, document: &'source DocumentSnapshot) -> Option<&'source str> {
        match self {
            Self::Symbol(at) => document.text_for_syntax(at.symbol),
            Self::BinaryOperator { span, .. } | Self::UnaryOperator(span) => {
                document.text_for_syntax(span).map(str::trim)
            }
        }
    }
}

/// What the program determines of the value read at one occurrence of a
/// name, beyond what its binding records: `2^10` evaluated to `1024`, the
/// ring `S` a generator or a sum of generators lives in.
#[derive(Debug, Default)]
struct OccurrenceValue {
    /// The value itself.
    value: Option<KnownValue>,
    /// The ring the value is an element of.
    ring: Option<RingLineage>,
}

impl OccurrenceValue {
    /// What is determined of the value of `expression` of `document`.
    fn of<'a>(
        expression: &'a Expr,
        document: &'a DocumentSnapshot,
        knowledge: &(impl LspKnowledge + ?Sized),
    ) -> Self {
        let checker = TypeChecker::new(document.analysis(), knowledge);
        let session = InferenceSession::new(&checker, document, document.syntax());
        let value = session.evaluator().value(expression);
        let ring = session.ring_values(0).ring_of(expression);
        Self { value, ring }
    }
}

/// The hover of a name the document binds: what the analysis records of the
/// binding and the state the hovered occurrence reads, and of the function
/// it holds.
///
/// ````markdown
/// ```macaulay2
/// p = method(TypicalValue => List)
/// ```
/// method function · global
/// - **class** `MethodFunction`
/// - **typical value** `List`
/// - **arity** `1`
/// - **dispatch** `Thing`
/// - **option passing** none, methods are `x -> …`
///
/// **Methods**
/// ```macaulay2
/// p(ZZ) -> List
/// ```
/// ````
struct BindingHover<'a> {
    /// The name as written.
    name: &'a str,
    /// The binding and the state the hovered occurrence reads.
    binding: BindingView<'a>,
    /// The function the binding holds.
    function: Option<&'a FunctionInfo>,
    /// The installation the hovered assignment makes, which the code shows,
    /// so the methods list the others.
    pinned: Option<&'a MethodInstallation>,
    /// The code declaring the binding or making the installation.
    code: Option<&'a str>,
    /// The documentation page, Markdown.
    documentation: Option<String>,
    /// What is determined of the value the occurrence reads.
    occurrence: OccurrenceValue,
}

impl BindingHover<'_> {
    /// The hover, with types resolved against `analysis` and `knowledge`.
    fn into_hover(
        self,
        analysis: &Analysis,
        knowledge: &(impl SemanticTokenKnowledge + ?Sized),
    ) -> Hover {
        let state = self.binding.state;
        let relations = analysis.object_relations(knowledge);
        let class = state
            .inferred_type
            .as_ref()
            .filter(|class| !class.is_unknown())
            .and_then(|class| {
                class.subset_label(|generator| {
                    analysis.has_strict_subtype_at(generator, state.span.start, knowledge)
                })
            });
        let type_id = state.source_type.clone().or_else(|| {
            state
                .value_identity
                .as_ref()
                .and_then(|object| relations.type_id(object))
        });
        let ancestors = type_id
            .map(|type_id| {
                relations
                    .ancestor_names(&type_id)
                    .into_iter()
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let same_object = state
            .value_identity
            .as_ref()
            .and_then(|object| relations.object(object))
            .map(|record| &record.name)
            .or_else(|| self.function.and_then(FunctionInfo::indexed_callable))
            .filter(|name| name.name() != self.name);
        let ring = self
            .occurrence
            .ring
            .iter()
            .filter(|ring| !ring.is_native())
            .flat_map(RingLineage::rings);
        let layout = HoverLayout::new(self.code.unwrap_or(self.name))
            .with_tags(local_symbol_semantic_token(&self.binding, knowledge).descriptions())
            .with_tag(if self.binding.is_local() {
                "local"
            } else {
                "global"
            })
            .with_tags(state.is_ring_generator.then_some("ring generator"))
            .with_tags(
                self.function
                    .filter(|function| function.is_binary_method())
                    .map(|_| "binary"),
            )
            .with_field("class", class.map(HoverLayout::inline_code))
            .with_chain("parent", ancestors)
            .with_field(
                "value",
                self.occurrence
                    .value
                    .as_ref()
                    .or(state.known_value.as_ref())
                    .map(KnownValue::to_string),
            )
            .with_chain("ring", ring)
            .with_field("same object as", same_object.map(HoverLayout::inline_code))
            .with_field(
                "assignments",
                (self.binding.states.len() > 1).then(|| self.binding.states.len().to_string()),
            );
        match self.function {
            Some(function) => self.with_function_facts(layout, function, analysis),
            None => layout,
        }
        .with_documentation(self.documentation)
        .into_hover()
    }

    /// `layout` with what the analysis knows of `function`, the function
    /// the binding holds: its typical value, arity, dispatch, options, and
    /// methods besides the pinned one.
    fn with_function_facts(
        &self,
        layout: HoverLayout,
        function: &FunctionInfo,
        analysis: &Analysis,
    ) -> HoverLayout {
        let methods = analysis
            .effective_installations(function)
            .filter(|installation| {
                self.pinned.is_none_or(|pinned| {
                    installation.method.domain != pinned.method.domain
                        || installation.method.codomain != pinned.method.codomain
                })
            })
            .map(|installation| local_method_signature_code(self.name, function, installation));
        layout
            .with_field(
                "typical value",
                function
                    .typical_value
                    .as_ref()
                    .map(HoverLayout::inline_code),
            )
            .with_field("arity", function.dispatch.map(HoverLayout::inline_code))
            .with_field(
                "dispatch",
                function
                    .is_method_function()
                    .then(|| HoverLayout::inline_code(&function.dispatch_keys)),
            )
            .with_field(
                "option passing",
                function
                    .method_options()
                    .and_then(MethodOptions::description),
            )
            .with_names("options", function.declared_options.iter().flatten())
            .with_section(
                if self.pinned.is_some() {
                    "Other methods"
                } else {
                    "Methods"
                },
                methods,
            )
    }
}

/// The hover for `name` as another file of the workspace defines or documents
/// it, asked from the document `uri`: the code defining it, what it is, and
/// its documentation page.
fn workspace_symbol_hover<W>(name: &str, uri: &Url, workspace: &W) -> Option<Hover>
where
    W: WorkspaceDefinitionKnowledge + WorkspaceDocumentationKnowledge + ?Sized,
{
    let token = workspace.semantic_token(name, uri);
    let documentation = workspace.documentation(name);
    if token.is_none() && documentation.is_none() {
        return None;
    }
    let code = workspace
        .declaration_code(name, uri)
        .unwrap_or_else(|| name.to_string());
    Some(
        HoverLayout::new(code)
            .with_tags(token.map(|token| token.descriptions()).unwrap_or_default())
            .with_documentation(documentation)
            .into_hover(),
    )
}

/// The call site's argument facts and how the installed signatures sort by
/// them, for hover specialization: the argument types at the enclosing
/// application/operator, resolved against the loaded scope.
fn call_evidence_for_hover(
    hovered: &HoveredSyntax<'_>,
    node_text: &str,
    document: &DocumentSnapshot,
    analysis: &Analysis,
    knowledge: &(impl LspKnowledge + ?Sized),
) -> Option<(CallStaticFacts, CallSignatureFacts)> {
    let (facts, context): (_, &dyn Spanned) = match *hovered {
        HoveredSyntax::Symbol(SymbolAt {
            expression: Some(symbol),
            parent: Some(call @ Expr::Binary(application)),
            ..
        }) if matches!(application.op, BinaryOperator::Space(_))
            && std::ptr::eq(application.left.as_ref(), symbol) =>
        {
            (
                analysis.infer_call_static_facts(application, document, knowledge),
                call,
            )
        }
        HoveredSyntax::BinaryOperator { operation, .. } => {
            let operands = operation.infix_operands()?;
            (
                CallStaticFacts::operands(vec![
                    analysis.infer_expression_type(operands.left, document, knowledge),
                    analysis.infer_expression_type(operands.right, document, knowledge),
                ]),
                operation,
            )
        }
        _ => return None,
    };

    let callable = ObjectName::new(node_text);
    let signature_facts = analysis.infer_external_call_signature_facts(
        &callable,
        &facts,
        document.position_for_syntax(context)?,
        knowledge,
    )?;
    Some((facts, signature_facts))
}

/// The method `installation` of the method function `name` as the Macaulay2
/// code of a call, `f(ZZ) -> ZZ`; a codomain only deduced says so.
fn local_method_signature_code(
    name: &str,
    method: &FunctionInfo,
    installation: &MethodInstallation,
) -> String {
    let signature = &installation.method;
    let domain = signature
        .domain
        .iter()
        .map(ObjectName::name)
        .collect::<Vec<_>>()
        .join(", ");
    let codomain = signature
        .codomain
        .as_ref()
        .or(method.typical_value.as_ref())
        .map(|codomain| format!(" -> {}", codomain.name()))
        .unwrap_or_default();
    let origin = match installation.codomain_origin {
        Some(CodomainOrigin::Deduction) => DEDUCED_CODOMAIN_COMMENT,
        _ => "",
    };
    format!("{name}({domain}){codomain}{origin}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object_registry::ObjectRegistry;
    use crate::record_lsp::SignatureUsage;
    use crate::workspace_index::WorkspaceIndex;
    use tower_lsp::lsp_types::{HoverContents, Range as TextRange};

    /// The hover at `position` of `document`, alone in its workspace.
    fn hover_at(
        document: &DocumentSnapshot,
        position: Position,
        knowledge: &(impl LspKnowledge + SemanticTokenKnowledge + ?Sized),
    ) -> Option<Hover> {
        let uri = Url::parse("file:///hover.m2").expect("the test URI parses");
        hover_response(
            document,
            &uri,
            position,
            knowledge,
            &WorkspaceIndex::default(),
        )
    }

    /// The key of `output.value` is the symbol `value`, not the builtin
    /// function `value` nor the parameter of that name, so it has no hover.
    /// The signature usage the call evidence at `hovered` gives `name`.
    fn usage_at(
        hovered: &HoveredSyntax<'_>,
        name: &str,
        document: &DocumentSnapshot,
        knowledge: &ObjectRegistry,
    ) -> Option<SignatureUsage> {
        let (_, signature_facts) =
            call_evidence_for_hover(hovered, name, document, document.analysis(), knowledge)?;
        signature_usage_from_facts(
            knowledge,
            knowledge.get_record(&ObjectName::new(name))?,
            &signature_facts,
        )
    }

    #[test]
    fn member_keys_have_no_hover() {
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());
        let document =
            DocumentSnapshot::from_text("f = value -> output.value\n".to_string(), &builtins)
                .expect("fixture should parse");

        assert!(hover_at(&document, pos!(0, 20), &builtins).is_none());
        assert!(hover_at(&document, pos!(0, 4), &builtins).is_some());
    }

    /// The Markdown of the hover at `position` of the document `text`,
    /// with the library catalog.
    fn hover_markdown(text: &str, position: Position) -> String {
        let index = ObjectRegistry::load(crate::catalog::test_corpus());
        let scoped = index.with_source_imports(text);
        let document =
            DocumentSnapshot::from_text(text.to_string(), &scoped).expect("fixture should parse");
        let hover = hover_at(&document, position, &scoped).expect("the name has a hover");
        let HoverContents::Markup(markup) = hover.contents else {
            panic!("hover should use markdown");
        };
        markup.value
    }

    #[test]
    fn local_hover_states_class_value_and_scope() {
        let markdown = hover_markdown("n := 2 + 3\nn\n", pos!(1, 0));

        assert!(
            markdown.starts_with("```macaulay2\nn := 2 + 3\n```\n"),
            "{markdown}"
        );
        assert!(markdown.contains("local"), "{markdown}");
        assert!(markdown.contains("- **class** `ZZ`"), "{markdown}");
        assert!(markdown.contains("- **value** 5"), "{markdown}");
    }

    #[test]
    fn local_hover_states_method_function_facts() {
        let text = "p = method(TypicalValue => List)\np(ZZ, ZZ) := (i, j) -> {i, j}\np\n";
        let markdown = hover_markdown(text, pos!(2, 0));

        assert!(markdown.contains("method function"), "{markdown}");
        assert!(
            markdown.contains("- **typical value** `List`"),
            "{markdown}"
        );
        assert!(markdown.contains("- **dispatch** `Thing`"), "{markdown}");
        assert!(
            markdown.contains("**Methods**\n```macaulay2\np(ZZ, ZZ) -> List\n```"),
            "{markdown}"
        );
    }

    #[test]
    fn local_method_installation_hover_pins_installed_signature() {
        let text = "p = method(TypicalValue => List)\np(ZZ, ZZ) := (i, j) -> {i, j}\np(CC, CC) := Array => (i, j) -> [i, j]\n";
        let markdown = hover_markdown(text, pos!(1, 0));

        assert!(markdown.contains("**Other methods**\n```macaulay2\np(CC, CC) -> Array\n```"));
        assert!(!markdown.contains("p(ZZ, ZZ) -> List"), "{markdown}");
    }

    #[test]
    fn repeated_domain_installations_pin_their_own_source_fact() {
        let text = concat!(
            "p = method()\n",
            "p ZZ := List => x -> x\n",
            "p ZZ := Array => x -> x\n",
        );
        let document = DocumentSnapshot::from_text(text.to_string(), &ObjectRegistry::default())
            .expect("fixture should parse");
        let analysis = document.analysis();

        for (line, expected_codomain) in [(1, "List"), (2, "Array")] {
            let (_, installation) = document
                .installing_assignment_at(pos!(line, 0))
                .and_then(|assignment| {
                    analysis.local_method_installation_signature(assignment, &document)
                })
                .expect("the source occurrence should resolve its installation identity");
            assert_eq!(
                installation.method.codomain.as_ref().map(ObjectName::name),
                Some(expected_codomain)
            );
        }
    }

    #[test]
    fn hover_shows_imported_package_documentation() {
        // Hovering an object from an imported package renders that package's own
        // documentation (resolved from the owning partition, not just Core).
        let text = "needsPackage \"JSON\"\ntoJSON\n";
        let document = DocumentSnapshot::from_text(text.to_string(), &ObjectRegistry::default())
            .expect("fixture should parse");
        let index = ObjectRegistry::load(crate::catalog::test_corpus());
        let scoped = index.with_source_imports(text);
        let hover = hover_at(&document, pos!(1, 0), &scoped)
            .expect("hover over an imported package object");
        let HoverContents::Markup(markup) = hover.contents else {
            panic!("imported-package hover should use markdown");
        };
        assert!(
            markup.value.contains("- **package** `JSON`"),
            "got: {}",
            markup.value
        );
        assert!(
            markup.value.contains("Encode Macaulay2 things as JSON"),
            "expected the JSON package doc body, got: {}",
            markup.value
        );
    }

    #[test]
    fn hover_resolves_local_wikilink_mentions() {
        let text = "-- use [[x]]\nx := 1\n";
        let document = DocumentSnapshot::from_text(text.to_string(), &ObjectRegistry::default())
            .expect("fixture should parse");
        let hover = hover_at(&document, pos!(0, 9), &ObjectRegistry::default())
            .expect("local documentation reference should have a hover");
        let HoverContents::Markup(markup) = hover.contents else {
            panic!("local hover should use markdown");
        };

        assert!(
            markup.value.starts_with("```macaulay2\nx := 1\n```"),
            "{}",
            markup.value
        );
        assert!(
            markup.value.contains("variable · local"),
            "{}",
            markup.value
        );
        assert_eq!(hover.range, Some(TextRange::new(pos!(0, 9), pos!(0, 10))));
    }

    #[test]
    fn hover_resolves_indexed_wikilink_mentions() {
        let text = "-- use [[ideal]]\nx := 1\n";
        let document = DocumentSnapshot::from_text(text.to_string(), &ObjectRegistry::default())
            .expect("fixture should parse");
        let index = ObjectRegistry::load(crate::catalog::test_corpus());
        let scoped = index.with_source_imports(text);
        let hover = hover_at(&document, pos!(0, 9), &scoped)
            .expect("indexed documentation reference should have a hover");
        let HoverContents::Markup(markup) = hover.contents else {
            panic!("indexed hover should use markdown");
        };

        assert!(
            markup.value.starts_with("```macaulay2\nideal\n```"),
            "got: {}",
            markup.value
        );
        assert_eq!(hover.range, Some(TextRange::new(pos!(0, 9), pos!(0, 14))));
    }

    #[test]
    fn local_hover_includes_attached_markdown_documentation() {
        let text = "-- Computes **the answer** with [[ideal]].\nanswer := 42\nanswer\n";
        let document = DocumentSnapshot::from_text(text.to_string(), &ObjectRegistry::default())
            .expect("fixture should parse");
        let hover = hover_at(&document, pos!(2, 2), &ObjectRegistry::default())
            .expect("documented binding should have a hover");
        let HoverContents::Markup(markup) = hover.contents else {
            panic!("local hover should use markdown");
        };

        assert!(markup
            .value
            .contains("Computes **the answer** with `ideal`."));
    }

    #[test]
    fn hover_call_context_specializes_builtin_method_signatures() {
        let text = "F := openOut \"test.oldvalues\"\n";
        let index = ObjectRegistry::load(crate::catalog::test_corpus());
        let scoped = index.with_source_imports("");
        let document =
            DocumentSnapshot::from_text(text.to_string(), &scoped).expect("fixture should parse");
        let hovered =
            HoveredSyntax::at(&document, pos!(0, 5)).expect("openOut should be hoverable");

        let usage = usage_at(&hovered, "openOut", &document, &scoped)
            .expect("openOut hover should resolve usage signatures");
        let signature = usage
            .pinned
            .expect("openOut hover should pin the String installation");

        assert_eq!(
            signature
                .signature
                .iter()
                .map(|id| id.0.as_str())
                .collect::<Vec<_>>(),
            vec!["openOut", "String"]
        );
        assert_eq!(
            signature
                .output_types
                .iter()
                .map(|id| id.0.as_str())
                .collect::<Vec<_>>(),
            vec!["File"]
        );
    }

    #[test]
    fn hover_call_context_specializes_operator_method_signatures() {
        let text = "x := 1\ny := 2\nz := x + y\n";
        let index = ObjectRegistry::load(crate::catalog::test_corpus());
        let scoped = index.with_source_imports("");
        let document =
            DocumentSnapshot::from_text(text.to_string(), &scoped).expect("fixture should parse");
        let hovered =
            HoveredSyntax::at(&document, pos!(2, 7)).expect("operator tokens should be hoverable");

        let usage = usage_at(&hovered, "+", &document, &scoped)
            .expect("+ hover should resolve usage signatures");
        let signature = usage
            .pinned
            .expect("+ hover should pin the ZZ, ZZ installation");

        assert_eq!(
            signature
                .signature
                .iter()
                .map(|id| id.0.as_str())
                .collect::<Vec<_>>(),
            vec!["+", "ZZ", "ZZ"]
        );
        assert_eq!(
            signature
                .output_types
                .iter()
                .map(|id| id.0.as_str())
                .collect::<Vec<_>>(),
            vec!["ZZ"]
        );
    }
}
