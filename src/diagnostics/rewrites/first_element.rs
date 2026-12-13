//! `x#0` read as `first x`, and the indexings that keep it.

use std::collections::HashSet;

use m2_syn::nodes::{Cell, Expr, ExprBinary, Literal};
use m2_syn::visit::{self, Visit};
use m2_syn::{Spanned, Token};

use crate::analysis::Analysis;
use crate::object_registry::ObjectRegistry;
use crate::source::{SourceNavigation, SyntaxSource};
use crate::typesystem::{CoreType, TypeKnowledge};

/// `x#0`, the element `first x` names. `first` agrees with `#0` on strings,
/// nets, lists and sequences, while a hash table's `h#0` looks up the key
/// `0`, so a subject known to be a hash table keeps its index.
#[derive(Debug, Clone, Copy)]
pub struct FirstElement<'ast> {
    /// The indexed expression: `x` of `x#0`.
    pub subject: &'ast Expr,
}

impl<'ast> FirstElement<'ast> {
    /// The function naming a collection's first element.
    pub const FUNCTION: &'static str = "first";

    /// The index `0` the rewrite replaces.
    const INDEX: &'static str = "0";

    /// Recognizes `subject#0`.
    pub fn of(expression: &'ast Expr) -> Option<Self> {
        let index = Self::indexing(expression)?;
        matches!(index.right.as_ref(), Expr::Literal(Literal::Integer(index)) if index.text() == Self::INDEX)
            .then_some(Self {
                subject: &index.left,
            })
    }

    /// `expression` as `x#i`, the `#` indexing of `x`; `#?` and the prefix
    /// length `#x` are other operations.
    fn indexing(expression: &Expr) -> Option<&ExprBinary> {
        match expression {
            Expr::Binary(index) if index.op.spelling() == <Token![#]>::SPELLING => Some(index),
            _ => None,
        }
    }

    /// Whether `first` at `site` is the standard function, no source
    /// binding rebinding it.
    pub fn is_standard_function(
        site: &(impl Spanned + ?Sized),
        analysis: &Analysis,
        source: &(impl SyntaxSource + ?Sized),
        registry: &ObjectRegistry,
    ) -> bool {
        source.position_for_syntax(site).is_some_and(|position| {
            analysis
                .visible_source_binding_at(Self::FUNCTION, position, &registry.at(position))
                .is_none()
        })
    }

    /// Whether `first subject` names the same element at `expression`: the
    /// standard `first`, on a subject not known to be a hash table.
    pub fn is_applicable(
        self,
        expression: &Expr,
        analysis: &Analysis,
        source: &(impl SyntaxSource + ?Sized),
        registry: &ObjectRegistry,
    ) -> bool {
        let Some(position) = source.position_for_syntax(expression) else {
            return false;
        };
        let knowledge = registry.at(position);
        Self::is_standard_function(expression, analysis, source, registry)
            && !analysis
                .infer_expression_static_type(self.subject, source, &knowledge)
                .is_some_and(|ty| knowledge.descends_from(&ty, CoreType::HashTable))
    }

    /// The subjects `cell` indexes past their first element, by source text:
    /// `x` of `(x#0, x#1, x#2) = y`, where `x#0` stays parallel to the
    /// others rather than becoming `first x`.
    pub fn unpacked_subjects<'source>(
        cell: &Cell,
        source: &'source (impl SourceNavigation + ?Sized),
    ) -> HashSet<&'source str> {
        let mut indexings = UnpackedSubjects {
            source,
            found: HashSet::new(),
        };
        indexings.visit_cell(cell);
        indexings.found
    }
}

/// Collects the source text of subjects indexed by anything but `0`.
struct UnpackedSubjects<'source, Source: ?Sized> {
    /// Source text of the visited cell.
    source: &'source Source,
    /// Subjects found so far.
    found: HashSet<&'source str>,
}

impl<'ast, Source: SourceNavigation + ?Sized> Visit<'ast> for UnpackedSubjects<'_, Source> {
    fn visit_expr(&mut self, expression: &'ast Expr) {
        if let Some(index) = FirstElement::indexing(expression) {
            if FirstElement::of(expression).is_none() {
                self.found.extend(
                    self.source
                        .text_for_syntax(index.left.as_ref())
                        .map(str::trim),
                );
            }
        }
        visit::visit_expr(self, expression);
    }
}
