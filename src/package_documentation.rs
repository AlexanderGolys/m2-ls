//! Package documentation: the help pages a package writes in its source, in
//! either of the two formats Macaulay2 accepts.
//!
//! - **SimpleDoc**, a string passed to `doc` (or to `document`, or the
//!   deprecated `multidoc`): an off-side-rule outline of section keywords
//!   (`Key`, `Headline`, `Usage`, `Inputs`, `Description`, …) whose indented
//!   lines hold each section's content. [`simple_doc`] reads it exactly as the
//!   `SimpleDoc` package does.
//! - **Hypertext lists**, the older format: a list passed to `document`,
//!   holding `Key => …`, `Headline => …`, and the other documentation options
//!   as options, and the description as hypertext — strings and markup such as
//!   `PARA`, `TO`, and `EXAMPLE`. [`hypertext`] reads it from the syntax tree.
//!
//! Both produce the same facts, so every consumer handles one format-free
//! model:
//!
//! - one [`DocumentationNode`] per help page, with the keys it documents, its
//!   content rendered as Markdown for hover, and the code of its examples;
//! - the keys `undocumented` exempts from documentation;
//! - the names the documentation evaluates in the package — keys, links,
//!   `SeeAlso` entries, input types — which navigation follows and the
//!   diagnostics check;
//! - [`DocumentationMarkup`] spans that highlight the section keywords of
//!   SimpleDoc strings and the code documentation strings embed, token by
//!   token;
//! - [`DocumentationFault`]s: what `document` or `SimpleDoc` reject or warn
//!   about, which the diagnostics report.
//!
//! The examples of a node run in a separate session that has loaded the
//! package, one after another, when `installPackage` builds the
//! documentation. [`PackageDocumentation::example_sessions`] hands each
//! node's example code to the document as one [`PackageSessionCode`], which
//! is analyzed like a TEST block.

mod hypertext;
mod simple_doc;

use std::collections::HashMap;
use std::ops::Range;

use m2_syn::nodes::{Elements, Expr, ExprBinary, ExprQuote, Symbol};
use m2_syn::visit::{self, Visit};
use m2_syn::{Lex, Spanned, TokenTree};
use strum::{Display, EnumString, IntoStaticStr};
use tower_lsp::lsp_types::Range as TextRange;
use tower_lsp::lsp_types::{Position, TextEdit, Url, WorkspaceEdit};

use crate::analysis::{Analysis, QuotedName};
use crate::documentation::{DocumentationBlock, DocumentationTarget};
use crate::macaulay2::Macaulay2Conventions;
use crate::meta::BindingRole;
use crate::node_metadata::SyntaxSnapshot;
use crate::object_registry::ObjectName;
use crate::semantic_token::{lexical_semantic_token_type, M2SemanticTokenType};
use crate::source::{ByteRange, DocumentSource, DocumentSpan, SourceNavigation, SymbolMention};
use crate::source_package::{CodeFragment, PackageSessionCode, SourcePackages};
use crate::string_literal::{LiteralSource, StringDelimiter};
use crate::syntax::{Applications, BindingReferences, ExpressionSyntax};
use crate::util::TextRangeExt;

pub use hypertext::{DocumentOption, SimpleDocTranslation};
use hypertext::{HypertextMarkdown, SemanticMarkup, TexStrings};
pub use simple_doc::SimpleDocKeyword;

/// The functions that read SimpleDoc or hypertext documentation, as they are
/// called in package source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumString, IntoStaticStr, Display)]
#[strum(serialize_all = "camelCase")]
enum DocumentationFunction {
    /// `doc ///…///`: SimpleDoc.
    Doc,
    /// `multidoc ///…///`: the deprecated synonym of `doc`.
    Multidoc,
    /// `document {…}` for a hypertext list, `document ///…///` for SimpleDoc.
    Document,
    /// `undocumented {…}`: keys exempt from documentation.
    Undocumented,
}

/// Everything the documentation of one source file states.
#[derive(Debug, Default)]
pub struct PackageDocumentation {
    /// Documentation nodes parsed from source declarations.
    nodes: Vec<DocumentationNode>,
    /// Keys explicitly declared as lacking documentation.
    undocumented: Vec<DocumentationKey>,
    /// Object names mentioned by documentation links.
    referenced_names: Vec<ReferencedName>,
    /// Strings naming a documentation key by a symbol's name, such as `"f"`
    /// in `TO "f"`: names, but not ones the documentation evaluates.
    key_strings: Vec<DocumentSpan>,
    /// Every key a page documents and every key a link names, in source
    /// order.
    tag_mentions: Vec<TagMention>,
    /// Source spans classified as documentation markup.
    markup: Vec<DocumentationMarkup>,
    /// The source of each documentation tag: a key a page documents or a link
    /// names, which the markup inside it is a part of.
    tags: Vec<ByteRange>,
    /// Source intervals belonging to package documentation.
    documentation_ranges: Vec<ByteRange>,
    /// Multiline SimpleDoc sections, from their keyword through their last content line.
    section_ranges: Vec<TextRange>,
    /// Source intervals treated as executable documentation examples.
    example_ranges: Vec<ByteRange>,
    /// Malformed or inconsistent documentation entries found during extraction.
    faults: Vec<DocumentationFault>,
    /// Executable examples paired with their package-loading context.
    example_sessions: Vec<PackageSessionCode>,
    /// The `Inputs` and `Outputs` items of every page, each with its mentions.
    items: Vec<DocumentationItem>,
    /// Source extents of functions that contribute SimpleDoc documentation.
    simple_doc_functions: Vec<TextRange>,
}

/// One help page.
#[derive(Debug, Clone)]
pub struct DocumentationNode {
    /// The source writing the page: the `document` call of a hypertext list,
    /// the `Node` section of a SimpleDoc string listing several nodes, or the
    /// `doc` call of a SimpleDoc string holding one.
    pub range: TextRange,
    /// The keys the page documents, in source order: the first is the primary
    /// key, the others point to it.
    pub keys: Vec<DocumentationKey>,
    /// The page's content as Markdown.
    pub markdown: String,
    /// The page's example code, in the order the examples run.
    pub examples: Vec<CodeFragment>,
}

/// One key a page documents or `undocumented` exempts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentationKey {
    /// Where the key is written.
    pub range: TextRange,
    /// What the key names.
    pub subject: DocumentedSubject,
}

/// An `Inputs` or `Outputs` item of a page, and the text of the same page
/// naming it. In
///
/// ```m2
/// document {
///     Key => (exp, RingElement),
///     Usage => "exp x",
///     Inputs => {"x"},
///     Outputs => {{"the exponential of ", TT "x"}}
/// }
/// ```
///
/// the `"x"` of `Inputs` declares the item `x`, which the `x` of `Usage` and
/// the `TT "x"` mention. Monospace text promises nothing about what it names,
/// so only text spelling exactly an item of its own page is a mention.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentationItem {
    /// The name the item list gives the item.
    pub declaration: TextRange,
    /// The `Usage` names and monospace text spelling the name, in no order.
    pub mentions: Vec<TextRange>,
}

impl DocumentationItem {
    /// The declaration followed by every mention.
    pub fn occurrences(&self) -> impl Iterator<Item = TextRange> + '_ {
        std::iter::once(self.declaration).chain(self.mentions.iter().copied())
    }

    /// The occurrence the cursor at `position` touches.
    pub fn occurrence_at(&self, position: Position) -> Option<TextRange> {
        self.occurrences().find(|range| range.touches(position))
    }

    /// The edit writing `new_name` over every occurrence, in the document at `uri`.
    pub fn renamed(&self, uri: &Url, new_name: &str) -> WorkspaceEdit {
        let edits = self
            .occurrences()
            .map(|range| TextEdit::new(range, new_name.to_string()))
            .collect();
        WorkspaceEdit::new(HashMap::from([(uri.clone(), edits)]))
    }
}

/// A documentation tag written in source: a key a page documents, or the key
/// a link or a `SeeAlso` entry names. In
///
/// ```m2
/// doc ///
/// Node
///   Key
///     (area, ZZ)
///   Description
///     Text
///       See @TO "Using areas"@.
/// ///
/// ```
///
/// `(area, ZZ)` is a [`TagRole::Key`] of the page tagged `area(ZZ)`, and
/// `"Using areas"` a [`TagRole::Link`] to the page tagged `Using areas`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagMention {
    /// What the tag names.
    pub subject: DocumentedSubject,
    /// The source of the tag, the whole key expression or string literal.
    pub range: TextRange,
    /// Whether the tag is a page's key or a link to the page.
    pub role: TagRole,
}

/// What a [`TagMention`] does with the page its tag names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagRole {
    /// It is a key the page documents.
    Key,
    /// It links to the page: a `TO`, `TOH`, or `TO2` link, or a `SeeAlso`
    /// entry.
    Link,
}

/// What a documentation key names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentedSubject {
    /// A symbol or a page title, written as the symbol itself, `f`, or as a
    /// string: `"f"`, `"Using Graphs"`.
    Name(ObjectName),
    /// A method, written as the sequence `(f, ZZ, QQ)` of the method
    /// function and the types it is installed on.
    Method {
        /// Function expression owning this semantic context.
        function: ObjectName,
        /// Argument identities accepted by the method signature.
        domain: Vec<ObjectName>,
    },
    /// An optional argument of a function, written as the array `[f, Limit]`
    /// of the function and the option's symbol.
    OptionalArgument {
        /// Function expression owning this semantic context.
        function: ObjectName,
        /// Name of the callable option being checked.
        option: ObjectName,
    },
    /// Anything else, such as an operator installation
    /// (`(symbol +, ZZ, ZZ)`), kept as its Macaulay2 source.
    Expression(String),
}

/// How Macaulay2 identifies a documentation key: two keys with the same tag
/// document the same page. A symbol and a string naming it share a tag.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DocumentTag(String);

/// A name documentation evaluates in the package: a symbol in a key, a link, a
/// `SeeAlso` entry, or an input type.
#[derive(Debug, Clone)]
pub struct ReferencedName {
    /// The name as written.
    pub span: DocumentSpan,
    /// Whether the name is written in code or inside a SimpleDoc string.
    pub site: NameSite,
}

/// Where a [`ReferencedName`] is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameSite {
    /// In code, such as a hypertext list: the analysis already knows it.
    Code,
    /// Inside a SimpleDoc string: only the documentation knows it is a name.
    SimpleDoc,
}

/// A span of a documentation string that is not prose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentationMarkup {
    /// The bytes of the span.
    pub bytes: ByteRange,
    /// What the span is.
    pub kind: DocumentationMarkupKind,
}

/// What a [`DocumentationMarkup`] span is. The code a SimpleDoc string
/// embeds — the expressions it evaluates in the package, such as keys,
/// `@TO f@` links, and `SeeAlso` entries, and the code it only shows, its
/// `Usage` lines and `CannedExample`s — is marked token by token, so it reads
/// as the code it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DocumentationMarkupKind {
    /// A section keyword, such as `Headline` or `Example`.
    SectionKeyword,
    /// A name, highlighted as what it names: a symbol of embedded code, or a
    /// string naming a documentation key by a symbol's name, the `f` of
    /// `TO "f"`.
    Name,
    /// A quoted documentation name, with lookup restricted to the literal content.
    QuotedName {
        /// First byte of the symbol name inside the string.
        start: usize,
        /// First byte following the symbol name.
        end: usize,
    },
    /// The option a key or a link names an optional argument by, the
    /// `Limit` of `[f, Limit]`.
    OptionName,
    /// The name an `Inputs` or `Outputs` item gives the argument or value it
    /// describes, the `n` of `n:ZZ`, or text of its page naming the item
    /// (see [`DocumentationItem`]).
    ItemName(ItemRole),
    /// Markup around documentation text: a delimiter of TeX markup, the
    /// `{\tt` and `}` of `{\tt x}`, or a hypertext constructor such as `TT`
    /// or `PARA`.
    TextMarkup,
    /// A hypertext constructor linking to another documentation page: `TO`,
    /// `TOH`, or `TO2`.
    LinkConstructor,
    /// Documentation text shown in a style: the content of TeX or hypertext
    /// markup, a preformatted block, or a page's headline.
    Styled(TextStyle),
    /// A literal, operator, or keyword of embedded code, highlighted as its
    /// syntax.
    Syntax(M2SemanticTokenType),
}

/// What an `Inputs` or `Outputs` item describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemRole {
    /// An argument the documented function takes: an `Inputs` item.
    Input,
    /// A value the documented function returns: an `Outputs` item.
    Output,
}

/// How documentation shows a span of its text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum TextStyle {
    /// Bold: `{\bf …}`, a headline.
    Strong,
    /// Emphasized or italic: `{\em …}`, `{\it …}`.
    Emphasis,
    /// Monospace: `{\tt …}`, code and preformatted hypertext, a `Pre`
    /// block.
    Monospace,
    /// The address of a web link, `\url{…}`, `HREF`, and the text a documentation
    /// link shows or the title of the page it names: `TO2 {key, "text"}`,
    /// `TO "page title"`.
    Url,
    /// TeX mathematics, `$…$`.
    Tex,
}

/// Something about documentation that `document` or `SimpleDoc` rejects or
/// warns about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentationFault {
    /// The source at fault.
    pub range: TextRange,
    /// What is wrong.
    pub kind: DocumentationFaultKind,
}

/// The kinds of [`DocumentationFault`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentationFaultKind {
    /// A SimpleDoc keyword that is not one of `expected`, where only those may
    /// start a section. A content line indented no deeper than the keyword
    /// above it reads as a keyword too.
    UnknownSimpleDocKeyword {
        /// Section or constructor keyword recognized in the documentation.
        keyword: String,
        /// Keywords or section kinds accepted at this location.
        expected: Vec<SimpleDocKeyword>,
    },
    /// An option of a hypertext list that is not a documentation option.
    UnknownDocumentOption {
        #[doc = "Name of the callable option being checked."]
        option: String,
    },
    /// A section given twice in one page.
    RepeatedSection {
        #[doc = "Section name associated with the documentation finding."]
        section: String,
    },
    /// A section missing the content it needs, described by `expectation`.
    EmptySection {
        /// Section name associated with the documentation finding.
        section: String,
        /// Explanation of the form required by this documentation section.
        expectation: &'static str,
    },
    /// A `Headline` or `Heading` continued on further lines.
    MultilineHeadline {
        #[doc = "Section name associated with the documentation finding."]
        section: String,
    },
    /// An `Inputs`/`Outputs` item whose first line does not name the item and
    /// its type around one `:` or `=>`.
    MalformedItem,
    /// An `@` opening a Macaulay2 expression in SimpleDoc text that no `@`
    /// closes; write `\@` for a literal `@`.
    UnmatchedAt,
    /// A Macaulay2 expression in SimpleDoc that does not parse.
    MalformedExpression,
    /// A SimpleDoc string mixing `Node` sections with the sections of a page.
    MixedNodes,
    /// Documentation options passed to `document` outside of its list.
    OptionsOutsideList,
    /// A documentation option whose value must be a list.
    ExpectedList {
        #[doc = "Name of the callable option being checked."]
        option: String,
    },
    /// `Inputs` or `Outputs` without the `Usage` they describe.
    UsageRequired,
    /// A page without a `Key`.
    MissingKey,
    /// A headline longer than the 100 characters Macaulay2 allows; it rejects
    /// one longer than 200 outright.
    HeadlineTooLong {
        #[doc = "Headline length measured against the documentation length limit."]
        length: usize,
    },
}

impl PackageDocumentation {
    /// The documentation written in the syntax of `source`, a file that
    /// declares `packages`, as `analysis` characterized it.
    pub fn collect(
        syntax: &SyntaxSnapshot,
        source: &(impl SourceNavigation + ?Sized),
        packages: &SourcePackages,
    ) -> Self {
        let mut collector = DocumentationCollector {
            source,
            documentation: Self::default(),
            evaluated_examples: Vec::new(),
        };
        let mut applications = Applications::default();
        syntax.visit(&mut applications);
        for call in applications.0 {
            let Some(function) = call
                .left
                .symbol_name()
                .and_then(|name| name.parse::<DocumentationFunction>().ok())
            else {
                continue;
            };
            collector.read_call(call, function, &call.right);
        }
        let mut documentation = collector.documentation;
        for fragment in collector.evaluated_examples {
            if let Some(node) = documentation.nodes.iter_mut().find(|node| {
                node.range.start <= fragment.range.start && fragment.range.end <= node.range.end
            }) {
                node.examples.push(fragment);
            }
        }
        for node in &mut documentation.nodes {
            node.examples.sort_by_key(|fragment| fragment.bytes.start);
            node.examples
                .dedup_by_key(|fragment| fragment.bytes.clone());
        }
        for mention in &mut documentation.tag_mentions {
            if documentation
                .nodes
                .iter()
                .flat_map(|node| &node.keys)
                .any(|key| key.range == mention.range)
            {
                mention.role = TagRole::Key;
            }
        }
        documentation
            .tag_mentions
            .sort_by_key(|mention| (mention.range.start, mention.range.end));
        documentation.tag_mentions.dedup();
        documentation.example_sessions = documentation
            .nodes
            .iter()
            .filter(|node| !node.examples.is_empty())
            .filter_map(|node| {
                Some(PackageSessionCode {
                    package: packages.session_package_at(node.range.start)?,
                    fragments: node.examples.clone(),
                })
            })
            .collect();
        documentation
    }

    /// Source regions occupied by documentation calls.
    pub fn documentation_ranges(&self) -> &[ByteRange] {
        &self.documentation_ranges
    }

    /// Foldable SimpleDoc sections, including nested nodes, descriptions, and examples.
    /// Trailing blank lines and the containing string's delimiter are excluded.
    pub fn section_ranges(&self) -> &[TextRange] {
        &self.section_ranges
    }

    /// Regions shown or executed as examples, including canned examples.
    pub fn example_ranges(&self) -> &[ByteRange] {
        &self.example_ranges
    }

    /// Every page, in source order.
    pub fn nodes(&self) -> &[DocumentationNode] {
        &self.nodes
    }

    /// The keys `undocumented` exempts from documentation.
    pub fn undocumented(&self) -> &[DocumentationKey] {
        &self.undocumented
    }

    /// The names the documentation evaluates in the package, in source order.
    pub fn referenced_names(&self) -> &[ReferencedName] {
        &self.referenced_names
    }

    /// Every key a page documents and every key a link names, in source
    /// order.
    pub fn tag_mentions(&self) -> &[TagMention] {
        &self.tag_mentions
    }

    /// The item whose declaration or mention the cursor at `position` touches.
    pub fn item_at(&self, position: Position) -> Option<&DocumentationItem> {
        self.items
            .iter()
            .find(|item| item.occurrence_at(position).is_some())
    }

    /// The tag the cursor at `position` is on, its delimiters included.
    pub fn tag_mention_at(&self, position: Position) -> Option<&TagMention> {
        self.tag_mentions
            .iter()
            .find(|mention| mention.range.start <= position && position < mention.range.end)
    }

    /// The keyword and code spans of documentation strings.
    pub fn markup(&self) -> &[DocumentationMarkup] {
        &self.markup
    }

    /// Whether `markup` is part of a documentation tag.
    pub fn is_tag(&self, markup: &DocumentationMarkup) -> bool {
        self.tags
            .iter()
            .any(|tag| tag.start <= markup.bytes.start && markup.bytes.end <= tag.end)
    }

    /// What `document` and `SimpleDoc` reject or warn about.
    pub fn faults(&self) -> &[DocumentationFault] {
        &self.faults
    }

    /// Where the functions the SimpleDoc package defines, `doc` and
    /// `multidoc`, are called, which needs the package loaded.
    pub fn simple_doc_functions(&self) -> &[TextRange] {
        &self.simple_doc_functions
    }

    /// The names only the documentation knows to be names — those SimpleDoc
    /// strings evaluate, and the strings naming a key by a symbol's name:
    /// hover and navigation follow them as symbol mentions.
    pub fn mentions(&self) -> impl Iterator<Item = SymbolMention> + '_ {
        self.referenced_names
            .iter()
            .filter(|name| name.site == NameSite::SimpleDoc)
            .map(|name| &name.span)
            .chain(&self.key_strings)
            .map(|span| SymbolMention::new(span.clone()))
    }

    /// Each page's example code as the session `installPackage` runs it in.
    pub fn example_sessions(&self) -> impl Iterator<Item = &PackageSessionCode> {
        self.example_sessions.iter()
    }

    /// The pages as hover documentation of what their primary keys name in
    /// the document: a binding of the documented symbol, or a method
    /// installation matching the documented method.
    pub fn documentation_blocks(&self, analysis: &Analysis) -> Vec<DocumentationBlock> {
        self.nodes
            .iter()
            .filter_map(|node| {
                let key = node.keys.first()?;
                let targets = key.subject.targets(analysis);
                (!targets.is_empty())
                    .then(|| DocumentationBlock::new(node.markdown.clone(), targets))
            })
            .collect()
    }
}

impl DocumentedSubject {
    /// What a key written as `expression` names.
    fn of_expression<N: SourceNavigation + ?Sized>(code: &Code<'_, N>, expression: &Expr) -> Self {
        if let Expr::Symbol(symbol) = expression {
            return Self::Name(ObjectName::new(symbol.text()));
        }
        if let Some(name) = code.content_text(expression) {
            return Self::Name(ObjectName::new(name));
        }
        if let Some((function, option)) = Self::optional_argument_parts(expression) {
            return Self::OptionalArgument {
                function: ObjectName::new(function.text()),
                option: ObjectName::new(option.text()),
            };
        }
        if let Expr::Sequence(_) = expression {
            let mut elements = expression.contained_expressions().into_iter();
            let function = elements.next().and_then(Self::symbol);
            let domain = elements.map(Self::symbol).collect::<Option<Vec<_>>>();
            if let (Some(function), Some(domain)) = (function, domain) {
                if !domain.is_empty() {
                    return Self::Method {
                        function: ObjectName::new(function.text()),
                        domain: domain
                            .iter()
                            .map(|parameter| ObjectName::new(parameter.text()))
                            .collect(),
                    };
                }
            }
        }
        Self::Expression(code.text(expression).split_whitespace().collect())
    }

    /// The symbol `expression` is, if it is exactly one.
    fn symbol(expression: &Expr) -> Option<&Symbol> {
        match expression {
            Expr::Symbol(symbol) => Some(symbol),
            _ => None,
        }
    }

    /// The function and the option of `expression` when it is a key of an
    /// optional argument, the array `[f, Limit]`.
    fn optional_argument_parts(expression: &Expr) -> Option<(&Symbol, &Symbol)> {
        let Expr::Array(_) = expression else {
            return None;
        };
        match expression.contained_expressions()[..] {
            [function, option] => Some((Self::symbol(function)?, Self::symbol(option)?)),
            _ => None,
        }
    }

    /// The tag Macaulay2 files the documentation of the subject under.
    pub fn tag(&self) -> DocumentTag {
        DocumentTag(match self {
            Self::Name(name) => name.name().to_string(),
            Self::Method { function, domain } => format!(
                "{}({})",
                function.name(),
                domain
                    .iter()
                    .map(ObjectName::name)
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            Self::OptionalArgument { function, option } => {
                format!("[{},{}]", function.name(), option.name())
            }
            Self::Expression(source) => source.clone(),
        })
    }

    /// The name hover finds the subject's page under: the symbol, the
    /// method function, or the option's symbol.
    pub fn documented_name(&self) -> Option<&ObjectName> {
        match self {
            Self::Name(name) => Some(name),
            Self::Method { function, .. } => Some(function),
            Self::OptionalArgument { option, .. } => Some(option),
            Self::Expression(_) => None,
        }
    }

    /// What the subject names among the definitions `analysis` found: the
    /// global bindings of a documented symbol, or the installations of a
    /// documented method on exactly its domain.
    fn targets(&self, analysis: &Analysis) -> Vec<DocumentationTarget> {
        match self {
            Self::Name(name) => analysis
                .binding_states()
                .filter(|binding| {
                    binding.role == BindingRole::Ordinary
                        && binding.state.scope_idx == 0
                        && binding.name == *name
                })
                .map(|binding| DocumentationTarget::Binding {
                    binding_id: binding.binding_id,
                    state_span: binding.state.span,
                    name: binding.name.clone(),
                })
                .collect(),
            Self::Method { function, domain } => analysis
                .installations()
                .iter()
                .filter(|installation| {
                    installation.method.head.name() == function
                        && installation.method.domain == *domain
                })
                .map(|installation| DocumentationTarget::Installation {
                    installation_id: installation.id,
                    name: function.clone(),
                    anchor: installation.span,
                })
                .collect(),
            Self::OptionalArgument { .. } | Self::Expression(_) => Vec::new(),
        }
    }
}

/// The content of one page, assembled section by section into the Markdown
/// hover shows, laid out as the pages of the documentation Macaulay2 installs
/// are: the headline, usage, inputs, optional arguments, outputs,
/// consequences, the description, the subsections such as `Caveat`, the menu
/// of subnodes, and the keys it links to.
#[derive(Debug, Default)]
struct NodeMarkdown {
    /// Optional short summary introducing the documentation node.
    headline: Option<String>,
    /// Rendered call forms illustrating use of the documented object.
    usage: Vec<String>,
    /// Descriptions of the callable's input parameters.
    inputs: Vec<String>,
    /// The `Inputs` items naming an optional argument, `Opt => …`.
    options: Vec<String>,
    /// Descriptions of the callable's return values.
    outputs: Vec<String>,
    /// Documented effects beyond the callable's return value.
    consequences: Vec<String>,
    /// Markdown blocks: paragraphs, examples, menus.
    description: Vec<String>,
    /// Each subsection's title and Markdown content.
    subsections: Vec<(String, String)>,
    /// Markdown list items, nested by indentation.
    subnodes: Vec<String>,
    /// The rendered links.
    see_also: Vec<String>,
}

impl NodeMarkdown {
    /// The page as one Markdown document.
    fn render(&self) -> String {
        let list = |items: &[String]| {
            items
                .iter()
                .map(|item| format!("- {item}"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let mut blocks = Vec::new();
        if let Some(headline) = &self.headline {
            blocks.push(headline.clone());
        }
        if !self.usage.is_empty() {
            blocks.push(format!(
                "## Usage\n\n{}",
                Self::fenced_code(
                    Macaulay2Conventions::MARKDOWN_CODE_LANGUAGE,
                    &self.usage.join("\n")
                )
            ));
        }
        for (title, items) in [
            ("Parameters", &self.inputs),
            ("Options", &self.options),
            ("Returns", &self.outputs),
            ("Consequences", &self.consequences),
        ] {
            if !items.is_empty() {
                blocks.push(format!("## {title}\n\n{}", list(items)));
            }
        }
        let description = self
            .description
            .iter()
            .map(|block| block.trim())
            .filter(|block| !block.is_empty())
            .collect::<Vec<_>>();
        if !description.is_empty() {
            blocks.push(format!("## Description\n\n{}", description.join("\n\n")));
        }
        for (title, content) in &self.subsections {
            blocks.push(format!("## {title}\n\n{content}"));
        }
        if !self.subnodes.is_empty() {
            blocks.push(format!("## Menu\n\n{}", self.subnodes.join("\n")));
        }
        if !self.see_also.is_empty() {
            blocks.push(format!("## See also\n\n{}", list(&self.see_also)));
        }
        blocks.join("\n\n")
    }

    /// One parameter, option, or return value as a Markdown list item, as the
    /// installed documentation writes it: `**name** — type, description`,
    /// its `name` rendered, the empty parts of `description` left out.
    fn item<const PARTS: usize>(name: Option<&str>, description: [String; PARTS]) -> String {
        let description = description
            .iter()
            .map(|part| part.trim())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(", ");
        match (name, description.is_empty()) {
            (Some(name), true) => format!("**{name}**"),
            (Some(name), false) => format!("**{name}** — {description}"),
            (None, _) => description,
        }
    }

    /// `code` as a fenced Markdown code block in `language`.
    fn fenced_code(language: &str, code: &str) -> String {
        format!("```{language}\n{code}\n```")
    }
}

impl DocumentTag {
    /// The tag as Macaulay2 formats it in messages.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The package the tag names its page in and the tag within it:
    /// `Macaulay2Doc` and `ideal` for `Macaulay2Doc :: ideal`, no package and
    /// the whole tag for one naming no package.
    pub fn qualified(&self) -> (Option<ObjectName>, &str) {
        self.0
            .split_once(Macaulay2Conventions::DOCUMENT_TAG_PACKAGE_SEPARATOR)
            .map_or((None, self.0.as_str()), |(package, tag)| {
                (Some(ObjectName::new(package.trim())), tag.trim())
            })
    }
}

/// Reads the documentation calls of one file into [`PackageDocumentation`].
///
/// The format readers, [`simple_doc`] and [`hypertext`], extend it with the
/// methods for their format; the methods here are what both share: evaluating
/// Macaulay2 expressions the way the documentation functions do, and
/// recording what the documentation states.
struct DocumentationCollector<'source, S: SourceNavigation + ?Sized> {
    /// Source data supplying text and coordinate conversions.
    source: &'source S,
    /// Documentation extracted from the current document or selected object.
    documentation: PackageDocumentation,
    /// EXAMPLE applications evaluated inside SimpleDoc expressions.
    evaluated_examples: Vec<CodeFragment>,
}

impl<S: SourceNavigation + ?Sized> DocumentationCollector<'_, S> {
    /// Read one call of a documentation `function` on `argument`.
    fn read_call(&mut self, call: &ExprBinary, function: DocumentationFunction, argument: &Expr) {
        let source = self.source;
        let code = Code::in_document(source);
        if function != DocumentationFunction::Undocumented {
            self.documentation
                .documentation_ranges
                .push(code.bytes(call));
        }
        let argument = if matches!(argument, Expr::Paren(_)) {
            let Some(inner) = argument.contained_expressions().into_iter().next() else {
                return;
            };
            inner
        } else {
            argument
        };
        if matches!(
            function,
            DocumentationFunction::Doc | DocumentationFunction::Multidoc
        ) {
            let range = source.range_for_bytes(code.bytes(&*call.left));
            self.documentation.simple_doc_functions.push(range);
        }
        match function {
            DocumentationFunction::Undocumented => {
                let keys = if argument.collection_elements().is_some() {
                    argument.contained_expressions()
                } else {
                    vec![argument]
                };
                for key in keys {
                    self.documentation.undocumented.push(DocumentationKey {
                        range: source.range_for_bytes(code.bytes(key)),
                        subject: DocumentedSubject::of_expression(&code, key),
                    });
                }
            }
            DocumentationFunction::Doc
            | DocumentationFunction::Multidoc
            | DocumentationFunction::Document
                if code.content_bytes(argument).is_some() =>
            {
                // A plain string's escapes would shift every position, so
                // only one written without them maps back to the source.
                let Some(body) = code.content_bytes(argument) else {
                    return;
                };
                if StringDelimiter::of_expression(argument) == Some(StringDelimiter::Quote)
                    && source.text()[body.clone()].contains('\\')
                {
                    return;
                }
                self.read_simple_doc(call, body);
            }
            DocumentationFunction::Document if matches!(argument, Expr::List(_)) => {
                self.read_hypertext_list(call, argument);
            }
            DocumentationFunction::Document if matches!(argument, Expr::Sequence(_)) => {
                if argument
                    .contained_expressions()
                    .into_iter()
                    .any(|element| matches!(element, Expr::Option(_)))
                {
                    self.fault(
                        source.range_for_bytes(code.bytes(argument)),
                        DocumentationFaultKind::OptionsOutsideList,
                    );
                }
            }
            DocumentationFunction::Doc
            | DocumentationFunction::Multidoc
            | DocumentationFunction::Document => {}
        }
    }

    /// Link each item that the page's marks at `page` declare, the `x` of
    /// `x:ZZ` or `"x" => ZZ`, to the text of the page naming it: a name of
    /// its `Usage` code, marked at `usage`, or monospace text spelling the
    /// name, `TT "x"` or `{\tt x}`. Each mention is then marked as the item;
    /// a literal's mark keeps its quotes, while the mention, which a rename
    /// rewrites, is its content.
    fn link_items(&mut self, page: Range<usize>, usage: Range<usize>) {
        let text = self.source.text();
        let marks = &mut self.documentation.markup[page.clone()];
        let mut items = marks
            .iter()
            .filter(|markup| matches!(markup.kind, DocumentationMarkupKind::ItemName(_)))
            .map(|markup| {
                let declaration = self.source.range_for_bytes(markup.bytes.clone());
                let item = DocumentationItem {
                    declaration,
                    mentions: Vec::new(),
                };
                (&text[markup.bytes.clone()], markup.kind, item)
            })
            .collect::<Vec<_>>();
        for (index, markup) in page.zip(marks.iter_mut()) {
            let named = match markup.kind {
                DocumentationMarkupKind::Name if usage.contains(&index) => markup.bytes.clone(),
                DocumentationMarkupKind::Styled(TextStyle::Monospace) => {
                    let marked = &text[markup.bytes.clone()];
                    StringDelimiter::split(marked).map_or(markup.bytes.clone(), |(_, content)| {
                        markup.bytes.start + content.start..markup.bytes.start + content.end
                    })
                }
                _ => continue,
            };
            let name = &text[named.clone()];
            let Some((_, kind, item)) = items.iter_mut().find(|(item, ..)| *item == name) else {
                continue;
            };
            item.mentions.push(self.source.range_for_bytes(named));
            markup.kind = *kind;
        }
        self.documentation
            .items
            .extend(items.into_iter().map(|(.., item)| item));
    }

    /// Mark the source at `bytes` as `kind`.
    fn mark(&mut self, bytes: ByteRange, kind: DocumentationMarkupKind) {
        self.documentation
            .markup
            .push(DocumentationMarkup { bytes, kind });
    }

    /// Record `kind` of fault at `range`.
    fn fault(&mut self, range: TextRange, kind: DocumentationFaultKind) {
        self.documentation
            .faults
            .push(DocumentationFault { range, kind });
    }

    /// Record the symbols under `expression`, written in `code`, as names the
    /// documentation evaluates.
    fn reference_code_names<N: SourceNavigation + ?Sized>(
        &mut self,
        code: &Code<'_, N>,
        expression: &Expr,
        site: NameSite,
    ) {
        let mut references = BindingReferences::default();
        references.visit_expr(expression);
        for symbol in references.0 {
            self.documentation.referenced_names.push(ReferencedName {
                span: self.source.span_for_bytes(code.bytes(symbol)),
                site,
            });
        }
    }

    /// Evaluate the Macaulay2 expression at `bytes` of a SimpleDoc string,
    /// standing for `role`, as SimpleDoc does, inside parentheses, and hand
    /// its syntax to `inspect`. Its names are recorded as names the
    /// documentation evaluates and its tokens are marked; one that does not
    /// parse is a fault and is not inspected.
    fn evaluate_simple_doc_expression<R>(
        &mut self,
        bytes: ByteRange,
        role: EvaluatedExpression,
        inspect: impl FnOnce(&Code<'_, DocumentSource>, &Expr) -> R,
    ) -> Option<R> {
        let parenthesized = format!("({})", &self.source.text()[bytes.clone()]);
        let embedded = EmbeddedCode::parse(parenthesized);
        let Some(expression) = embedded.expression() else {
            let range = self.source.range_for_bytes(bytes);
            self.documentation.faults.push(DocumentationFault {
                range,
                kind: DocumentationFaultKind::MalformedExpression,
            });
            return None;
        };
        let code = embedded.code(ParsedOrigin {
            source: bytes.start,
            added: 1,
        });
        self.reference_code_names(&code, expression, NameSite::SimpleDoc);
        let inner = match expression.contained_expressions()[..] {
            [inner] if matches!(expression, Expr::Paren(_)) => inner,
            _ => expression,
        };
        let key = (role == EvaluatedExpression::Key).then_some(inner);
        let marks = CodeMarkup::of_syntax(&embedded.syntax, key, &code);
        let inspected = inspect(&code, inner);
        let mut applications = Applications::default();
        embedded.syntax.visit(&mut applications);
        let mut tex_strings = TexStrings::new(&code);
        tex_strings.visit_expr(expression);
        let mut semantic = SemanticMarkup::new(&code);
        semantic.visit_expr(expression);
        self.documentation.markup.extend(semantic.markup);
        for call in applications.0 {
            if let Some(argument) = HypertextMarkdown::example_argument(call) {
                self.documentation.example_ranges.push(code.bytes(call));
                self.evaluated_examples.extend(Self::example_fragments(
                    argument,
                    &code,
                    self.source,
                ));
            }
        }
        for bytes in tex_strings.strings {
            self.render_tex(bytes);
        }
        self.record_code_markup(marks);
        Some(inspected)
    }

    /// Mark the tokens of the code at `bytes` of a SimpleDoc string that
    /// SimpleDoc only shows, never evaluates — a `Usage` line, a line of a
    /// `CannedExample`. Code that does not parse stays prose.
    fn mark_shown_code(&mut self, bytes: ByteRange) {
        let embedded = EmbeddedCode::parse(self.source.text()[bytes.clone()].to_string());
        if !embedded.parsed_cleanly() {
            return;
        }
        let code = embedded.code(ParsedOrigin {
            source: bytes.start,
            added: 0,
        });
        let marks = CodeMarkup::of_syntax(&embedded.syntax, None, &code);
        self.record_code_markup(marks);
    }

    /// Record `key`, written in `code`, that is a documentation key or a link
    /// to one: as naming its key when it is a string holding a symbol's name,
    /// and its option when it names an optional argument.
    fn record_key<N: SourceNavigation + ?Sized>(&mut self, code: &Code<'_, N>, key: &Expr) {
        let marks = CodeMarkup {
            markup: DocumentedSubject::optional_argument_parts(key)
                .map(|(_, option)| DocumentationMarkup {
                    bytes: code.bytes(option),
                    kind: DocumentationMarkupKind::OptionName,
                })
                .into_iter()
                .collect(),
            key_string_candidates: code
                .content_bytes(key)
                .map(|body| (body, code.bytes(key)))
                .into_iter()
                .collect(),
            tags: vec![code.bytes(key)],
            written_tags: vec![(code.bytes(key), DocumentedSubject::of_expression(code, key))],
        };
        self.record_code_markup(marks);
    }

    /// Record the marks of `code`, once its syntax tree is gone: its strings
    /// in key positions name keys when they hold a symbol's name.
    fn record_code_markup(&mut self, code: CodeMarkup) {
        self.documentation.markup.extend(code.markup);
        self.documentation.tags.extend(code.tags);
        let source = self.source;
        self.documentation
            .tag_mentions
            .extend(
                code.written_tags
                    .into_iter()
                    .map(|(bytes, subject)| TagMention {
                        subject,
                        range: source.range_for_bytes(bytes),
                        role: TagRole::Link,
                    }),
            );
        for (bytes, literal) in code.key_string_candidates {
            if !self.names_symbol(&source.text()[bytes.clone()]) {
                // A string naming no symbol names a page by its title, and is
                // read as a link's text.
                self.mark(literal, DocumentationMarkupKind::Styled(TextStyle::Url));
                continue;
            }
            self.documentation
                .key_strings
                .push(self.source.span_for_bytes(bytes.clone()));
            let (start, end) = (bytes.start, bytes.end);
            self.mark(literal, DocumentationMarkupKind::QuotedName { start, end });
        }
    }

    /// Whether `text` is the name of a symbol, as Macaulay2 parses it.
    fn names_symbol(&mut self, text: &str) -> bool {
        let syntax = crate::node_metadata::SyntaxSnapshot::parse(text, None);
        let [cell] = syntax.cells() else {
            return false;
        };
        if cell.parse_error().is_some() || !cell.lexer_diagnostics().is_empty() {
            return false;
        }
        matches!(cell.syntax().map(|cell| &cell.elems),
            Some(m2_syn::nodes::Elements::Single(expression))
                if matches!(expression.as_ref(), m2_syn::nodes::Expr::Symbol(symbol) if symbol.text() == text))
    }
}

/// What a Macaulay2 expression SimpleDoc evaluates stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EvaluatedExpression {
    /// A documentation key or a link to one — a `Key`, a `SeeAlso` entry, a
    /// menu entry — which a string names by its content.
    Key,
    /// A value, such as hypertext, a type, or an option name.
    Value,
}

/// Where the bytes of a syntax tree lie in the document. The expressions a
/// SimpleDoc string embeds are parsed on their own, from a copy of their
/// text that the parentheses SimpleDoc evaluates them in may extend.
#[derive(Debug, Clone, Copy)]
struct ParsedOrigin {
    /// The document byte the copied text starts at.
    source: usize,
    /// The bytes the copy adds before the text.
    added: usize,
}

impl ParsedOrigin {
    /// The document bytes of the parsed bytes `parsed`.
    fn source_range(self, parsed: ByteRange) -> ByteRange {
        self.source + parsed.start - self.added..self.source + parsed.end - self.added
    }
}

/// A separately parsed fragment of code a documentation string embeds, with
/// the coordinates of its own text.
struct EmbeddedCode {
    /// Syntax of the fragment.
    syntax: SyntaxSnapshot,
    /// The fragment's text and the provenance of its syntax.
    source: DocumentSource,
}

impl EmbeddedCode {
    /// Parses `text` on its own.
    fn parse(text: String) -> Self {
        let syntax = SyntaxSnapshot::parse(&text, None);
        let mut source = DocumentSource::new(text);
        source.register_syntax(&syntax);
        Self { syntax, source }
    }

    /// Whether the fragment lexed and parsed without error.
    fn parsed_cleanly(&self) -> bool {
        self.syntax.cells().iter().all(|cell| {
            cell.parse_error().is_none()
                && cell.lexer_diagnostics().is_empty()
                && cell.syntax().is_some()
        })
    }

    /// The one expression the fragment holds, when it parses.
    fn expression(&self) -> Option<&Expr> {
        let [cell] = self.syntax.cells() else {
            return None;
        };
        if !self.parsed_cleanly() {
            return None;
        }
        match &cell.syntax()?.elems {
            Elements::Single(expression) => Some(expression),
            Elements::Pack(_) => None,
        }
    }

    /// The fragment's syntax with its place in the document.
    fn code(&self, origin: ParsedOrigin) -> Code<'_, DocumentSource> {
        Code {
            navigation: &self.source,
            origin,
        }
    }
}

/// Syntax together with the coordinates it was parsed in and where those
/// lie in the document.
pub(super) struct Code<'text, Navigation: ?Sized> {
    /// Coordinates and text the syntax was registered with.
    navigation: &'text Navigation,
    /// Where the navigation's bytes lie in the document.
    origin: ParsedOrigin,
}

impl<'text, Navigation: SourceNavigation + ?Sized> Code<'text, Navigation> {
    /// Syntax written in the document itself.
    fn in_document(navigation: &'text Navigation) -> Self {
        Self {
            navigation,
            origin: ParsedOrigin {
                source: 0,
                added: 0,
            },
        }
    }

    /// The text of `syntax`.
    fn text(&self, syntax: &(impl Spanned + ?Sized)) -> &'text str {
        self.navigation
            .text_for_syntax(syntax)
            .expect("syntax is registered with the text it was parsed from")
    }

    /// The document bytes of `syntax`.
    fn bytes(&self, syntax: &(impl Spanned + ?Sized)) -> ByteRange {
        self.origin.source_range(
            self.navigation
                .syntax_bytes(syntax)
                .expect("syntax is registered with the text it was parsed from"),
        )
    }

    /// The document bytes of the content of the string literal `expression`.
    fn content_bytes(&self, expression: &Expr) -> Option<ByteRange> {
        expression
            .literal_content_bytes(self.navigation)
            .map(|bytes| self.origin.source_range(bytes))
    }

    /// The content of the string literal `expression`, as written.
    fn content_text(&self, expression: &Expr) -> Option<&'text str> {
        expression.literal_source(self.navigation)
    }
}

/// The marks of one piece of code a documentation string embeds, taken while
/// its syntax is alive. Whether a string in a key position names a key is
/// decided after, by parsing its content.
#[derive(Debug, Default)]
struct CodeMarkup {
    /// Source spans classified as documentation markup.
    markup: Vec<DocumentationMarkup>,
    /// The document bytes of the content of each string in a key position:
    /// the key itself, or the key a `TO`, `TOH`, or `TO2` link links to.
    key_string_candidates: Vec<(ByteRange, ByteRange)>,
    /// The document bytes of the documentation tags the code writes, with
    /// the text a `TO2` link shows for its tag.
    tags: Vec<ByteRange>,
    /// The document bytes of each key or link key the code writes, with what
    /// it names.
    written_tags: Vec<(ByteRange, DocumentedSubject)>,
}

impl CodeMarkup {
    /// The marks of the tokens of `syntax`, written in `code`. `key` is the
    /// expression of the syntax that is a documentation key, if any.
    fn of_syntax<N: SourceNavigation + ?Sized>(
        syntax: &SyntaxSnapshot,
        key: Option<&Expr>,
        code: &Code<'_, N>,
    ) -> Self {
        let mut applications = Applications::default();
        syntax.visit(&mut applications);
        let link_texts = applications
            .0
            .iter()
            .filter_map(|call| HypertextMarkdown::link_text(call))
            .filter(|text| code.content_bytes(text).is_some())
            .map(|text| code.bytes(text))
            .collect::<Vec<_>>();
        let link_keys = applications
            .0
            .into_iter()
            .filter_map(HypertextMarkdown::link_key)
            .chain(key)
            .collect::<Vec<_>>();
        let option_names = link_keys
            .iter()
            .filter_map(|key| DocumentedSubject::optional_argument_parts(key))
            .map(|(_, option)| code.bytes(option))
            .collect::<Vec<_>>();
        let link_key_bytes = link_keys
            .iter()
            .map(|key| code.bytes(*key))
            .collect::<Vec<_>>();
        let written_tags = link_keys
            .iter()
            .map(|key| {
                (
                    code.bytes(*key),
                    DocumentedSubject::of_expression(code, key),
                )
            })
            .collect();
        // The text of `TO2` is the text of a link to its tag, so it is part of it.
        let mut marks = Self {
            tags: link_key_bytes.iter().chain(&link_texts).cloned().collect(),
            written_tags,
            markup: link_texts
                .into_iter()
                .map(|bytes| DocumentationMarkup {
                    bytes,
                    kind: DocumentationMarkupKind::Syntax(M2SemanticTokenType::String),
                })
                .collect(),
            ..Self::default()
        };
        let mut symbols = SymbolMarks {
            code,
            option_names: &option_names,
            link_key_bytes: &link_key_bytes,
            marks: &mut marks,
            symbol_starts: Vec::new(),
            pair_keys: Vec::new(),
        };
        syntax.visit(&mut symbols);
        let symbol_starts = symbols.symbol_starts;
        for cell in syntax.cells().iter().filter_map(|cell| cell.syntax()) {
            marks.tokens(&cell.to_token_stream(), &symbol_starts, code);
        }
        marks
    }

    /// Marks the tokens of a stream that no symbol covers, descending into groups.
    fn tokens<N: SourceNavigation + ?Sized>(
        &mut self,
        stream: &m2_syn::TokenStream,
        symbol_starts: &[usize],
        code: &Code<'_, N>,
    ) {
        for token in stream {
            if let TokenTree::Group(group) = token {
                for span in std::iter::once(group.delimiter().opening_span())
                    .chain(group.delimiter().closing_span())
                {
                    let Some(parsed) = code.navigation.syntax_bytes(&span) else {
                        continue;
                    };
                    // Parentheses added to evaluate SimpleDoc are absent from the source.
                    if parsed.start < code.origin.added
                        || parsed.end > code.navigation.text().len() - code.origin.added
                    {
                        continue;
                    }
                    self.markup.push(DocumentationMarkup {
                        bytes: code.origin.source_range(parsed),
                        kind: DocumentationMarkupKind::Syntax(M2SemanticTokenType::Delimiter),
                    });
                }
                self.tokens(group.stream(), symbol_starts, code);
                continue;
            }
            let Some(token_type) = lexical_semantic_token_type(token)
                .or_else(|| {
                    matches!(token, TokenTree::Punct(_)).then_some(M2SemanticTokenType::Punctuation)
                })
                .filter(|token_type| !matches!(token_type, M2SemanticTokenType::Comment))
            else {
                continue;
            };
            let bytes = code.bytes(token);
            if bytes.is_empty() || symbol_starts.contains(&bytes.start) {
                continue;
            }
            self.markup.push(DocumentationMarkup {
                bytes,
                kind: DocumentationMarkupKind::Syntax(token_type),
            });
        }
    }
}

/// Marks the symbols of code and finds the strings in key positions.
struct SymbolMarks<'a, 'text, N: ?Sized> {
    /// Coordinates of the visited syntax.
    code: &'a Code<'text, N>,
    /// The document bytes of symbols naming an optional argument.
    option_names: &'a [ByteRange],
    /// The document bytes of the documentation keys and link targets.
    link_key_bytes: &'a [ByteRange],
    /// Marks collected so far.
    marks: &'a mut CodeMarkup,
    /// The document bytes of the symbols that are keys of `k => v` pairs,
    /// which name options.
    pair_keys: Vec<ByteRange>,
    /// The document bytes where symbols start.
    symbol_starts: Vec<usize>,
}

impl<'ast, N: SourceNavigation + ?Sized> Visit<'ast> for SymbolMarks<'_, '_, N> {
    fn visit_expr(&mut self, expression: &'ast Expr) {
        if let Expr::Option(option) = expression {
            if matches!(option.key.as_ref(), Expr::Symbol(_)) {
                self.pair_keys.push(self.code.bytes(option.key.as_ref()));
            }
        }
        if self.code.content_bytes(expression).is_some()
            && self.link_key_bytes.contains(&self.code.bytes(expression))
        {
            self.marks.key_string_candidates.extend(
                self.code
                    .content_bytes(expression)
                    .map(|body| (body, self.code.bytes(expression))),
            );
        }
        visit::visit_expr(self, expression);
    }

    /// A quoted name is the `Symbol` it quotes, whatever it is bound to, as
    /// the `+` of `symbol +` in a key.
    fn visit_expr_quote(&mut self, quote: &'ast ExprQuote) {
        let bytes = self.code.bytes(quote.quoted_name());
        if bytes.is_empty() {
            return;
        }
        self.symbol_starts.push(bytes.start);
        self.marks.markup.push(DocumentationMarkup {
            kind: DocumentationMarkupKind::Syntax(M2SemanticTokenType::Symbol),
            bytes,
        });
    }

    fn visit_symbol(&mut self, symbol: &'ast Symbol) {
        let bytes = self.code.bytes(symbol);
        if bytes.is_empty() {
            return;
        }
        self.symbol_starts.push(bytes.start);
        self.marks.markup.push(DocumentationMarkup {
            kind: if self.option_names.contains(&bytes) || self.pair_keys.contains(&bytes) {
                DocumentationMarkupKind::OptionName
            } else {
                HypertextMarkdown::constructor_markup(symbol.text())
                    .unwrap_or(DocumentationMarkupKind::Name)
            },
            bytes,
        });
    }
}
