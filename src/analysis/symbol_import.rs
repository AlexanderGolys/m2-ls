//! Calls binding symbols of a package by name in the current dictionary, and
//! the names they bind.
//!
//! `importFrom` reads each name in the package's private dictionary, so it
//! reaches symbols the package does not export, which no catalog records:
//! such a name is found where the package's own sources define it.

use m2_syn::nodes::{BinaryOperator, Expr, ExprBinary};
use m2_syn::Token;
use tower_lsp::lsp_types::Range as TextRange;

use crate::object_registry::ObjectName;
use crate::source::SourceNavigation;
use crate::string_literal::LiteralSource;
use crate::syntax::ExpressionSyntax;

/// A call binding symbols of a package, exported or not, by name in the
/// current dictionary: `importFrom_Core {"lprec", "rprec"}`,
/// `importFrom(Core, "lprec")`, or `exportFrom("Foo", {"bar"})`, which also
/// exports them. Macaulay2 accepts one name string or a list of them.
#[derive(Debug, Clone)]
pub struct SymbolImport<'ast> {
    /// The package, named by a symbol or a string: `Core`.
    pub package: &'ast Expr,
    /// The elements naming the imported symbols, strings when well formed:
    /// `"lprec"`, `"rprec"`.
    pub names: Vec<&'ast Expr>,
}

impl<'ast> SymbolImport<'ast> {
    /// The functions binding a package's symbols by name; `exportFrom`
    /// imports them before exporting them.
    const FUNCTIONS: [&'static str; 2] = ["importFrom", "exportFrom"];

    /// Recognizes `f_P names` and `f(P, names)` for `f` among
    /// [`Self::FUNCTIONS`].
    pub fn of(call: &'ast ExprBinary) -> Option<Self> {
        if !matches!(call.op, BinaryOperator::Space(_)) {
            return None;
        }
        let (function, package, names) = match call.left.as_ref() {
            Expr::Binary(subscript) if subscript.op.spelling() == <Token![_]>::SPELLING => (
                subscript.left.as_ref(),
                subscript.right.as_ref(),
                call.right.unparenthesized()?,
            ),
            function => {
                let [Some(package), Some(names)] = call.right.arguments()[..] else {
                    return None;
                };
                (function, package, names)
            }
        };
        if !Self::FUNCTIONS.contains(&function.symbol_name()?) {
            return None;
        }
        let names = match names {
            Expr::List(_) => names.collection_elements()?.into_iter().flatten().collect(),
            name => vec![name],
        };
        Some(Self { package, names })
    }

    /// The name of the package: `Core` for `Core` and for `"Core"`.
    pub fn package_name(&self, source: &(impl SourceNavigation + ?Sized)) -> Option<ObjectName> {
        self.package
            .symbol_name()
            .or_else(|| self.package.literal_source(source))
            .map(ObjectName::new)
    }
}

/// A name a [`SymbolImport`] binds, with the package whose symbol it binds:
/// `lprec` from `Core` in `importFrom_Core {"lprec"}`.
#[derive(Debug, Clone)]
pub struct ImportedSymbol {
    /// The bound name: `lprec`.
    pub name: ObjectName,
    /// The package whose symbol the name is bound to: `Core`.
    pub package: ObjectName,
    /// The text between the quotes of the name string, where the binding is
    /// anchored.
    pub target: TextRange,
}
