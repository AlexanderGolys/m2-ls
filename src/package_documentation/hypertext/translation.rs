//! The SimpleDoc string that builds the page of a `document {…}` hypertext
//! list, so that a page written in the older format can be rewritten as
//! `doc ///…///`:
//!
//! ```m2
//! document {
//!     Key => {f, (f, ZZ)},
//!     Headline => "a function",
//!     Usage => "f n",
//!     Inputs => {"n" => ZZ},
//!     Outputs => {ZZ => {"its double"}},
//!     "Doubles ", TT "n", ", see ", TO g, ".", -- keep this comment
//!     EXAMPLE {"f 3"},
//!     SeeAlso => {g}
//!     }
//! ```
//!
//! becomes
//!
//! ```m2
//! doc ///
//!   Key
//!     f
//!     (f, ZZ)
//!   Headline
//!     a function
//!   Usage
//!     f n
//!   Inputs
//!     n:ZZ
//!   Outputs
//!     :ZZ
//!       its double
//!   Description
//!     Text
//!       Doubles @TT "n"@, see @TO g@.
//!       -- keep this comment
//!     Example
//!       f 3
//!   SeeAlso
//!     g
//! ///
//! ```
//!
//! Sections keep the order of the list, the description standing where its
//! first element does, and prose keeps the line breaks of the source wherever
//! whitespace allows one. A comment becomes a SimpleDoc comment line after the
//! line of the code it follows. A page SimpleDoc cannot write — a
//! `BaseFunction`, a headline that is not a string literal, a line SimpleDoc
//! would read as a comment, an item name holding a separator — has no
//! translation.

use m2_syn::nodes::{Expr, ExprBinary};
use m2_syn::visit::Visit;

use super::{markup_application, HypertextMarkdown, MarkupFunction};
use crate::diagnostics::suppression::LINE_COMMENT;
use crate::macaulay2::Macaulay2Conventions;
use crate::package_documentation::simple_doc::SectionContext;
use crate::package_documentation::{Code, DocumentationFunction, SimpleDocKeyword};
use crate::source::{ByteRange, SourceNavigation};
use crate::string_literal::StringDelimiter;
use crate::syntax::{ExpressionSyntax, StringLiterals};

/// One line of the SimpleDoc outline being written.
#[derive(Debug)]
struct OutlineLine {
    /// How many indentation steps the line is indented by.
    depth: usize,
    /// The line without its indentation; empty between paragraphs.
    text: String,
    /// Where the source the line is written from starts: a comment follows
    /// the line whose source starts last before it.
    anchor: usize,
}

/// The paragraphs of a run of hypertext, each a list of lines with their
/// anchors, laid out along the line breaks of the source.
#[derive(Debug, Default)]
struct Prose {
    /// The paragraphs written so far; the last one is open.
    paragraphs: Vec<Vec<(String, usize)>>,
    /// The source line the last piece written ends on.
    end_line: Option<u32>,
}

impl Prose {
    /// Appends `text`, written from the source starting at `anchor` and
    /// spanning the source lines `start_line..=end_line`. It starts a line of
    /// its own where the source breaks the line before it at whitespace,
    /// which SimpleDoc reads back as one space.
    fn push(&mut self, text: &str, anchor: usize, start_line: u32, end_line: u32) {
        if self.paragraphs.is_empty() {
            self.paragraphs.push(Vec::new());
        }
        let paragraph = self.paragraphs.last_mut().expect("a paragraph is open");
        let at_whitespace = paragraph
            .last()
            .is_some_and(|(line, _)| line.ends_with(char::is_whitespace))
            || text.starts_with(char::is_whitespace);
        if paragraph.is_empty() || at_whitespace && self.end_line < Some(start_line) {
            paragraph.push((String::new(), anchor));
        }
        for (index, part) in text.split('\n').enumerate() {
            if index > 0 {
                paragraph.push((String::new(), anchor));
            }
            let line = paragraph.last_mut().expect("a line is open");
            line.0.push_str(part);
            line.1 = anchor;
        }
        self.end_line = Some(end_line);
    }

    /// Closes the open paragraph, so that what follows starts another.
    fn break_paragraph(&mut self) {
        if self
            .paragraphs
            .last()
            .is_some_and(|paragraph| !paragraph.is_empty())
        {
            self.paragraphs.push(Vec::new());
        }
    }
}

/// A `document {…}` hypertext page being rewritten as the SimpleDoc outline
/// that builds the same page.
pub struct SimpleDocTranslation<'a, S: ?Sized> {
    /// Coordinates of the page's syntax.
    code: Code<'a, S>,
    /// The document the page is written in.
    source: &'a S,
    /// The document bytes of the comments inside the page, in source order.
    comments: Vec<ByteRange>,
    /// The outline written so far.
    lines: Vec<OutlineLine>,
}

impl<'a, S: SourceNavigation + ?Sized> SimpleDocTranslation<'a, S> {
    /// One step of outline indentation.
    const INDENT: &'static str = "  ";
    /// What encloses code that SimpleDoc text evaluates, `@TO f@`.
    const CODE_MARK: &'static str = "@";
    /// A literal [`Self::CODE_MARK`] in SimpleDoc text and code.
    const ESCAPED_CODE_MARK: &'static str = "\\@";
    /// What separates an item's name from its type, `n:ZZ`.
    const ITEM_TYPE_SEPARATOR: &'static str = ":";
    /// What separates an optional argument's name from its type, `Limit => ZZ`.
    const OPTION_SEPARATOR: &'static str = "=>";
    /// The delimiters of a block comment, `-* … *-`.
    const BLOCK_COMMENT: (&'static str, &'static str) = ("-*", "*-");
    /// The star a documentation block comment adds to each delimiter,
    /// `-** … **-`.
    const DOC_COMMENT_STAR: char = '*';

    /// The `doc ///…///` call building the page `call`, a `document` call on
    /// a hypertext list, among `comments`, the document bytes of every
    /// comment of the document; `None` for another call or a page SimpleDoc
    /// cannot write.
    pub fn of(
        call: &ExprBinary,
        source: &'a S,
        comments: impl IntoIterator<Item = ByteRange>,
    ) -> Option<String> {
        let function = call.left.symbol_name()?.parse::<DocumentationFunction>();
        let list = call.right.unparenthesized()?;
        if function != Ok(DocumentationFunction::Document) || !matches!(list, Expr::List(_)) {
            return None;
        }
        let code = Code::in_document(source);
        let page = code.bytes(call);
        let mut comments = comments
            .into_iter()
            .filter(|comment| page.start <= comment.start && comment.end <= page.end)
            .collect::<Vec<_>>();
        comments.sort_by_key(|comment| comment.start);
        let mut translation = Self {
            code,
            source,
            comments,
            lines: Vec::new(),
        };
        translation.sections(&list.contained_expressions(), SectionContext::Page, 1)?;
        translation.render()
    }

    /// Writes the `elements` of a hypertext list as the sections of
    /// `context`, a page or a `SYNOPSIS`, indented `depth` steps: each option
    /// as its section, the description where its first element stands.
    fn sections(
        &mut self,
        elements: &[&Expr],
        context: SectionContext,
        depth: usize,
    ) -> Option<()> {
        let description = elements
            .iter()
            .copied()
            .filter(|element| !matches!(element, Expr::Option(_)))
            .collect::<Vec<_>>();
        for &element in elements {
            match element {
                Expr::Option(option) => self.section(&option.key, &option.value, context, depth)?,
                _ if std::ptr::eq(element, description[0]) => {
                    self.description(&description, context, depth)?
                }
                _ => {}
            }
        }
        Some(())
    }

    /// Writes the section the option `key => value` of a hypertext list sets
    /// in `context`, indented `depth` steps.
    fn section(
        &mut self,
        key: &Expr,
        value: &Expr,
        context: SectionContext,
        depth: usize,
    ) -> Option<()> {
        use SimpleDocKeyword::*;
        let Expr::Symbol(symbol) = key else {
            return None;
        };
        let keyword = symbol
            .text()
            .parse::<SimpleDocKeyword>()
            .ok()
            .filter(|keyword| {
                context.accepts(*keyword) && !matches!(keyword, Node | Description | Synopsis)
            })?;
        self.line(depth, keyword.to_string(), self.start(key));
        let content = depth + 1;
        match keyword {
            Key | SeeAlso | SourceCode | BaseFunction => {
                for entry in Self::entries(value)? {
                    self.line(content, self.flat_code(entry), self.start(entry));
                }
            }
            Headline | Heading => {
                let title = self.string(value)?;
                let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
                self.line(content, title, self.start(value));
            }
            Usage | Citation => {
                for line in self.string(value)?.lines().map(str::trim) {
                    if !line.is_empty() {
                        self.line(content, line.to_string(), self.start(value));
                    }
                }
            }
            ExampleFiles => {
                for entry in Self::entries(value)? {
                    self.line(content, self.string(entry)?, self.start(entry));
                }
            }
            Inputs | Outputs => {
                for item in Self::list(value)? {
                    self.item(item, keyword, content)?;
                }
            }
            Consequences => {
                for item in Self::list(value)? {
                    self.line(content, Item.to_string(), self.start(item));
                    self.paragraphs(content + 1, &HypertextMarkdown::list_elements_if_list(item))?;
                }
            }
            Acknowledgement | Contributors | References | Caveat => {
                self.paragraphs(content, &HypertextMarkdown::list_elements_if_list(value))?;
            }
            Subnodes => {
                for entry in Self::entries(value)? {
                    self.line(content, self.subnode(entry), self.start(entry));
                }
            }
            CannedExample | Code | Description | Example | Item | Node | Pre | Synopsis | Text
            | Tree => unreachable!("{keyword} is no option of a hypertext list"),
        }
        Some(())
    }

    /// Writes the description `elements` of `context`, indented `depth`
    /// steps: each `SYNOPSIS` of a page as a `Synopsis`, and the rest as a
    /// `Description` of `Text` for prose and `Example` for each run of
    /// `EXAMPLE`s.
    fn description(
        &mut self,
        elements: &[&Expr],
        context: SectionContext,
        depth: usize,
    ) -> Option<()> {
        let is_synopsis = |element: &&Expr| {
            context.accepts(SimpleDocKeyword::Synopsis)
                && Self::applies(element, MarkupFunction::SYNOPSIS)
        };
        let is_example = |element: &&Expr| Self::applies(element, MarkupFunction::EXAMPLE);
        for run in elements.chunk_by(|left, right| is_synopsis(left) == is_synopsis(right)) {
            if is_synopsis(&run[0]) {
                for synopsis in run {
                    let (_, argument) = markup_application(synopsis)?;
                    let keyword = SimpleDocKeyword::Synopsis.to_string();
                    self.line(depth, keyword, self.start(synopsis));
                    let elements = HypertextMarkdown::list_elements(argument);
                    self.sections(&elements, SectionContext::Synopsis, depth + 1)?;
                }
                continue;
            }
            let keyword = SimpleDocKeyword::Description.to_string();
            self.line(depth, keyword, self.start(run[0]));
            let (section, content) = (depth + 1, depth + 2);
            for part in run.chunk_by(|left, right| is_example(left) == is_example(right)) {
                if !is_example(&part[0]) {
                    let keyword = SimpleDocKeyword::Text.to_string();
                    self.line(section, keyword, self.start(part[0]));
                    self.paragraphs(content, part)?;
                    continue;
                }
                let keyword = SimpleDocKeyword::Example.to_string();
                self.line(section, keyword, self.start(part[0]));
                for example in part {
                    for input in self.example_inputs(example)? {
                        let mut lines = input.lines().filter(|line| !line.trim().is_empty());
                        let Some(first) = lines.next() else {
                            continue;
                        };
                        self.line(content, first.trim().to_string(), self.start(example));
                        for continuation in lines {
                            let text = format!("{}{}", Self::INDENT, continuation.trim_end());
                            self.line(content, text, self.start(example));
                        }
                    }
                }
            }
        }
        Some(())
    }

    /// The inputs of the `EXAMPLE` `example`: each string of a list, a single
    /// string, or each line of `lines` of a string.
    fn example_inputs(&self, example: &Expr) -> Option<Vec<String>> {
        let (_, argument) = markup_application(example)?;
        let argument = argument.unparenthesized()?;
        if let Some(text) = HypertextMarkdown::lines_argument(argument) {
            return Some(self.string(text)?.lines().map(str::to_string).collect());
        }
        match argument {
            Expr::List(_) => argument
                .contained_expressions()
                .into_iter()
                .map(|input| self.string(input))
                .collect(),
            _ => Some(vec![self.string(argument)?]),
        }
    }

    /// Writes one item of `Inputs` or `Outputs`, a chain `a => b => …` whose
    /// links Core classifies by value: a variable-like string names the item,
    /// a symbol is an optional argument or a type, and hypertext describes
    /// it. SimpleDoc evaluates the part of an item line before `=>` and after
    /// `:` or `=>` and classifies them the same way, so the chain keeps its
    /// links: `"g" => Matrix => {"…"}` becomes `g:Matrix` and the description
    /// below it, `Limit => ZZ => {"…"}` becomes `Limit => ZZ`, and an unnamed
    /// output `ZZ => {"…"}` becomes `:ZZ`.
    fn item(&mut self, item: &Expr, keyword: SimpleDocKeyword, depth: usize) -> Option<()> {
        let mut parts = Vec::new();
        let mut rest = item;
        while let Expr::Option(link) = rest {
            parts.push(&*link.key);
            rest = &link.value;
        }
        parts.push(rest);
        let name = self
            .string(parts[0])
            .filter(|name| Macaulay2Conventions::is_item_name(name));
        let heads = &parts[usize::from(name.is_some())..];
        let (heads, description) = match heads.split_last() {
            Some((last, heads)) if !self.is_type(last) => (heads, Some(*last)),
            _ => (heads, None),
        };
        if !heads.iter().all(|head| self.is_type(head)) {
            return None;
        }
        let heads = heads
            .iter()
            .map(|head| self.flat_code(head))
            .collect::<Vec<_>>();
        // SimpleDoc splits the line at every separator and an abbreviation
        // at `--`, so neither may appear inside a name or a head.
        if heads.iter().chain(&name).any(|part| {
            part.contains(Self::ITEM_TYPE_SEPARATOR)
                || part.contains(Self::OPTION_SEPARATOR)
                || part.contains(LINE_COMMENT)
        }) {
            return None;
        }
        let (typed, optional) = (Self::ITEM_TYPE_SEPARATOR, Self::OPTION_SEPARATOR);
        let line = match (name, &heads[..]) {
            (Some(name), []) => format!("{name}{typed}"),
            (Some(name), [head]) => format!("{name}{typed}{head}"),
            (None, []) => typed.to_string(),
            (None, [head]) if keyword == SimpleDocKeyword::Outputs => format!("{typed}{head}"),
            (None, [head]) => format!("{head} {optional}"),
            (None, [head, item_type]) => format!("{head} {optional} {item_type}"),
            _ => return None,
        };
        self.line(depth, line, self.start(item));
        let description = description.map(HypertextMarkdown::list_elements_if_list);
        self.paragraphs(depth + 1, &description.unwrap_or_default())
    }

    /// The line of one `Subnodes` entry: the key of a `TO` or `TOH` link, a
    /// string as the heading it is, or other hypertext as code.
    fn subnode(&self, entry: &Expr) -> String {
        match markup_application(entry) {
            Some((MarkupFunction::TO | MarkupFunction::TOH, argument)) => self.flat_code(argument),
            _ => match self.string(entry) {
                Some(heading) => format!("{}{heading}", Self::ITEM_TYPE_SEPARATOR),
                None => self.embedded_code(entry),
            },
        }
    }

    /// Writes the hypertext `elements` as SimpleDoc text paragraphs.
    fn paragraphs(&mut self, depth: usize, elements: &[&Expr]) -> Option<()> {
        let mut prose = Prose::default();
        for element in elements {
            self.hypertext(element, &mut prose);
        }
        let paragraphs = prose.paragraphs.into_iter().map(|paragraph| {
            paragraph
                .into_iter()
                .map(|(line, anchor)| (line.trim().to_string(), anchor))
                .filter(|(line, _)| !line.is_empty())
                .collect::<Vec<_>>()
        });
        for (index, paragraph) in paragraphs
            .filter(|paragraph| !paragraph.is_empty())
            .enumerate()
        {
            if index > 0 {
                self.line(depth, String::new(), paragraph[0].1);
            }
            for (line, anchor) in paragraph {
                self.line(depth, line, anchor);
            }
        }
        Some(())
    }

    /// Lays out one hypertext element: a string as text, a list as its
    /// elements, a `PARA` as a paragraph of its own content, block markup as
    /// a paragraph of its code, and other markup as code inline.
    fn hypertext(&self, element: &Expr, prose: &mut Prose) {
        let bytes = self.code.bytes(element);
        let start_line = self.source.position_for_byte(bytes.start).line;
        let end_line = self.source.position_for_byte(bytes.end).line;
        let inline = |prose: &mut Prose, text: &str| {
            prose.push(text, bytes.start, start_line, end_line);
        };
        if let Some(text) = self.string(element) {
            return inline(
                prose,
                &text.replace(Self::CODE_MARK, Self::ESCAPED_CODE_MARK),
            );
        }
        if matches!(element, Expr::List(_)) {
            for part in element.contained_expressions() {
                self.hypertext(part, prose);
            }
            return;
        }
        match markup_application(element) {
            Some((MarkupFunction::PARA, argument))
                if !HypertextMarkdown::list_elements_if_list(argument)
                    .iter()
                    .any(|part| matches!(part, Expr::Option(_))) =>
            {
                prose.break_paragraph();
                for part in HypertextMarkdown::list_elements_if_list(argument) {
                    self.hypertext(part, prose);
                }
                prose.break_paragraph();
            }
            Some((function, _)) if function.is_block() => {
                prose.break_paragraph();
                inline(prose, &self.embedded_code(element));
                prose.break_paragraph();
            }
            _ => inline(prose, &self.embedded_code(element)),
        }
    }

    /// The outline as the `doc` call, the comments of the page placed after
    /// the lines of the code they follow; `None` when a line would read as a
    /// comment or the outline holds the string's delimiter.
    fn render(mut self) -> Option<String> {
        if self
            .lines
            .iter()
            .any(|line| line.text.trim_start().starts_with(LINE_COMMENT))
        {
            return None;
        }
        for comment in std::mem::take(&mut self.comments) {
            let anchor = self
                .lines
                .iter()
                .map(|line| line.anchor)
                .filter(|anchor| *anchor <= comment.start)
                .max()
                .or_else(|| self.lines.iter().map(|line| line.anchor).min())?;
            let after = self.lines.iter().rposition(|line| line.anchor == anchor)?;
            let depth = self.lines[after].depth;
            let text = &self.source.text()[comment.clone()];
            let comment_lines = Self::comment_lines(text)
                .into_iter()
                .map(|line| OutlineLine {
                    depth,
                    text: line,
                    anchor: comment.start,
                });
            self.lines
                .splice(after + 1..after + 1, comment_lines.collect::<Vec<_>>());
        }
        let body = self
            .lines
            .iter()
            .map(|line| {
                let indent = Self::INDENT.repeat(line.depth);
                format!(
                    "{}{}\n",
                    if line.text.is_empty() { "" } else { &indent },
                    line.text
                )
            })
            .collect::<String>();
        let literal = StringDelimiter::TripleSlash.literal(&format!("\n{body}"))?;
        let function: &str = DocumentationFunction::Doc.into();
        Some(format!("{function} {literal}"))
    }

    /// The SimpleDoc comment lines writing the comment `text`: a line
    /// comment as it is, each line of a block comment's content after `--`.
    fn comment_lines(text: &str) -> Vec<String> {
        let text = text.trim();
        let (open, close) = Self::BLOCK_COMMENT;
        let Some(content) = text
            .strip_prefix(open)
            .and_then(|text| text.strip_suffix(close))
        else {
            return vec![text.to_string()];
        };
        content
            .trim_matches(Self::DOC_COMMENT_STAR)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(|line| format!("{LINE_COMMENT} {line}"))
            .collect()
    }

    /// Appends a line of the outline.
    fn line(&mut self, depth: usize, text: String, anchor: usize) {
        self.lines.push(OutlineLine {
            depth,
            text,
            anchor,
        });
    }

    /// The code of `expression` on one line, as SimpleDoc reads a line it
    /// evaluates: without its comments, and with its raw strings quoted, so
    /// that none closes the `///…///` string the code is written in.
    fn flat_code(&self, expression: &Expr) -> String {
        let bytes = self.code.bytes(expression);
        let within = |range: &ByteRange| bytes.start <= range.start && range.end <= bytes.end;
        let mut literals = StringLiterals::default();
        literals.visit_expr(expression);
        let raw_strings = literals
            .0
            .into_iter()
            .filter(|literal| {
                StringDelimiter::of_expression(literal) == Some(StringDelimiter::TripleSlash)
            })
            .map(|literal| {
                let quoted = StringDelimiter::Quote
                    .literal(&self.code.string_value(literal))
                    .expect("every value has a quoted spelling");
                (self.code.bytes(literal), quoted)
            });
        let comments = self.comments.iter().filter(|comment| within(comment));
        let mut replacements = comments
            .map(|comment| (comment.clone(), "\n".to_string()))
            .chain(raw_strings)
            .collect::<Vec<_>>();
        replacements.sort_by_key(|(range, _)| range.start);
        let text = self.source.text();
        let mut code = String::new();
        let mut cursor = bytes.start;
        for (range, replacement) in replacements {
            code.push_str(&text[cursor..range.start]);
            code.push_str(&replacement);
            cursor = range.end;
        }
        code.push_str(&text[cursor..bytes.end]);
        code.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The code of `expression` embedded in SimpleDoc text, `@TO f@`.
    fn embedded_code(&self, expression: &Expr) -> String {
        let code = self
            .flat_code(expression)
            .replace(Self::CODE_MARK, Self::ESCAPED_CODE_MARK);
        format!("{}{code}{}", Self::CODE_MARK, Self::CODE_MARK)
    }

    /// The value of `expression` when it is a string literal.
    fn string(&self, expression: &Expr) -> Option<String> {
        self.code
            .content_bytes(expression)
            .map(|_| self.code.string_value(expression))
    }

    /// Whether the link `part` of an item is a type or an optional argument
    /// rather than its description: a name, `ZZ`, or a list of them,
    /// `{ZZ, QQ}`, for an item of either type.
    fn is_type(&self, part: &Expr) -> bool {
        match part {
            Expr::Symbol(_) => true,
            Expr::List(_) => {
                let types = part.contained_expressions();
                !types.is_empty() && types.iter().all(|part| matches!(part, Expr::Symbol(_)))
            }
            _ => false,
        }
    }

    /// Whether `element` applies the markup `function`.
    fn applies(element: &Expr, function: MarkupFunction) -> bool {
        markup_application(element).is_some_and(|(applied, _)| applied == function)
    }

    /// The entries of a `Key`, `SeeAlso`, `SourceCode`, `ExampleFiles`, or
    /// `Subnodes` value, one per SimpleDoc line: the elements of a list, or
    /// the value as its one entry. `None` for a value computed by an
    /// operation other than markup, `apply(…)` or `{…} | {…}`: Core spreads
    /// the list it makes into entries, which SimpleDoc writes one per line.
    fn entries(value: &Expr) -> Option<Vec<&Expr>> {
        match value {
            Expr::List(_) => Some(value.contained_expressions()),
            Expr::Binary(_) if markup_application(value).is_none() => None,
            _ => Some(vec![value]),
        }
    }

    /// The elements of `value` when it is a list, as `Inputs`, `Outputs`, and
    /// `Consequences` must be.
    fn list(value: &Expr) -> Option<Vec<&Expr>> {
        matches!(value, Expr::List(_)).then(|| value.contained_expressions())
    }

    /// Where the document bytes of `syntax` start.
    fn start(&self, syntax: &Expr) -> usize {
        self.code.bytes(syntax).start
    }
}
