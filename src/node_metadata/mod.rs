//! Retained parsed cells, the immutable syntax snapshot built from them, the
//! parentheses their parses do not need, and Markdown parsing.

use m2_syn::nodes::{TokenParseRule, TOKEN_PARSE_RULES};

mod cells;
pub mod markdown;
mod parentheses;

/// Whether the supplied spelling equals the requested generated token's canonical spelling.
pub fn matches_token<T: m2_syn::Token>(text: &str) -> bool {
    text == T::SPELLING
}

/// The parse rule of the token spelled `spelling`.
fn parse_rule(spelling: &str) -> Option<TokenParseRule> {
    let index = TOKEN_PARSE_RULES
        .binary_search_by_key(&spelling, |(token, _)| token)
        .ok()?;
    Some(TOKEN_PARSE_RULES[index].1)
}

/// The parsing precedence of the token spelled `spelling`: how tightly it
/// binds the operand on its left, `58` for `*` against `50` for `+`.
pub fn binding_precedence(spelling: &str) -> Option<u8> {
    Some(match parse_rule(spelling)? {
        TokenParseRule::Precedence(precedence)
        | TokenParseRule::Postfix(precedence)
        | TokenParseRule::Binary(precedence, _)
        | TokenParseRule::Prefix(precedence, _)
        | TokenParseRule::PrefixBinary(precedence, _, _)
        | TokenParseRule::Unary(precedence, _) => precedence,
    })
}

/// How tightly the binary operator spelled `spelling` binds its right
/// operand: an operator binding a following one of its own precedence, as
/// `->` (`14`, binding at `13`), groups to the right.
pub fn binary_strength(spelling: &str) -> Option<u8> {
    match parse_rule(spelling)? {
        TokenParseRule::Binary(_, strength) | TokenParseRule::PrefixBinary(_, strength, _) => {
            Some(strength)
        }
        _ => None,
    }
}

/// How tightly the prefix operator spelled `spelling` binds its operand:
/// `#` takes an application whole (`61`) though its binary form binds at `70`.
fn prefix_strength(spelling: &str) -> Option<u8> {
    match parse_rule(spelling)? {
        TokenParseRule::Prefix(_, strength)
        | TokenParseRule::Unary(_, strength)
        | TokenParseRule::PrefixBinary(_, _, strength) => Some(strength),
        _ => None,
    }
}

/// Where an operand sits in the operation holding it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperandPosition {
    /// Before a binary or postfix operator, or the object of a field access:
    /// `a*b` in `a*b + c`.
    Left,
    /// After a binary operator: `b*c` in `a + b*c`.
    Right,
    /// After a prefix operator: `x#0` in `#x#0`.
    Prefixed,
}

impl OperandPosition {
    /// Whether an operation spelled `inner` in this position of one spelled
    /// `outer` keeps its grouping without parentheses: `first x` as the
    /// right operand of `+` reads `a + (first x)`, while as the left operand
    /// of `^` it reads `first (x^2)`. `None` when either spelling is no
    /// operator of that arity.
    pub fn keeps_grouping(self, inner: &str, outer: &str) -> Option<bool> {
        Some(match self {
            Self::Left => binary_strength(inner)? >= binding_precedence(outer)?,
            Self::Right => binding_precedence(inner)? > binary_strength(outer)?,
            Self::Prefixed => binding_precedence(inner)? > prefix_strength(outer)?,
        })
    }
}

pub use cells::{ParsedCell, SyntaxSnapshot};
pub use parentheses::{CallParentheses, UngroupedText};
