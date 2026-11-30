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
//!   next to its type, or for `oo`, `ooo`, `oooo` and `oN` the value an
//!   earlier input left in the output variables;
//! - an assignment to a name, `x = v` or `x := v`, which has the value `v`;
//! - an operation, computed by the [`Rules`] registered for it from the
//!   [`Knowledge`] of its arguments: `2^10`, `gcd(12, 18)`, `not true`.
//!
//! A name is followed only when the program assigns it exactly once, before
//! the use and in a scope enclosing it, which makes its value independent of
//! control flow.

use std::collections::HashSet;

use m2_syn::nodes::{BinaryOperator, Expr, ExprAssign, ExprBinary, Literal, Symbol};
use m2_syn::visit::{self, Visit};
use tower_lsp::lsp_types::Position;

use super::inference::session::InferenceSession;
use super::known_value::{ExactNumber, KnownRing, KnownValue};
use super::typechecker::TypeChecker;
use super::{Analysis, BindingStateId, BindingView, InfixSyntax, OutputReference};
use crate::meta::BindingRole;
use crate::node_metadata::SyntaxSnapshot;
use crate::object_registry::{ObjectKnowledge, ObjectName};
use crate::source::{SourceNavigation, SyntaxSource};
use crate::syntax::{AssignmentSyntax, AssignmentTarget, ExpressionSyntax};
use crate::typesystem::{InferredType, PositionedTypeKnowledge, Type, TypeKnowledge};

mod arithmetic;
mod knowledge;
mod logic;
mod rules;
mod types;

pub use knowledge::Knowledge;
pub use rules::{OperationName, Rules};

/// The spelling of the truth value `true`.
const TRUE: &str = "true";

/// The spelling of the truth value `false`.
const FALSE: &str = "false";

/// A binding as one use of its name reads it.
struct ReadBinding<'analysis> {
    /// The binding with the state visible at the use.
    view: BindingView<'analysis>,
    /// Whether every use reads that one state: the program assigns the name
    /// exactly once, before the use and in a scope enclosing it, so neither
    /// a branch not taken nor another assignment can leave it anything else.
    is_settled: bool,
}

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

    /// Everything known of `expression`: its type, its value, and the type
    /// it names.
    pub fn knowledge(&self, expression: &'ast Expr) -> Knowledge {
        Knowledge {
            inferred_type: self.certain_type(expression),
            denoted_type: self.denoted_type(expression),
            value: self.value(expression),
        }
    }

    /// The classes the value of `expression` certainly has one of. A name
    /// the program does not settle on one assignment may hold anything.
    fn certain_type(&self, expression: &'ast Expr) -> InferredType {
        let unsettled = || {
            let Expr::Symbol(symbol) = expression.unparenthesized()? else {
                return None;
            };
            Some(!self.binding(symbol)?.is_settled)
        };
        if unsettled().unwrap_or(false) {
            return InferredType::unknown();
        }
        let inferred = self
            .session
            .infer(expression, self.session.scope_at(expression));
        let Some(position) = self.session.source().position_for_syntax(expression) else {
            return inferred;
        };
        let checker = self.session.checker();
        let knowledge = checker.knowledge_at(position);
        inferred.resolved_by(|class| checker.resolve_type_at(class, position, &knowledge))
    }

    /// The type `expression` is, when it is a name of one: a library type no
    /// binding of the program hides, or a name the program binds to a type.
    fn denoted_type(&self, expression: &'ast Expr) -> Option<Type> {
        let Expr::Symbol(symbol) = expression.unparenthesized()? else {
            return None;
        };
        let checker = self.session.checker();
        let knowledge = checker.knowledge_at(self.position(symbol)?);
        let name = ObjectName::new(symbol.text());
        let identity = match self.binding(symbol) {
            Some(binding) => binding.view.state.source_type.clone()?,
            None => knowledge.resolve_type_id(&name)?,
        };
        Type::from_id(name, identity, &checker.object_relations(&knowledge))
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
            Expr::Assign(assignment) => self.assigned(assignment),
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

    /// The binding `symbol` reads, with the scope it is read from.
    fn binding(&self, symbol: &Symbol) -> Option<ReadBinding<'request>> {
        let position = self.position(symbol)?;
        let checker = self.session.checker();
        let scope = checker.find_scope_at(position).unwrap_or(0);
        let view = checker.get_binding_from_scope(symbol.text(), scope, position)?;
        // A parameter is given its value before anything reads it; any
        // other name has one only past the expression supplying it.
        let is_assigned_before = match view.state.value_range {
            Some(value) => value.end <= position,
            None => view.binding.role == BindingRole::Parameter,
        };
        Some(ReadBinding {
            is_settled: is_assigned_before
                && checker.is_assigned_once(view.binding)
                && checker.scope_lies_within(scope, view.state.scope_idx),
            view,
        })
    }

    /// The value of a name: a truth value or a ring of numbers when the
    /// program leaves the name alone, otherwise what its single assignment
    /// recorded.
    fn named(&self, symbol: &'ast Symbol) -> Option<KnownValue> {
        let Some(binding) = self.binding(symbol) else {
            return match symbol.text() {
                TRUE => Some(true.into()),
                FALSE => Some(false.into()),
                name => match OutputReference::parse(name) {
                    Some(reference) => self.session.output(symbol, reference).value,
                    None => Self::number_ring(name).map(Into::into),
                },
            };
        };
        (binding.is_settled && !binding.view.state.is_ring_generator)
            .then(|| binding.view.state.known_value.clone())?
    }

    /// The value of `assignment`, which Macaulay2 returns as the value
    /// assigned. Only an assignment to a name is followed: assigning through
    /// `#`, `.`, `_` or `<-`, or installing a method, runs code the program
    /// may install, and `x += v` returns `x + v` rather than `v`.
    fn assigned(&self, assignment: &'ast ExprAssign) -> Option<KnownValue> {
        let parts = assignment.parts();
        matches!(parts.target, AssignmentTarget::Symbol(_)).then(|| self.value(parts.value))?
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

    /// Whether evaluating `expression` does nothing but compute its value,
    /// so that code no longer running it behaves the same: it reads names
    /// and literals, applies library functions this module evaluates, and
    /// uses operators only where their value is known, which rules out a
    /// method the program installs on them.
    pub fn is_effect_free(&self, mut expression: &'ast Expr) -> bool {
        // Statements before a parenthesized value run for their effect.
        while let Expr::Paren(holder) = expression {
            let (true, Some(held)) = (holder.stmts.is_empty(), holder.expr.as_deref()) else {
                return false;
            };
            expression = held;
        }
        match expression {
            Expr::Literal(_) | Expr::Symbol(_) => true,
            Expr::Prefix(prefix) => {
                self.value(expression).is_some() && self.is_effect_free(&prefix.expr)
            }
            Expr::Binary(call) if matches!(call.op, BinaryOperator::Space(_)) => {
                self.library_callable(&call.left)
                    .is_some_and(|callable| Rules::get().knows(OperationName::Call(callable)))
                    && call.right.arguments().into_iter().all(|argument| {
                        argument.is_some_and(|argument| self.is_effect_free(argument))
                    })
            }
            Expr::Binary(operation) => {
                self.value(expression).is_some()
                    && self.is_effect_free(&operation.left)
                    && self.is_effect_free(&operation.right)
            }
            _ => false,
        }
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

/// Collects the names written other than by `=` and `:=`.
struct RewrittenNames<'names> {
    /// The names found.
    names: &'names mut HashSet<ObjectName>,
}

impl<'ast> Visit<'ast> for RewrittenNames<'_> {
    fn visit_expr_assign(&mut self, assignment: &'ast ExprAssign) {
        match assignment.parts().target {
            AssignmentTarget::Augmented(target) => {
                self.names.extend(target.symbol_name().map(ObjectName::new));
            }
            // `x <- v` assigns to the symbol `x` evaluates to, which is `x`
            // itself while nothing is assigned to it.
            AssignmentTarget::Evaluated(target) => {
                let mut symbols = Symbols::default();
                symbols.visit_expr(target);
                self.names.extend(symbols.0);
            }
            _ => {}
        }
        visit::visit_expr_assign(self, assignment);
    }
}

/// The names of the symbols of an expression.
#[derive(Default)]
struct Symbols(Vec<ObjectName>);

impl<'ast> Visit<'ast> for Symbols {
    fn visit_expr(&mut self, expression: &'ast Expr) {
        self.0.extend(expression.symbol_name().map(ObjectName::new));
        visit::visit_expr(self, expression);
    }
}

impl Analysis {
    /// Records the names of `syntax` that a compound assignment or `<-`
    /// writes, which no binding state shows.
    pub(super) fn collect_rewritten_names(&mut self, syntax: &SyntaxSnapshot) {
        let mut rewritten = RewrittenNames {
            names: &mut self.registry.rewritten_names,
        };
        for cell in syntax.cells() {
            if let Some(cell) = cell.syntax() {
                rewritten.visit_cell(cell);
            }
        }
    }
}
