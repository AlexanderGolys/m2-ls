//! Compile-time evaluation: the values the program certainly computes,
//! found without running Macaulay2.
//!
//! An expression has the value `v` here when, *whenever it returns
//! normally, it returns `v`*. Nothing is approximated: what the program does
//! not determine has no value.
//!
//! Values come from three places:
//!
//! - what the program writes out: `1024`, `true`, `QQ[x, y]`,
//!   `matrix {{1, 2}, {3, 4}}`;
//! - a name, which has the value its assignment recorded on its binding,
//!   next to its type;
//! - an operation, computed by the [`Rules`] registered for it from the
//!   [`Knowledge`] of its arguments: `2^10`, `gcd(12, 18)`, `not true`.
//!
//! A name is followed only when the program assigns it exactly once, in a
//! scope enclosing the use, which makes its value independent of control
//! flow.

use m2_syn::nodes::{BinaryOperator, Expr, ExprBinary, Literal, Symbol};
use tower_lsp::lsp_types::Position;

use super::inference::session::InferenceSession;
use super::known_value::{ExactNumber, KnownRing, KnownValue};
use super::typechecker::TypeChecker;
use super::{Analysis, BindingStateId, InfixSyntax};
use crate::source::{SourceNavigation, SyntaxSource};
use crate::syntax::ExpressionSyntax;
use crate::typesystem::{PositionedTypeKnowledge, TypeKnowledge};

mod arithmetic;
mod knowledge;
mod logic;
mod rules;

pub use knowledge::Knowledge;
pub use rules::{OperationName, Rules};

/// The spelling of the truth value `true`.
const TRUE: &str = "true";

/// The spelling of the truth value `false`.
const FALSE: &str = "false";

/// Evaluates the expressions of one syntax revision, sharing the inference
/// and the values of the session it is made by.
pub struct Evaluator<'session, 'ast, 'request, S: ?Sized, K: ?Sized> {
    /// The session whose types and remembered values evaluation shares.
    pub(super) session: &'session InferenceSession<'ast, 'request, S, K>,
}

impl<'session, 'ast, 'request, S, K> Evaluator<'session, 'ast, 'request, S, K>
where
    S: SourceNavigation + ?Sized,
    K: PositionedTypeKnowledge + ?Sized,
{
    /// An evaluator over the expressions of `session`.
    pub fn new(session: &'session InferenceSession<'ast, 'request, S, K>) -> Self {
        Self { session }
    }

    /// Everything known of `expression`: its type and its value.
    pub fn knowledge(&self, expression: &'ast Expr) -> Knowledge {
        Knowledge {
            inferred_type: self
                .session
                .infer(expression, self.session.scope_at(expression)),
            value: self.value(expression),
        }
    }

    /// The value `expression` certainly evaluates to, when the program
    /// determines it statically.
    pub fn value(&self, expression: &'ast Expr) -> Option<KnownValue> {
        let expression = expression.unparenthesized()?;
        self.session
            .remembered_value(expression, || self.evaluate(expression))
    }

    /// The value of an expression that is not a parenthesis.
    fn evaluate(&self, expression: &'ast Expr) -> Option<KnownValue> {
        match expression {
            literal @ Expr::Literal(Literal::Integer(_)) => {
                let value = self.session.source().text_for_syntax(literal)?;
                Some(ExactNumber::integer(value.trim().parse().ok()?).into())
            }
            Expr::Symbol(symbol) => self.named(symbol),
            Expr::Prefix(prefix) => {
                self.apply(OperationName::Prefix(prefix.op.spelling()), [&*prefix.expr])
            }
            Expr::Binary(call) if matches!(call.op, BinaryOperator::Space(_)) => {
                self.application(expression, call)
            }
            operation @ Expr::Binary(_) => {
                let operands = operation.infix_operands()?;
                self.apply(
                    OperationName::Infix(operands.operator),
                    [operands.left, operands.right],
                )
            }
            _ => None,
        }
    }

    /// The source position `syntax` starts at.
    fn position(&self, syntax: &Symbol) -> Option<Position> {
        self.session.source().position_for_syntax(syntax)
    }

    /// The value of a name: a truth value or a ring of numbers when the
    /// program leaves the name alone, otherwise what its single assignment
    /// recorded.
    fn named(&self, symbol: &'ast Symbol) -> Option<KnownValue> {
        let position = self.position(symbol)?;
        let checker = self.session.checker();
        let scope = checker.find_scope_at(position).unwrap_or(0);
        let Some(binding) = checker.get_binding_from_scope(symbol.text(), scope, position) else {
            return match symbol.text() {
                TRUE => Some(true.into()),
                FALSE => Some(false.into()),
                name => Self::number_ring(name).map(Into::into),
            };
        };
        (binding.binding.states.len() == 1
            && !binding.state.is_ring_generator
            && checker.scope_lies_within(scope, binding.state.scope_idx))
        .then(|| binding.state.known_value.clone())?
    }

    /// The name of the library function `head` calls: a name no binding of
    /// the program hides.
    fn library_callable(&self, head: &'ast Expr) -> Option<&'ast str> {
        let Expr::Symbol(name) = head.unparenthesized()? else {
            return None;
        };
        let position = self.position(name)?;
        let checker = self.session.checker();
        let scope = checker.find_scope_at(position).unwrap_or(0);
        checker
            .visible_source_binding_from_scope(
                name.text(),
                scope,
                position,
                &checker.knowledge_at(position),
            )
            .is_none()
            .then(|| name.text())
    }

    /// The value of the application `whole`: a ring or object it writes out,
    /// or a library function computed from its arguments.
    fn application(&self, whole: &'ast Expr, call: &'ast ExprBinary) -> Option<KnownValue> {
        if let Some(ring) = self.polynomial_ring(whole, call) {
            return Some(ring.into());
        }
        let callable = self.library_callable(&call.left)?;
        let arguments = call
            .right
            .arguments()
            .into_iter()
            .collect::<Option<Vec<_>>>()?;
        self.written_out(callable, &arguments)
            .or_else(|| self.apply(OperationName::Call(callable), arguments))
    }

    /// `name` applied to `arguments`, by the rules registered for it.
    fn apply(
        &self,
        name: OperationName<'_>,
        arguments: impl IntoIterator<Item = &'ast Expr>,
    ) -> Option<KnownValue> {
        let rules = Rules::get();
        if !rules.knows(name) {
            return None;
        }
        let arguments = arguments
            .into_iter()
            .map(|argument| self.knowledge(argument))
            .collect::<Vec<_>>();
        rules.apply(name, &arguments)
    }
}

impl Analysis {
    /// Records on the binding state `assigned` the value of the expression
    /// its assignment supplies. A value that `may_be_ring` and has no known
    /// invariants still records which variables its subscripts select.
    pub(super) fn retain_known_value(
        &mut self,
        assigned: BindingStateId,
        value: &Expr,
        may_be_ring: bool,
        source: &(impl SyntaxSource + ?Sized),
        knowledge: &(impl TypeKnowledge + ?Sized),
    ) {
        let checker = TypeChecker::new(self, knowledge);
        let session = InferenceSession::new(&checker, source, source.syntax());
        let known = session.evaluator().value(value).or_else(|| {
            let structure = may_be_ring
                .then(|| session.ring_values(session.scope_at(value)).value(value))??;
            Some(
                KnownRing {
                    structure,
                    properties: None,
                }
                .into(),
            )
        });
        if let Some(state) = self.binding_state_mut(assigned) {
            state.known_value = known;
        }
    }
}
