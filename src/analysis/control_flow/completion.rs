//! Completion: the ways evaluating an expression can end, and the syntax a
//! guaranteed exit keeps from running.
//!
//! Every expression ends in some of the ways of [`Completions`]. One that
//! cannot end by yielding its value *diverges*, and whatever would have run
//! after it never does: the statements following it, the operation waiting
//! for its value, or the next iteration of its loop. [`Analysis::divergences`]
//! reports each as a [`Divergence`].
//!
//! Only exits written in the source count. Any expression may also fail with
//! an error of its own, which is why the fallback of a `try` is always
//! reachable, and a called function may `break` the loop calling it, which is
//! why a loop counts as endless only when no `break` is written inside it.

use std::ptr;

use bitflags::bitflags;
use m2_syn::nodes::{
    BinaryOperator, Cell, Elements, Expr, ExprBinary, ExprFor, ExprIf, ExprTry, ExprWhile, ForIter,
    LoopBody, Stmt, Symbol, TryFallback,
};
use m2_syn::visit::{self, Visit};
use m2_syn::Token;

use super::LoopStatement;
use crate::analysis::{Analysis, PositionedTypeKnowledge};
use crate::source::SourceNavigation;
use crate::syntax::{ControlSyntax, ExpressionSyntax, PackedArguments};

/// The spelling of the condition of a loop that never ends by itself.
const TRUE: &str = "true";

/// The library callables that never return to their caller, with the way a
/// call to each ends.
const DIVERGING_CALLABLES: [(&str, Completions); 2] =
    [("error", Completions::ERROR), ("exit", Completions::EXIT)];

/// The operators that evaluate their right operand only for some values of
/// the left one.
const LAZY_OPERATORS: [&str; 3] = [
    <Token![and]>::SPELLING,
    <Token![or]>::SPELLING,
    <Token![??]>::SPELLING,
];

bitflags! {
    /// The ways evaluating an expression can end. `x + 1` ends `VALUE`,
    /// `return x` ends `RETURN`, and `if c then break` ends `VALUE | BREAK`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct Completions: u8 {
        /// Yielding its value to whatever uses it.
        const VALUE = 1;
        /// Returning from the enclosing function.
        const RETURN = 1 << 1;
        /// Leaving the enclosing loop.
        const BREAK = 1 << 2;
        /// Starting the next iteration of the enclosing loop.
        const CONTINUE = 1 << 3;
        /// Raising an error.
        const ERROR = 1 << 4;
        /// Throwing a value to the enclosing `catch`.
        const THROW = 1 << 5;
        /// Ending the Macaulay2 process.
        const EXIT = 1 << 6;
        /// The ways of ending that a loop receives from its own body.
        const LOOP_TRANSFERS = Self::BREAK.bits() | Self::CONTINUE.bits();
    }
}

impl Completions {
    /// Whether no evaluation yields a value.
    pub fn diverges(self) -> bool {
        !self.contains(Self::VALUE)
    }

    /// The ways of ending when `next` is evaluated with the value of `self`.
    pub fn then(self, next: Self) -> Self {
        if self.diverges() {
            self
        } else {
            (self - Self::VALUE) | next
        }
    }
}

/// What a diverging expression keeps from running.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub enum CutOff<'ast> {
    /// The code evaluated next, from `first` through `last`: `print 2` in
    /// `(return 1; print 2)`.
    Code {
        /// The first expression never evaluated.
        first: &'ast Expr,
        /// The last expression never evaluated.
        last: &'ast Expr,
    },
    /// The operation waiting for its value: the assignment `x := return 1`,
    /// the sum `1 + error "no"`.
    Operation(&'ast Expr),
    /// The further iterations of the loop whose body it ends: those of
    /// `for x in L do return x`.
    Repetition(LoopStatement<'ast>),
}

/// An expression that never yields a value, with what that keeps from
/// running.
#[derive(Debug, Clone, Copy)]
pub struct Divergence<'ast> {
    /// The diverging expression.
    pub exit: &'ast Expr,
    /// The ways `exit` ends.
    pub ends: Completions,
    /// What never runs.
    pub cut: CutOff<'ast>,
}

impl Analysis {
    /// The divergences of `cells`, in source order of the diverging
    /// expressions.
    pub fn divergences<'ast>(
        &self,
        cells: impl IntoIterator<Item = &'ast Cell>,
        source: &(impl SourceNavigation + ?Sized),
        knowledge: &(impl PositionedTypeKnowledge + ?Sized),
    ) -> Vec<Divergence<'ast>> {
        let mut divergences = Divergences {
            analysis: self,
            source,
            knowledge,
            found: Vec::new(),
        };
        for cell in cells {
            for statement in cell.elems.arguments().into_iter().flatten() {
                divergences.settled(statement);
            }
        }
        divergences.found
    }
}

/// How an expression ends and, when it diverges, the expression that does:
/// itself, or the operand it waits for.
#[derive(Debug, Clone, Copy)]
struct Flow<'ast> {
    /// The ways the expression ends.
    ends: Completions,
    /// The diverging expression.
    exit: Option<&'ast Expr>,
}

impl<'ast> Flow<'ast> {
    /// The flow of an expression that only yields its value.
    const VALUE: Self = Self {
        ends: Completions::VALUE,
        exit: None,
    };

    /// The flow of `expression`, which ends in the ways `ends` by itself.
    fn of(expression: &'ast Expr, ends: Completions) -> Self {
        Self {
            ends,
            exit: ends.diverges().then_some(expression),
        }
    }
}

/// Evaluator of the flow of expressions, collecting their divergences.
struct Divergences<'ast, 'analysis, Source: ?Sized, Knowledge: ?Sized> {
    /// Analysis resolving the callables called.
    analysis: &'analysis Analysis,
    /// Source coordinates of the evaluated revision.
    source: &'analysis Source,
    /// Object knowledge positioned at each callable.
    knowledge: &'analysis Knowledge,
    /// Divergences found so far.
    found: Vec<Divergence<'ast>>,
}

/// The expressions of `statements`, in evaluation order.
fn statement_expressions(statements: &[Stmt]) -> impl Iterator<Item = &Expr> {
    statements
        .iter()
        .flat_map(|statement| statement.elems.arguments().into_iter().flatten())
}

/// `expression` without the parentheses that only hold it: `x` of `((x))`.
fn bare(mut expression: &Expr) -> &Expr {
    while let Expr::Paren(holder) = expression {
        match holder.expr.as_deref().filter(|_| holder.stmts.is_empty()) {
            Some(held) => expression = held,
            None => break,
        }
    }
    expression
}

/// Whether a `break` is written anywhere inside the visited syntax.
#[derive(Debug, Default)]
struct WrittenBreak(bool);

impl<'ast> Visit<'ast> for WrittenBreak {
    fn visit_expr(&mut self, expression: &'ast Expr) {
        self.0 |= matches!(expression, Expr::Break(_));
        visit::visit_expr(self, expression);
    }
}

impl<'ast, Source, Knowledge> Divergences<'ast, '_, Source, Knowledge>
where
    Source: SourceNavigation + ?Sized,
    Knowledge: PositionedTypeKnowledge + ?Sized,
{
    /// The ways `expression` ends where nothing waits for its value but the
    /// code after it. When it diverges in an operand, the operation it is
    /// never happens.
    fn settled(&mut self, expression: &'ast Expr) -> Completions {
        let flow = self.flow(expression);
        if let Some(exit) = flow.exit.filter(|exit| !ptr::eq(*exit, bare(expression))) {
            self.found.push(Divergence {
                exit,
                ends: flow.ends,
                cut: CutOff::Operation(expression),
            });
        }
        flow.ends
    }

    /// The ways `steps` end when evaluated one after another, each for the
    /// code after it. The steps after a diverging one are never evaluated.
    fn in_sequence(&mut self, steps: impl IntoIterator<Item = &'ast Expr>) -> Completions {
        let mut steps = steps.into_iter();
        let mut ends = Completions::VALUE;
        while let Some(step) = steps.next() {
            ends = ends.then(self.settled(step));
            if ends.diverges() {
                if let Some(first) = steps.next() {
                    self.found.push(Divergence {
                        exit: step,
                        ends,
                        cut: CutOff::Code {
                            first,
                            last: steps.last().unwrap_or(first),
                        },
                    });
                }
                break;
            }
        }
        ends
    }

    /// The flow of an operation that needs the value of every one of
    /// `operands`, evaluated in order: it diverges where the first of them
    /// does.
    fn strict(&mut self, operands: impl IntoIterator<Item = &'ast Expr>) -> Flow<'ast> {
        let mut ends = Completions::VALUE;
        for operand in operands {
            let flow = self.flow(operand);
            ends = ends.then(flow.ends);
            if ends.diverges() {
                return Flow { ends, ..flow };
            }
        }
        Flow { ends, exit: None }
    }

    /// The flow of `expression`, which evaluates `operands` and then ends in
    /// the way `end`: `return x`, `error "no"`.
    fn leaving(
        &mut self,
        expression: &'ast Expr,
        operands: impl IntoIterator<Item = &'ast Expr>,
        end: Completions,
    ) -> Flow<'ast> {
        let operands = self.strict(operands);
        if operands.ends.diverges() {
            operands
        } else {
            Flow::of(expression, operands.ends.then(end))
        }
    }

    /// The flow of `expression`, which holds `values` after `statements`:
    /// `(a; b)`, `{a, b}`. Without statements it needs every value, and
    /// with them each step runs for the code after it.
    fn holder(
        &mut self,
        expression: &'ast Expr,
        statements: &'ast [Stmt],
        values: impl IntoIterator<Item = &'ast Expr>,
    ) -> Flow<'ast> {
        if statements.is_empty() {
            return self.strict(values);
        }
        let steps = statement_expressions(statements).chain(values);
        Flow::of(expression, self.in_sequence(steps))
    }

    /// The flow of the collection `expression`.
    fn collection(
        &mut self,
        expression: &'ast Expr,
        statements: &'ast [Stmt],
        elements: Option<&'ast Elements>,
    ) -> Flow<'ast> {
        let elements = elements
            .into_iter()
            .flat_map(|elements| elements.arguments().into_iter().flatten());
        self.holder(expression, statements, elements)
    }

    /// The way a call of `callable` ends when it never returns, as the
    /// library callable of its name rather than a local binding.
    fn diverging_call(&self, callable: &Symbol) -> Option<Completions> {
        let name = callable.text();
        let (_, end) = DIVERGING_CALLABLES
            .into_iter()
            .find(|(diverging, _)| *diverging == name)?;
        let position = self.source.position_for_syntax(callable)?;
        let knowledge = self.knowledge.at_position(position);
        self.analysis
            .visible_source_binding_at(name, position, &knowledge)
            .is_none()
            .then_some(end)
    }

    /// The flow of the binary operation `expression`.
    fn binary(&mut self, expression: &'ast Expr, operation: &'ast ExprBinary) -> Flow<'ast> {
        let operands = [operation.left.as_ref(), operation.right.as_ref()];
        if LAZY_OPERATORS.contains(&operation.op.spelling()) {
            let left = self.flow(operands[0]);
            if left.ends.diverges() {
                return left;
            }
            return Flow::of(expression, left.ends | self.settled(operands[1]));
        }
        let end = match (&operation.op, operands[0]) {
            (BinaryOperator::Space(_), Expr::Symbol(callable)) => self.diverging_call(callable),
            _ => None,
        };
        match end {
            Some(end) => self.leaving(expression, operands, end),
            None => self.strict(operands),
        }
    }

    /// The flow of the conditional `expression`.
    fn conditional(&mut self, expression: &'ast Expr, conditional: &'ast ExprIf) -> Flow<'ast> {
        let condition = self.flow(&conditional.cond);
        if condition.ends.diverges() {
            return condition;
        }
        let chosen = self.settled(&conditional.then_clause.expr)
            | conditional
                .else_clause
                .as_ref()
                .map_or(Completions::VALUE, |clause| self.settled(&clause.expr));
        Flow::of(expression, condition.ends.then(chosen))
    }

    /// The flow of the `try` `expression`. Its fallback is always reachable,
    /// since any evaluation may fail, and without one a failure yields
    /// `null`.
    fn attempt(&mut self, expression: &'ast Expr, attempt: &'ast ExprTry) -> Flow<'ast> {
        let succeeded = attempt.then_clause.as_ref().map(|clause| &*clause.expr);
        let tried = self.in_sequence([&*attempt.expr].into_iter().chain(succeeded));
        let failed = match &attempt.fallback {
            Some(TryFallback::Else(clause)) => self.settled(&clause.expr),
            Some(TryFallback::Except(clause)) => self.settled(&clause.expr),
            None => Completions::VALUE,
        };
        Flow::of(expression, (tried - Completions::ERROR) | failed)
    }

    /// The flow of the loop `expression`, which evaluates `header` once and
    /// then `condition` and the steps of `body` on each iteration, until the
    /// condition fails unless the loop is `endless`. A loop that is left by
    /// `break` yields the value broken with.
    fn repetition(
        &mut self,
        expression: &'ast Expr,
        statement: LoopStatement<'ast>,
        header: impl IntoIterator<Item = &'ast Expr>,
        condition: Option<&'ast Expr>,
        body: &'ast LoopBody,
        endless: bool,
    ) -> Flow<'ast> {
        let header = self.strict(header);
        if header.ends.diverges() {
            return header;
        }
        let condition = condition.map_or(Completions::VALUE, |condition| self.settled(condition));
        let steps = [
            body.list_clause.as_ref().map(|clause| &*clause.expr),
            body.do_clause.as_ref().map(|clause| &*clause.expr),
        ];
        let steps = || steps.into_iter().flatten();
        let iteration = if condition.diverges() {
            condition
        } else {
            let body = self.in_sequence(steps());
            if let Some(exit) = steps()
                .last()
                .filter(|_| body.diverges() && !body.contains(Completions::CONTINUE))
            {
                self.found.push(Divergence {
                    exit,
                    ends: body,
                    cut: CutOff::Repetition(statement),
                });
            }
            condition.then(body)
        };
        let mut written = WrittenBreak::default();
        written.visit_expr(expression);
        let finished = if endless && !written.0 {
            Completions::empty()
        } else {
            Completions::VALUE
        };
        let left = iteration - Completions::VALUE - Completions::LOOP_TRANSFERS;
        let broken = if iteration.contains(Completions::BREAK) {
            Completions::VALUE
        } else {
            Completions::empty()
        };
        Flow::of(expression, header.ends.then(left | broken | finished))
    }

    /// The flow of the `while` loop `expression`.
    fn while_loop(&mut self, expression: &'ast Expr, node: &'ast ExprWhile) -> Flow<'ast> {
        self.repetition(
            expression,
            LoopStatement::While(node),
            [],
            Some(&node.cond),
            &node.body,
            node.cond.symbol_name() == Some(TRUE),
        )
    }

    /// The flow of the `for` loop `expression`, which counts without end
    /// when it has no upper bound.
    fn for_loop(&mut self, expression: &'ast Expr, node: &'ast ExprFor) -> Flow<'ast> {
        let (header, bounded): (Vec<&Expr>, bool) = match &node.iter {
            Some(ForIter::In(clause)) => (vec![&clause.expr], true),
            Some(ForIter::Range(range)) => (
                range
                    .from_clause
                    .iter()
                    .map(|clause| &*clause.expr)
                    .chain(range.to_clause.iter().map(|clause| &*clause.expr))
                    .collect(),
                range.to_clause.is_some(),
            ),
            None => (Vec::new(), false),
        };
        let condition = node.when_clause.as_ref().map(|clause| &*clause.expr);
        self.repetition(
            expression,
            LoopStatement::For(node),
            header,
            condition,
            &node.body,
            !bounded && condition.is_none(),
        )
    }

    /// The flow of `expression`.
    fn flow(&mut self, expression: &'ast Expr) -> Flow<'ast> {
        match expression {
            Expr::Symbol(_) | Expr::Literal(_) | Expr::Quote(_) => Flow::VALUE,
            Expr::Function(function) => {
                self.settled(&function.body);
                Flow::VALUE
            }
            Expr::Paren(holder) => self.holder(expression, &holder.stmts, holder.expr.as_deref()),
            Expr::Sequence(node) => self.collection(expression, &node.stmts, node.elems.as_ref()),
            Expr::List(node) => self.collection(expression, &node.stmts, node.elems.as_ref()),
            Expr::Array(node) => self.collection(expression, &node.stmts, node.elems.as_ref()),
            Expr::AngleBar(node) => self.collection(expression, &node.stmts, node.elems.as_ref()),
            Expr::Binary(operation) => self.binary(expression, operation),
            // The left side names what is assigned and is not evaluated for
            // a value.
            Expr::Assign(assignment) => self.strict([&*assignment.right]),
            Expr::Field(access) => self.strict([&*access.base]),
            Expr::Prefix(operation) => self.strict([&*operation.expr]),
            Expr::Postfix(operation) => self.strict([&*operation.expr]),
            Expr::Option(option) => self.strict([&*option.key, &*option.value]),
            Expr::Timing(timing) => self.strict([&*timing.expr]),
            Expr::Debug(debug) => self.strict(debug.expr.as_deref()),
            Expr::New(creation) => {
                let of = creation.of_clause.as_ref().map(|clause| &*clause.expr);
                let from = creation.from_clause.as_ref().map(|clause| &*clause.expr);
                self.strict([&*creation.class].into_iter().chain(of).chain(from))
            }
            Expr::Return(_) => self.leaving(
                expression,
                expression.transferred_value(),
                Completions::RETURN,
            ),
            Expr::Break(_) => self.leaving(
                expression,
                expression.transferred_value(),
                Completions::BREAK,
            ),
            Expr::Continue(_) => self.leaving(
                expression,
                expression.transferred_value(),
                Completions::CONTINUE,
            ),
            Expr::Throw(throw) => self.leaving(expression, [&*throw.expr], Completions::THROW),
            // A called function may throw or fail too, so what catches may
            // always yield a value.
            Expr::Catch(catch) => {
                let caught = self.settled(&catch.expr) - Completions::THROW;
                Flow::of(expression, caught | Completions::VALUE)
            }
            Expr::Trap(trap) => {
                let trapped = self.settled(&trap.expr) - Completions::ERROR;
                Flow::of(expression, trapped | Completions::VALUE)
            }
            Expr::If(conditional) => self.conditional(expression, conditional),
            Expr::Try(attempt) => self.attempt(expression, attempt),
            Expr::While(node) => self.while_loop(expression, node),
            Expr::For(node) => self.for_loop(expression, node),
        }
    }
}
