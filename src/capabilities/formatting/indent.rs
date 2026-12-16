//! Indentation by bracket balance and continued statements, as the Core
//! library is written:
//!
//! ```text
//! body(L)   = max(0, body(P) + W × Δ(P))
//! indent(L) = body(L) + W × hangs(L)
//! ```
//!
//! where `P` is the nearest line before `L` that is neither blank nor starts
//! inside a string or block comment, `W` the indent width, and `Δ(P)` the
//! brackets opened minus those closed from the start of `P` to the start of
//! `L`, counted on syntax tokens only. So a closer keeps the body's indent and
//! the line after it drops, and a line opening two groups indents the next one
//! twice.
//!
//! A line *continues* when its first token lies inside a statement or list
//! element that started on an earlier line, within the same brackets, and is
//! not a clause keyword (`then`, `else`, `do`, …), which lines up with its
//! construct. `hangs(L)` counts the continuing lines among `L` and the lines
//! that opened the brackets around it, each line once, so a continued body
//! hangs one width, a bracket opened on it nests from there, and the next
//! statement drops back:
//!
//! ```m2
//! f = (a,b) -> (
//!      if a then
//!           g(a,
//!                b)
//!      else a)
//! h = x ->
//!      f(x, x)
//! ```
//!
//! With `indent.closers = "opener"`, a line starting with closers is moved
//! back to the indent of the line that opened the outermost of them.

use std::cmp::Reverse;
use std::iter::Peekable;
use std::ops::Range;
use std::vec;

use m2_syn::nodes::{
    DoClause, Elements, ElseClause, ExceptClause, Expr, ExprAssign, ExprParen, FromClause,
    InClause, ListClause, OfClause, ThenClause, ToClause, WhenClause,
};
use m2_syn::visit::{self, Visit};
use m2_syn::Spanned;

use super::layout::LayoutSource;
use super::{Bracket, FormatEdit, TextLine, Whitespace};
use crate::node_metadata::SyntaxSnapshot;
use crate::settings::{CloserIndent, FormattingSettings, IndentWhitespace};
use crate::source::SourceNavigation;

/// How one line is indented.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineIndent {
    /// A line of spaces and tabs only, cleared.
    Blank,
    /// A line left as it is at this column: it starts inside a string or
    /// comment, or its indentation borders unparsable source.
    Kept(usize),
    /// A line indented to this column.
    Column(usize),
}

/// The indent column of every line of a layout.
#[derive(Debug, Clone)]
pub(super) struct ColumnIndent {
    /// One entry per line.
    lines: Vec<LineIndent>,
    /// How many closing brackets each line starts with.
    leading_closers: Vec<usize>,
}

/// How many brackets each line of a layout opens minus how many it closes,
/// counted on syntax tokens only, so brackets in strings and comments never
/// count: `g(y -> (` opens 2.
#[derive(Debug, Clone)]
pub(super) struct BracketBalance {
    /// The balance of each line.
    rows: Vec<isize>,
    /// Every closer's bytes, in order.
    closers: Vec<Range<usize>>,
}

impl BracketBalance {
    /// The balance of every line of `layout`, split as `lines`.
    pub(super) fn new(syntax: &SyntaxSnapshot, layout: &LayoutSource, lines: &[TextLine]) -> Self {
        let mut rows = vec![0isize; lines.len()];
        let mut closers = Vec::new();
        for bracket in Bracket::all(syntax, layout) {
            rows[TextLine::row_of(lines, bracket.open.start)] += 1;
            if let Some(close) = bracket.close {
                rows[TextLine::row_of(lines, close.start)] -= 1;
                closers.push(close);
            }
        }
        closers.sort_by_key(|close| close.start);
        Self { rows, closers }
    }

    /// The lines the model indents from, each with `Δ` of the module
    /// documentation: the balance of the lines from the previous such line
    /// up to it. A line is skipped when blank or when it starts inside a
    /// string or comment.
    pub(super) fn code_rows<'a>(
        &'a self,
        layout: &'a LayoutSource,
        lines: &'a [TextLine],
    ) -> impl Iterator<Item = (usize, isize)> + 'a {
        let text = layout.text();
        let mut pending = 0;
        lines.iter().enumerate().filter_map(move |(row, line)| {
            let skipped = line.is_blank(text) || Self::starts_inside(layout, *line);
            let delta = pending;
            pending = if skipped {
                pending + self.rows[row]
            } else {
                self.rows[row]
            };
            (!skipped).then_some((row, delta))
        })
    }

    /// Whether `line` starts inside a string or block comment.
    fn starts_inside(layout: &LayoutSource, line: TextLine) -> bool {
        line.start_byte > 0 && layout.is_protected_at(line.start_byte - 1)
    }
}

/// The spans holding each of an ascending sequence of bytes, found in one
/// sweep over spans that nest or are disjoint, each carrying a `T`.
#[derive(Debug)]
struct Enclosing<T> {
    /// The spans not reached yet, by start, outer before inner.
    pending: Peekable<vec::IntoIter<(Range<usize>, T)>>,
    /// The spans holding the last byte asked for, outermost first.
    open: Vec<(Range<usize>, T)>,
}

impl<T> Enclosing<T> {
    /// A sweep over `spans`, in any order.
    fn new(mut spans: Vec<(Range<usize>, T)>) -> Self {
        spans.sort_by_key(|(span, _)| (span.start, Reverse(span.end)));
        Self {
            pending: spans.into_iter().peekable(),
            open: Vec::new(),
        }
    }

    /// The spans holding `byte`, outermost first; `byte` never decreases
    /// from one call to the next.
    fn at(&mut self, byte: usize) -> &[(Range<usize>, T)] {
        while let Some(entered) = self.pending.next_if(|(span, _)| span.start <= byte) {
            self.leave_before(entered.0.start);
            self.open.push(entered);
        }
        self.leave_before(byte);
        &self.open
    }

    /// Drop the open spans ending at or before `byte`.
    fn leave_before(&mut self, byte: usize) {
        while self.open.last().is_some_and(|(span, _)| span.end <= byte) {
            self.open.pop();
        }
    }
}

/// What a line can continue, in layout bytes: every expression standing
/// alone as a statement or a list element, and the tokens that line up with
/// their construct instead of continuing it, namely clause keywords, the
/// branch of an `else`, and an assignment chained as another one's value. In
///
/// ```m2
/// x = if a then
///      {b, c}
/// else d
/// ```
///
/// the statements are the whole cell and the elements `b` and `c`, so the
/// second line continues the first, while the third starts with `else` and
/// lines up with the `if`.
#[derive(Debug)]
struct Statements<'a> {
    /// Where the syntax now is.
    layout: &'a LayoutSource,
    /// The statements' and elements' bytes.
    units: Vec<(Range<usize>, ())>,
    /// The first byte of each token lining up with its construct, ascending.
    aligned: Vec<usize>,
}

impl<'a> Statements<'a> {
    /// Every statement and aligned token of `syntax`, where `layout` has them.
    fn new(syntax: &SyntaxSnapshot, layout: &'a LayoutSource) -> Self {
        let mut statements = Self {
            layout,
            units: Vec::new(),
            aligned: Vec::new(),
        };
        syntax.visit(&mut statements);
        statements.aligned.sort_unstable();
        statements
    }

    /// Note `node` as a statement or element.
    fn unit(&mut self, node: &impl Spanned) {
        self.units
            .extend(self.layout.syntax_range(node).map(|bytes| (bytes, ())));
    }

    /// Note `node` as lining up with its construct.
    fn align(&mut self, node: &impl Spanned) {
        self.aligned
            .extend(self.layout.syntax_range(node).map(|bytes| bytes.start));
    }
}

/// Visits of clauses that align their keyword, as `visit_then_clause(ThenClause).then_token`.
macro_rules! aligned_clauses {
    ($($visit:ident($node:ty).$keyword:ident),* $(,)?) => {$(
        fn $visit(&mut self, node: &'ast $node) {
            self.align(&node.$keyword);
            visit::$visit(self, node);
        }
    )*};
}

impl<'ast> Visit<'ast> for Statements<'_> {
    fn visit_elements(&mut self, node: &'ast Elements) {
        match node {
            Elements::Single(statement) => self.unit(statement.as_ref()),
            Elements::Pack(pack) => pack.elems.iter().for_each(|element| self.unit(element)),
        }
        visit::visit_elements(self, node);
    }

    fn visit_expr_paren(&mut self, node: &'ast ExprParen) {
        if let Some(statement) = &node.expr {
            self.unit(statement.as_ref());
        }
        visit::visit_expr_paren(self, node);
    }

    fn visit_else_clause(&mut self, node: &'ast ElseClause) {
        self.align(&node.else_token);
        self.align(node.expr.as_ref());
        visit::visit_else_clause(self, node);
    }

    fn visit_expr_assign(&mut self, node: &'ast ExprAssign) {
        if let Expr::Assign(chained) = node.right.as_ref() {
            self.align(chained);
        }
        visit::visit_expr_assign(self, node);
    }

    aligned_clauses!(
        visit_then_clause(ThenClause).then_token,
        visit_do_clause(DoClause).do_token,
        visit_list_clause(ListClause).list_token,
        visit_except_clause(ExceptClause).except_token,
        visit_when_clause(WhenClause).when_token,
        visit_of_clause(OfClause).of_token,
        visit_in_clause(InClause).in_token,
        visit_from_clause(FromClause).from_token,
        visit_to_clause(ToClause).to_token,
    );
}

/// The continuing lines of a layout, decided line by line in order.
#[derive(Debug)]
struct Continuations<'a> {
    /// The layout's lines.
    lines: &'a [TextLine],
    /// The statements and elements around the line in question.
    units: Enclosing<()>,
    /// The interiors of the brackets around it, from just after the opener
    /// through the closer, each with the row of its opener.
    brackets: Enclosing<usize>,
    /// The first byte of each token lining up with its construct, ascending.
    aligned: Vec<usize>,
    /// Whether each row decided so far continues a statement.
    continues: Vec<bool>,
}

impl<'a> Continuations<'a> {
    /// The sweep over `layout`, split as `lines`.
    fn new(syntax: &SyntaxSnapshot, layout: &LayoutSource, lines: &'a [TextLine]) -> Self {
        let statements = Statements::new(syntax, layout);
        let brackets = Bracket::all(syntax, layout).into_iter().map(|bracket| {
            let interior_end = bracket.close.map_or(usize::MAX, |close| close.end);
            let opener = TextLine::row_of(lines, bracket.open.start);
            (bracket.open.end..interior_end, opener)
        });
        Self {
            lines,
            units: Enclosing::new(statements.units),
            brackets: Enclosing::new(brackets.collect()),
            aligned: statements.aligned,
            continues: vec![false; lines.len()],
        }
    }

    /// `hangs(L)` of the module documentation for line `row`, given the
    /// first token at or after its start that is not in a comment, and how
    /// many of the brackets around it close without carrying their opener's
    /// hang. Rows come in ascending order.
    fn hangs(&mut self, row: usize, token: usize, uncarried: usize) -> usize {
        let around = self.brackets.at(self.lines[row].start_byte);
        let unit = self.units.at(token).last().map(|(unit, ())| unit.start);
        self.continues[row] = unit.is_some_and(|unit| {
            let unit_row = TextLine::row_of(self.lines, unit);
            unit_row < row
                && around
                    .last()
                    .is_none_or(|(interior, opener)| interior.start <= unit && *opener < unit_row)
        }) && self.aligned.binary_search(&token).is_err();
        let mut previous = None;
        around[..around.len() - uncarried]
            .iter()
            .map(|(_, opener)| *opener)
            .chain([row])
            .filter(|row| previous.replace(*row) != Some(*row) && self.continues[*row])
            .count()
    }
}

impl ColumnIndent {
    /// The indentation of `layout` with `width` columns per bracket.
    pub(super) fn compute(
        syntax: &SyntaxSnapshot,
        layout: &LayoutSource,
        width: usize,
        closers: CloserIndent,
        tab_width: usize,
    ) -> Self {
        let text = layout.text();
        let lines = TextLine::all(text);
        let balance = BracketBalance::new(syntax, layout, &lines);
        let leading_closers = lines
            .iter()
            .map(|line| Self::leading_closers(text, line.content_start(text), &balance.closers))
            .collect::<Vec<_>>();
        let written = |line: TextLine| Whitespace::width(line.indentation(text), tab_width);
        let mut indents = lines
            .iter()
            .map(|line| {
                if line.is_blank(text) {
                    LineIndent::Blank
                } else {
                    LineIndent::Kept(written(*line))
                }
            })
            .collect::<Vec<_>>();
        let code_rows = balance.code_rows(layout, &lines).collect::<Vec<_>>();
        let mut next_token = text.len();
        let mut tokens = vec![next_token; lines.len()];
        for &(row, _) in code_rows.iter().rev() {
            let start = lines[row].content_start(text);
            if !layout.starts_line_comment(start) {
                next_token = start;
            }
            tokens[row] = next_token;
        }
        let mut continuations = Continuations::new(syntax, layout, &lines);
        let width = width as isize;
        let mut body = 0isize;
        for (row, delta) in code_rows {
            let line = lines[row];
            let (uncarried, dedent) = match closers {
                CloserIndent::Body => (0, 0),
                CloserIndent::Opener => {
                    (leading_closers[row].saturating_sub(1), leading_closers[row])
                }
            };
            let hang = width * continuations.hangs(row, tokens[row], uncarried) as isize;
            if layout.is_protected_within(line.start_byte..line.content_start(text)) {
                body = written(line) as isize - hang;
                continue;
            }
            body = (body + width * delta).max(0);
            indents[row] =
                LineIndent::Column((body + hang - width * dedent as isize).max(0) as usize);
        }
        Self {
            lines: indents,
            leading_closers,
        }
    }

    /// The edits indenting every line of `layout` as `settings` say, and
    /// removing trailing whitespace when configured.
    pub(super) fn edits(
        syntax: &SyntaxSnapshot,
        layout: &LayoutSource,
        settings: &FormattingSettings,
    ) -> Vec<FormatEdit> {
        let configured = &settings.indent;
        let tab_width = configured.tab_width.get();
        let columns = Self::compute(
            syntax,
            layout,
            configured.width.get(),
            configured.closers,
            tab_width,
        );
        let text = layout.text();
        let mut edits = Vec::new();
        for (line, indent) in TextLine::all(text).into_iter().zip(&columns.lines) {
            let leading = line.start_byte..line.content_start(text);
            match *indent {
                LineIndent::Blank => {
                    edits.push(FormatEdit::new(line.start_byte..line.end_byte, ""))
                }
                LineIndent::Column(column) => edits.push(FormatEdit::new(
                    leading,
                    Self::written(column, configured.whitespace, tab_width),
                )),
                LineIndent::Kept(_) => {}
            }
            let trailing = line.content_end(text).max(line.content_start(text))..line.end_byte;
            if settings.lines.trim_trailing_whitespace
                && *indent != LineIndent::Blank
                && !trailing.is_empty()
            {
                edits.push(FormatEdit::new(trailing, ""));
            }
        }
        edits
    }

    /// The column the model indents line `row` to; absent for a blank line
    /// and for one left as written.
    pub(super) fn column(&self, row: usize) -> Option<usize> {
        match self.lines[row] {
            LineIndent::Column(column) => Some(column),
            LineIndent::Blank | LineIndent::Kept(_) => None,
        }
    }

    /// Whether line `row` starts with a closing bracket.
    pub(super) fn starts_with_closer(&self, row: usize) -> bool {
        self.leading_closers
            .get(row)
            .is_some_and(|count| *count > 0)
    }

    /// How many closers, separated by spaces at most, start at `start`.
    fn leading_closers(text: &str, start: usize, closers: &[Range<usize>]) -> usize {
        let mut cursor = start;
        let mut count = 0;
        while let Ok(index) = closers.binary_search_by_key(&cursor, |close| close.start) {
            count += 1;
            cursor = closers[index].end;
            cursor += text[cursor..].len() - text[cursor..].trim_start_matches(' ').len();
        }
        count
    }

    /// An indent of `column` columns written with `whitespace`.
    fn written(column: usize, whitespace: IndentWhitespace, tab_width: usize) -> String {
        let (tabs, spaces) = match whitespace {
            IndentWhitespace::Tabs => (column / tab_width, column % tab_width),
            IndentWhitespace::Spaces => (0, column),
        };
        "\t".repeat(tabs) + &" ".repeat(spaces)
    }
}
