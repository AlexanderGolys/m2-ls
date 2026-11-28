//! Boolean connectives one operand of which the program decides: `true and
//! x` is `x`, `false and x` is `false`, and likewise for `or`.

use m2_syn::nodes::{Cell, Expr};
use m2_syn::visit::{self, Visit};
use m2_syn::Token;

use super::{RewriteKind, RewriteSite};
use crate::analysis::{Analysis, Evaluator, InferenceSession, InfixSyntax, TypeChecker};
use crate::object_registry::ObjectRegistry;
use crate::source::SyntaxSource;

/// Finds the connectives that compile-time evaluation shortens.
///
/// An operand is only ever dropped when evaluating it has no effect, since
/// the shorter expression no longer runs it: `ready() and true` keeps its
/// call, while `instance(e, Expression) and f e` loses a test that only
/// reads `e`.
pub struct DecidedOperands<'ast, 'query, Source: ?Sized> {
    /// Evaluation of the operands, sharing one inference session.
    evaluator: Evaluator<'query, 'query, 'query, Source, ObjectRegistry>,
    /// The source the replacements are written from.
    source: &'query Source,
    /// The connectives found, with their shorter forms.
    sites: Vec<RewriteSite<'ast>>,
}

impl<'ast, 'query, Source> DecidedOperands<'ast, 'query, Source>
where
    'ast: 'query,
    Source: SyntaxSource + ?Sized,
{
    /// The connectives of `cells` that an operand of known value shortens.
    pub fn sites(
        cells: &[&'ast Cell],
        source: &'query Source,
        analysis: &Analysis,
        knowledge: &ObjectRegistry,
    ) -> Vec<RewriteSite<'ast>> {
        let checker = TypeChecker::new(analysis, knowledge);
        let session = InferenceSession::new(&checker, source, source.syntax());
        let mut operands = DecidedOperands {
            evaluator: session.evaluator(),
            source,
            sites: Vec::new(),
        };
        for cell in cells {
            operands.visit_cell(cell);
        }
        operands.sites
    }

    /// The shorter form of the connective `expression`, when one operand
    /// decides it or leaves it to the other.
    fn shortened(&self, expression: &'query Expr) -> Option<String> {
        let operands = expression.infix_operands()?;
        // The value deciding the connective is also its spelling.
        let deciding = match operands.operator {
            <Token![and]>::SPELLING => false,
            <Token![or]>::SPELLING => true,
            _ => return None,
        };
        let truth = |operand| self.evaluator.value(operand)?.boolean().copied();
        let droppable = |operand| self.evaluator.is_effect_free(operand);
        let text = |operand| Some(self.source.text_for_syntax(operand)?.trim().to_string());
        let (left, right) = (truth(operands.left), truth(operands.right));
        if left == Some(deciding) {
            // The right operand never runs.
            droppable(operands.left).then(|| deciding.to_string())
        } else if left == Some(!deciding) {
            droppable(operands.left).then(|| text(operands.right))?
        } else if right == Some(!deciding) {
            droppable(operands.right).then(|| text(operands.left))?
        } else {
            (right == Some(deciding) && droppable(operands.left) && droppable(operands.right))
                .then(|| deciding.to_string())
        }
    }
}

impl<'ast, 'query, Source> Visit<'ast> for DecidedOperands<'ast, 'query, Source>
where
    'ast: 'query,
    Source: SyntaxSource + ?Sized,
{
    fn visit_expr(&mut self, expression: &'ast Expr) {
        if let Some(replacement) = self.shortened(expression) {
            self.sites.push(RewriteSite {
                kind: RewriteKind::DecidedOperand,
                expression,
                owner: None,
                replacement,
                extent: None,
                catches_errors: false,
            });
        }
        visit::visit_expr(self, expression);
    }
}
