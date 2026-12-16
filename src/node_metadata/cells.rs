//! Document-owned cell parses and immutable syntax revisions.

use m2_syn::nodes::{Cell, Expr, ParamList};
use m2_syn::visit::{self, Visit};
use m2_syn::{
    frame_recovering, lex_str_recovering, CellStream, CellTokenStream, Comment, Comments,
    Delimiter, DelimiterValue, LexError, LexErrorKind, NativeParseError, NativeParser, Parser,
    PrettyNode, PrettyTree, Source, Span, Spanned, Token,
};
use serde_json::json;
use std::error::Error;
use std::sync::Arc;
use std::{iter, ops::Range};

use super::{CallParentheses, UngroupedText};
use crate::syntax::ExpressionSyntax;
use crate::telemetry::Timing;

/// One failure of a cell's lexer or parser, located in the document. In
/// `x = )` it is the cause "unexpected closing delimiter" over the `)`; a
/// failure the parser does not locate covers its whole cell.
#[derive(Debug)]
pub struct SyntaxError<'cell> {
    /// What the lexer or parser rejected, worded by it.
    pub cause: &'cell dyn Error,
    /// The document bytes the failure covers.
    pub bytes: Range<usize>,
}

/// A revision-specific location of an independently retained parse result.
#[derive(Debug, Clone)]
pub struct ParsedCell {
    /// Source extent used to locate this item.
    range: Range<usize>,
    /// Parse allocation shared by revisions retaining the same cell.
    data: Arc<CellData>,
}

/// Shared ownership of one cell's source, parse result, trivia, and diagnostics.
#[derive(Debug)]
struct CellData {
    /// Original UTF-8 source bytes retained for this cell or document snapshot.
    source: Arc<str>,
    /// Independently owned generated cell, without a source-file wrapper.
    syntax: Option<Cell>,
    /// Unlocated source snapshot shared by the cell syntax or its fatal diagnostic.
    source_site: Option<Span>,
    /// Comments retained alongside the cell parse.
    trivia: Vec<Comment>,
    /// Recoverable and fatal lexical errors for this cell.
    lexer_diagnostics: Vec<LexError>,
    /// Fatal grammatical error, absent when parsing succeeded.
    parse_error: Option<NativeParseError>,
    /// The source without its redundant parentheses, worked out on first use
    /// and shared by every revision retaining the cell.
    ungrouped: UngroupedText,
}

impl ParsedCell {
    /// Whether both locations retain the same parse allocation, as a reused cell does.
    #[cfg(test)]
    pub fn shares_parse_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.data, &other.data)
    }
    /// Original source bytes owned by this retained parse.
    pub fn source(&self) -> &str {
        &self.data.source
    }
    /// Cell extent in this document revision; sharing the parse does not share its location.
    pub fn document_range(&self) -> Range<usize> {
        self.range.clone()
    }
    /// Generated cell, absent for comment-only or invalid source.
    pub fn syntax(&self) -> Option<&Cell> {
        self.data.syntax.as_ref()
    }
    /// Comments retained alongside the cell, including when its code fails to parse.
    pub fn trivia(&self) -> &[Comment] {
        &self.data.trivia
    }
    /// Recoverable and fatal lexical diagnostics recorded for this cell.
    pub fn lexer_diagnostics(&self) -> &[LexError] {
        &self.data.lexer_diagnostics
    }
    /// The source without its redundant parentheses under `calls`, `None`
    /// when it has none or does not parse. Each parse works it out once.
    pub fn without_redundant_parentheses(&self, calls: CallParentheses) -> Option<&str> {
        self.data.ungrouped.of(self, calls)
    }
    /// Fatal grammatical error for the owning cell, when one was recorded.
    pub fn parse_error(&self) -> Option<&NativeParseError> {
        self.data.parse_error.as_ref()
    }

    /// Every failure of this cell's lexer and parser, each with its cause.
    pub fn syntax_errors(&self) -> impl Iterator<Item = SyntaxError<'_>> {
        let lexical = self
            .lexer_diagnostics()
            .iter()
            .map(|error| (error as &dyn Error, error.try_span()));
        let grammatical = self.parse_error().map(|error| {
            let span = match error {
                NativeParseError::Lex(error) => error.try_span(),
                NativeParseError::Tokenize(error) => error.try_span(),
                NativeParseError::Unexpected { span, .. }
                | NativeParseError::MissingOperand { span, .. }
                | NativeParseError::NewlineInApplication { span }
                | NativeParseError::InvalidAssignmentTarget { span }
                | NativeParseError::InvalidLambdaArguments { span }
                | NativeParseError::Unsupported { span, .. } => Some(span.clone()),
            };
            (error as &dyn Error, span)
        });
        lexical.chain(grammatical).map(|(cause, span)| SyntaxError {
            cause,
            bytes: span.and_then(|span| span.range()).map_or_else(
                || self.document_range(),
                |range| self.range.start + range.start..self.range.start + range.end,
            ),
        })
    }

    /// Unlocated source snapshots used by the cell's syntax and recovered trivia.
    /// Snapshot identity stays unique even when the parser recycles compact file labels.
    pub fn source_sites(&self) -> impl Iterator<Item = Span> + '_ {
        self.data.source_site.clone().into_iter().chain(
            self.trivia()
                .iter()
                .filter_map(|trivia| trivia.try_span())
                .map(|span| Span::unlocated(Arc::clone(span.source()))),
        )
    }

    /// Parses this framed source interval and retains lexical trivia even if grammar parsing fails.
    fn parse(source: &str, range: Range<usize>) -> Self {
        let _timing = Timing::start(
            "syntax.native_cell_parse",
            json!({"source_bytes": source.len(), "byte_start": range.start, "byte_end": range.end}),
        );
        let mut data = CellData {
            source: Arc::from(source),
            syntax: None,
            source_site: None,
            trivia: Vec::new(),
            lexer_diagnostics: Vec::new(),
            parse_error: None,
            ungrouped: UngroupedText::default(),
        };
        match lex_str_recovering(source) {
            Ok(recovered) => {
                let source_snapshot = recovered
                    .value
                    .try_span()
                    .map(|span| Arc::clone(span.source()))
                    .unwrap_or_else(|| Source::new(source));
                data.source_site = Some(Span::unlocated(Arc::clone(&source_snapshot)));
                data.trivia = Comments::within(&Span::ranged(source_snapshot, 0..source.len()))
                    .into_iter()
                    .collect();
                data.lexer_diagnostics = recovered.diagnostics;
                let framed = frame_recovering(recovered.value);
                let cells =
                    CellStream::from_cells(framed.cells.into_iter().chain(framed.incomplete));
                match NativeParser.parse_cells(cells) {
                    Ok(syntax) => {
                        let mut cells = syntax.cells.into_iter();
                        data.syntax = cells.next();
                        if let Some(surplus) = cells.next() {
                            data.parse_error = Some(NativeParseError::Unexpected {
                                found: "an additional cell".into(),
                                expected: "at most one cell in a framed source slice",
                                span: surplus.span(),
                            });
                        }
                        if let Some(cell) = &data.syntax {
                            data.source_site =
                                Some(Span::unlocated(Arc::clone(cell.span().source())));
                        }
                    }
                    Err(error) => data.parse_error = Some(error),
                }
            }
            Err(error) => {
                if let Some(end) = error.span().start() {
                    if let Ok(prefix) = lex_str_recovering(&source[..end]) {
                        let comments = Comments::of(&prefix.value);
                        data.trivia = comments
                            .outer()
                            .iter()
                            .chain(comments.inner())
                            .cloned()
                            .collect();
                    }
                }
                data.source_site = Some(Span::unlocated(Arc::clone(error.span().source())));
                data.lexer_diagnostics.push(error);
            }
        }
        Self {
            range,
            data: Arc::new(data),
        }
    }
}

/// The bracket pairs met so far by [`SyntaxSnapshot::delimiters`].
struct DelimiterWalk(Vec<Delimiter>);

impl<'ast> Visit<'ast> for DelimiterWalk {
    fn visit_expr(&mut self, expression: &'ast Expr) {
        self.0.extend(expression.delimiter());
        visit::visit_expr(self, expression);
    }
    fn visit_param_list(&mut self, params: &'ast ParamList) {
        self.0.push(params.params.delimiter.delimiter());
        visit::visit_param_list(self, params);
    }
}

/// Syntax shared by all capabilities for one document revision.
#[derive(Debug, Clone)]
pub struct SyntaxSnapshot {
    /// Original UTF-8 source bytes retained for this cell or document snapshot.
    source: Arc<str>,
    /// Independently retained cells in document order.
    cells: Arc<[ParsedCell]>,
    /// Current revision ranges that required reparsing.
    changed: Arc<[Range<usize>]>,
}

impl SyntaxSnapshot {
    /// Visits each successfully parsed cell using a generated syntax visitor.
    pub fn visit<'a>(&'a self, visitor: &mut (impl m2_syn::visit::Visit<'a> + ?Sized)) {
        self.visit_from(0, visitor);
    }

    /// Visits each successfully parsed cell starting at byte `start` or later.
    pub fn visit_from<'a>(
        &'a self,
        start: usize,
        visitor: &mut (impl m2_syn::visit::Visit<'a> + ?Sized),
    ) {
        for cell in self.cells_from(start) {
            if let Some(syntax) = cell.syntax() {
                visitor.visit_cell(syntax);
            }
        }
    }

    /// Every bracket pair in document order, outer before inner: collections,
    /// parentheses, call arguments, parallel-assignment targets and lambda
    /// parameter lists.
    pub fn delimiters(&self) -> Vec<Delimiter> {
        let mut walk = DelimiterWalk(Vec::new());
        self.visit(&mut walk);
        walk.0
    }

    /// Original source bytes owned by this retained parse.
    pub fn source(&self) -> &str {
        &self.source
    }
    /// Independently retained cell parses in document order.
    pub fn cells(&self) -> &[ParsedCell] {
        &self.cells
    }

    /// The cells starting at byte `start` or later, in document order.
    pub fn cells_from(&self, start: usize) -> &[ParsedCell] {
        &self.cells[self.cells.partition_point(|cell| cell.range.start < start)..]
    }

    /// The length of the text this revision shares with `previous` as the
    /// same cells at the same places: everything before the first cell that
    /// was reparsed, moved, inserted, or deleted. Typing in the third of
    /// `a = 1\nb = 2\nc = 3\n` leaves the first two cells, 12 bytes, shared.
    pub fn unchanged_prefix(&self, previous: &Self) -> usize {
        let start = |syntax: &Self, index: usize| {
            syntax
                .cells
                .get(index)
                .map_or(syntax.source.len(), |cell| cell.range.start)
        };
        let diverging = self
            .cells
            .iter()
            .zip(previous.cells.iter())
            .position(|(cell, old)| cell.range != old.range || !Arc::ptr_eq(&cell.data, &old.data))
            .unwrap_or(self.cells.len().min(previous.cells.len()));
        start(self, diverging).min(start(previous, diverging))
    }
    /// Cells touching a byte interval, including either boundary for cursor queries.
    ///
    /// A zero-width interval selects the cells on both sides of a shared
    /// boundary. An inverted interval selects no cells.
    pub fn cells_intersecting(&self, bytes: Range<usize>) -> &[ParsedCell] {
        if bytes.start > bytes.end {
            return &self.cells[0..0];
        }
        let start = self
            .cells
            .partition_point(|cell| cell.range.end < bytes.start);
        let end = self
            .cells
            .partition_point(|cell| cell.range.start <= bytes.end);
        &self.cells[start..end.max(start)]
    }
    /// The parsed cells touching `byte`, for cursor queries.
    pub fn cells_at(&self, byte: usize) -> impl Iterator<Item = &Cell> + Clone {
        self.cells_intersecting(byte..byte)
            .iter()
            .filter_map(ParsedCell::syntax)
    }
    /// Source ranges reparsed in the current document revision.
    pub fn changed_ranges(&self) -> &[Range<usize>] {
        &self.changed
    }

    /// Whether the source holds anything besides whitespace and comments,
    /// code that fails to parse included.
    pub fn has_code(&self) -> bool {
        self.cells()
            .iter()
            .any(|cell| cell.syntax().is_some() || cell.parse_error().is_some())
    }

    /// Whether any cell has lexical or grammatical diagnostics.
    pub fn has_error(&self) -> bool {
        self.cells()
            .iter()
            .any(|cell| cell.parse_error().is_some() || !cell.lexer_diagnostics().is_empty())
    }

    /// Whether `text` parses to the same syntax as this snapshot: the same
    /// cells with the same typed trees, token spellings included, wherever
    /// they sit. Only layout may differ, so `f(a,b)` and `f( a, b )` agree
    /// while `f x_1` and `f(x)_1` do not, and neither do `{a,b}` and `{a,b,}`.
    pub fn same_structure(&self, text: &str) -> bool {
        let trees = |syntax: &Self| {
            syntax
                .cells()
                .iter()
                .filter_map(ParsedCell::syntax)
                .map(PrettyTree::pretty_tree)
                .collect::<Vec<_>>()
        };
        let other = Self::parse(text, None);
        let (mine, theirs) = (trees(self), trees(&other));
        self.has_error() == other.has_error()
            && mine.len() == theirs.len()
            && mine.iter().zip(&theirs).all(|(a, b)| a.same_shape(b))
    }

    /// Frames changed source regions and shares unaffected cell allocations with the previous revision.
    pub fn parse(source: &str, previous: Option<&Self>) -> Self {
        let mut prefix = 0;
        let mut old_end = 0;
        let mut new_end = source.len();
        if let Some(old) = previous {
            if source == old.source() {
                return Self {
                    changed: Arc::from([]),
                    ..old.clone()
                };
            }
            prefix = source
                .bytes()
                .zip(old.source.bytes())
                .take_while(|(a, b)| a == b)
                .count();
            while !source.is_char_boundary(prefix) || !old.source.is_char_boundary(prefix) {
                prefix -= 1;
            }
            let mut suffix = source[prefix..]
                .bytes()
                .rev()
                .zip(old.source[prefix..].bytes().rev())
                .take_while(|(a, b)| a == b)
                .count();
            while !source.is_char_boundary(source.len() - suffix)
                || !old.source.is_char_boundary(old.source.len() - suffix)
            {
                suffix -= 1;
            }
            old_end = old.source.len() - suffix;
            new_end = source.len() - suffix;
        }
        // Include the preceding cell at a boundary: deleting whitespace can join cells.
        let first = previous.map_or(0, |old| {
            old.cells.partition_point(|cell| cell.range.end < prefix)
        });
        let start = previous
            .and_then(|old| old.cells.get(first))
            .map_or(0, |cell| cell.range.start);
        let mut cells = previous.map_or_else(Vec::new, |old| old.cells[..first].to_vec());
        // Stop framing once the changed region reaches a confirmed newline
        // boundary aligned with a retained cell in the unchanged suffix.
        let resumed = previous.and_then(|old| {
            old.cells
                .iter()
                .enumerate()
                .skip(first)
                .filter(|(_, cell)| cell.range.start >= old_end)
                .find_map(|(index, cell)| {
                    let end = new_end + cell.range.start - old_end;
                    let region = source.get(start..end)?;
                    if !region.ends_with('\n') {
                        return None;
                    }
                    let recovered = lex_str_recovering(region).ok()?;
                    if !recovered.diagnostics.is_empty()
                        || frame_recovering(recovered.value).incomplete.is_some()
                    {
                        return None;
                    }
                    Some((index, end))
                })
        });
        let rebuild_end = resumed.map_or(source.len(), |(_, end)| end);
        let mut changed = Vec::new();
        for range in frame_ranges(&source[start..rebuild_end]) {
            let range = start + range.start..start + range.end;
            let retained = previous.and_then(|old| {
                let old_start = if range.start >= new_end {
                    old_end.checked_add(range.start - new_end)?
                } else if range.end <= prefix {
                    range.start
                } else {
                    return None;
                };
                let index = old
                    .cells
                    .partition_point(|cell| cell.range.start < old_start);
                let cell = old.cells.get(index)?;
                (cell.range.start == old_start && cell.source() == &source[range.clone()]).then(
                    || ParsedCell {
                        range: range.clone(),
                        data: Arc::clone(&cell.data),
                    },
                )
            });
            cells.push(retained.unwrap_or_else(|| {
                changed.push(range.clone());
                ParsedCell::parse(&source[range.clone()], range)
            }));
        }
        if let Some((index, _)) = resumed {
            let old = previous.expect("a retained suffix belongs to a previous revision");
            cells.extend(old.cells[index..].iter().map(|cell| {
                let start = new_end + cell.range.start - old_end;
                ParsedCell {
                    range: start..start + cell.source().len(),
                    data: Arc::clone(&cell.data),
                }
            }));
        }
        Self {
            source: Arc::from(source),
            cells: cells.into(),
            changed: changed.into(),
        }
    }
}

/// Frames independently parseable source cells without guessing boundaries inside lexical constructs.
fn frame_ranges(source: &str) -> Vec<Range<usize>> {
    if source.is_empty() {
        return Vec::new();
    }
    let (tokens, failed_at) = match lex_str_recovering(source) {
        Ok(recovered) => (recovered.value, None),
        Err(error) => {
            if error.kind() == LexErrorKind::UnexpectedClosingDelimiter {
                let start = error.span().start().unwrap_or(0);
                let end = error.span().end().unwrap_or(start);
                if let Some(newline) = source[end..].find('\n') {
                    let boundary = end + newline + 1;
                    let safe = [&source[..start], &source[end..boundary]]
                        .into_iter()
                        .all(|part| {
                            lex_str_recovering(part)
                                .is_ok_and(|recovered| recovered.diagnostics.is_empty())
                        });
                    if safe {
                        let mut ranges = frame_ranges(&source[..start]);
                        if let Some(last) = ranges.last_mut().filter(|range| {
                            range.end == start && !source[range.start..range.end].ends_with('\n')
                        }) {
                            last.end = boundary;
                        } else {
                            ranges.push(start..boundary);
                        }
                        ranges.extend(
                            frame_ranges(&source[boundary..])
                                .into_iter()
                                .map(|range| boundary + range.start..boundary + range.end),
                        );
                        return ranges;
                    }
                }
            }
            // Retain completed cells before a fatal lexical error without guessing
            // a restart point inside a string, comment, or delimiter group.
            let end = error.span().start().unwrap_or(0);
            match lex_str_recovering(&source[..end]) {
                Ok(prefix) => (prefix.value, Some(end)),
                Err(_) => return iter::once(0..source.len()).collect(),
            }
        }
    };
    let framed = frame_recovering(tokens);
    let has_tail = framed.incomplete.is_some() || failed_at.is_some();
    let count = framed.cells.len();
    let mut ranges = Vec::new();
    let mut start = 0;
    for (i, tokens) in framed.cells.into_iter().enumerate() {
        let mut end = cell_end(&tokens, source);
        if i + 1 == count && !has_tail {
            end = source.len();
        }
        if start < end {
            ranges.push(start..end);
            start = end;
        }
    }
    if start < source.len() {
        ranges.push(start..source.len());
    }
    ranges
}

/// End of a framed cell including its terminating newline when appropriate.
fn cell_end(tokens: &CellTokenStream, source: &str) -> usize {
    let end = tokens.try_span().and_then(|span| span.end()).unwrap_or(0);
    let semicolon =
        tokens.last().and_then(|token| token.spelling()) == Some(<m2_syn::Token![;]>::SPELLING);
    if semicolon {
        end
    } else {
        source[end..]
            .find('\n')
            .map_or(end, |newline| end + newline + 1)
    }
}

/// Equality of presentation trees up to source location, which is what
/// layout alone can change.
trait SameShape {
    /// Whether both trees name the same nodes, details and edges.
    fn same_shape(&self, other: &Self) -> bool;
}

impl SameShape for PrettyNode {
    fn same_shape(&self, other: &Self) -> bool {
        self.name() == other.name()
            && self.role() == other.role()
            && self.detail() == other.detail()
            && self.children().len() == other.children().len()
            && self
                .children()
                .iter()
                .zip(other.children())
                .all(|(a, b)| a.label() == b.label() && a.node().same_shape(b.node()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchanged_cells_keep_allocations_and_revision_specific_locations() {
        let before = SyntaxSnapshot::parse("x = 1\ny = 2\nz = 3\n", None);
        let after = SyntaxSnapshot::parse("x = 12345\ny = 2\nz = 3\n", Some(&before));
        assert_eq!(before.cells().len(), 3);
        assert_eq!(after.cells().len(), 3);
        assert!(Arc::ptr_eq(&before.cells()[1].data, &after.cells()[1].data));
        assert_eq!(before.cells()[1].document_range(), 6..12);
        assert_eq!(after.cells()[1].document_range(), 10..16);
        assert_eq!(after.changed_ranges().len(), 1);
        assert_eq!(after.changed_ranges()[0], 0..10);
        assert_eq!(before.source(), "x = 1\ny = 2\nz = 3\n");
    }

    #[test]
    fn editing_a_boundary_reframes_joined_cells_and_retains_the_suffix() {
        let before = SyntaxSnapshot::parse("a\nb\nc\n", None);
        let after = SyntaxSnapshot::parse("a+\nb\nc\n", Some(&before));
        assert_eq!(after.cells().len(), 2);
        assert_eq!(after.cells()[0].source(), "a+\nb\n");
        assert!(after.cells()[0].syntax().is_some());
        assert!(after.cells()[1].shares_parse_with(&before.cells()[2]));
    }

    #[test]
    fn no_op_revisions_do_not_reparse() {
        let before = SyntaxSnapshot::parse("α = 1\nβ = 2\n", None);
        let after = SyntaxSnapshot::parse(before.source(), Some(&before));
        assert!(after.changed_ranges().is_empty());
        assert!(Arc::ptr_eq(&before.cells, &after.cells));
    }

    #[test]
    fn intersecting_cells_include_boundaries_and_follow_relocations() {
        let before = SyntaxSnapshot::parse("a\nb\nc\n", None);
        let after = SyntaxSnapshot::parse("alpha\nb\nc\n", Some(&before));
        let hit = before.cells_intersecting(2..2);
        assert_eq!(hit.len(), 2);
        assert!(hit[0].shares_parse_with(&before.cells()[0]));
        assert!(hit[1].shares_parse_with(&before.cells()[1]));
        let hit = after.cells_intersecting(6..6);
        assert_eq!(hit.len(), 2);
        assert!(hit[0].shares_parse_with(&after.cells()[0]));
        assert!(hit[1].shares_parse_with(&before.cells()[1]));
        assert!(after.cells_intersecting(99..100).is_empty());
        assert!(after
            .cells_intersecting(Range { start: 5, end: 2 })
            .is_empty());
    }

    #[test]
    fn malformed_cell_preserves_valid_neighbors() {
        let snapshot = SyntaxSnapshot::parse("a = 1\nf = x -> (x + )\nb = 2\n", None);
        assert_eq!(snapshot.cells().len(), 3);
        assert!(snapshot.cells()[0].syntax().is_some());
        assert!(snapshot.cells()[1].parse_error().is_some());
        assert!(snapshot.cells()[2].syntax().is_some());
    }

    #[test]
    fn unexpected_closer_preserves_following_cell() {
        let snapshot = SyntaxSnapshot::parse("a = 1\nx = )\nb = 2\n", None);
        assert_eq!(snapshot.cells().len(), 3);
        assert!(snapshot.cells()[1].syntax().is_none());
        assert_eq!(
            snapshot.cells()[1]
                .syntax_errors()
                .map(|error| error.bytes)
                .collect::<Vec<_>>(),
            vec![10..11]
        );
        assert!(snapshot.cells()[2].syntax().is_some());
    }

    #[test]
    fn unexpected_closer_recovery_matches_fresh_parse_after_edits() {
        let before = SyntaxSnapshot::parse("a = 1\nx = 2\nb = 3\n", None);
        let text = "a = 1\nx = )\nb = 3\n";
        let after = SyntaxSnapshot::parse(text, Some(&before));
        let fresh = SyntaxSnapshot::parse(text, None);
        assert_eq!(
            after
                .cells()
                .iter()
                .map(ParsedCell::document_range)
                .collect::<Vec<_>>(),
            fresh
                .cells()
                .iter()
                .map(ParsedCell::document_range)
                .collect::<Vec<_>>()
        );
        assert!(after.cells()[2].shares_parse_with(&before.cells()[2]));
        assert!(after.cells()[1].syntax().is_none());
        assert!(after.cells()[2].syntax().is_some());
    }

    #[test]
    fn unexpected_closer_does_not_split_an_unclosed_group_or_string() {
        for text in ["x = (]\ny = 2\n", "x = ) \"unfinished\ny = 2\n"] {
            let snapshot = SyntaxSnapshot::parse(text, None);
            assert_eq!(snapshot.cells().len(), 1, "{text:?}");
        }
    }

    #[test]
    fn comment_only_source_keeps_its_trivia() {
        let snapshot = SyntaxSnapshot::parse("-- comment\n", None);
        assert_eq!(snapshot.cells().len(), 1);
        assert_eq!(snapshot.cells()[0].trivia().len(), 1);
    }

    #[test]
    fn fatal_lexical_error_keeps_confirmed_prefix_cells() {
        let snapshot = SyntaxSnapshot::parse("a = 1\nb = 2\ns = \"bad\\q\"\n", None);
        assert_eq!(snapshot.cells().len(), 3);
        assert!(snapshot.cells()[0].syntax().is_some());
        assert!(snapshot.cells()[1].syntax().is_some());
        assert_eq!(snapshot.cells()[2].lexer_diagnostics().len(), 1);
    }
}
