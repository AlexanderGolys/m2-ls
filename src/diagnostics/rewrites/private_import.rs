//! `x := value P#"private dictionary"#"x"`, a package's unexported symbol
//! read through its dictionary where `importFrom` makes it visible by name.

use m2_syn::nodes::{AssignOperator, Expr};

use crate::source::SourceNavigation;
use crate::string_literal::LiteralSource;
use crate::syntax::ExpressionSyntax;

use super::unary_call::UnarySymbolCall;

/// A binding of a package's unexported symbol's value to the symbol's own
/// name, `precedence := value Core#"private dictionary"#"precedence"`, which
/// `importFrom_Core {"precedence"}` replaces by making Core's symbol itself
/// visible, so later cells read its current value rather than a copy.
///
/// Only a whole cell qualifies: Macaulay2 resolves the names of a cell when
/// it parses the cell, so an import reaches the cells after it, never its own
/// cell or a function body containing it.
#[derive(Debug, Clone, Copy)]
pub struct PrivateImport<'ast> {
    /// The package: `Core`.
    pub package: &'ast Expr,
    /// The string literal naming the symbol: `"precedence"`.
    pub name: &'ast Expr,
}

impl<'ast> PrivateImport<'ast> {
    /// The function making a package's symbols visible in the current dictionary.
    const FUNCTION: &'static str = "importFrom";
    /// The function reading a symbol's value.
    const VALUE: &'static str = "value";
    /// The package key holding its dictionary of all symbols, exported or not.
    const PRIVATE_DICTIONARY: &'static str = "private dictionary";

    /// Recognizes `x = value P#"private dictionary"#"x"`, assigned with `=`
    /// or `:=`, from a package named by a symbol.
    pub fn of(cell_value: &'ast Expr, source: &(impl SourceNavigation + ?Sized)) -> Option<Self> {
        let Expr::Assign(binding) = cell_value else {
            return None;
        };
        if !matches!(
            binding.op,
            AssignOperator::Global(_) | AssignOperator::Local(_)
        ) {
            return None;
        }
        let read = UnarySymbolCall::of(&binding.right)?;
        let lookup = read.argument.indexing()?;
        let dictionary = lookup.left.indexing()?;
        (read.function.symbol_name()? == Self::VALUE
            && dictionary.left.symbol_name().is_some()
            && dictionary.right.literal_source(source)? == Self::PRIVATE_DICTIONARY
            && lookup.right.literal_source(source)? == binding.left.symbol_name()?)
        .then_some(Self {
            package: &dictionary.left,
            name: &lookup.right,
        })
    }

    /// `importFrom_P {"x"}`, the import replacing the binding.
    pub fn replacement(self, source: &(impl SourceNavigation + ?Sized)) -> Option<String> {
        Some(format!(
            "{}_{} {{{}}}",
            Self::FUNCTION,
            source.text_for_syntax(self.package)?,
            source.text_for_syntax(self.name)?
        ))
    }
}
