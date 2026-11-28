//! The registry of operations evaluated at compile time: each operation the
//! analysis can compute is registered with the Rust closure computing it.

use std::collections::HashMap;
use std::fmt::{self, Debug, Formatter};
use std::sync::LazyLock;

use super::Knowledge;
use crate::analysis::known_value::KnownValue;

/// How the program spells an operation, which is what rules are registered
/// under: `gcd(a, b)` is `Call("gcd")`, `-a` is `Prefix("-")`, `a + b` is
/// `Infix("+")`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OperationName<'name> {
    /// The application of a library function by its name.
    Call(&'name str),
    /// A prefix operator by its spelling.
    Prefix(&'name str),
    /// An infix operator by its spelling.
    Infix(&'name str),
}

/// The computation of one operation from what is known of its arguments,
/// absent when that does not determine the result.
type Rule = Box<dyn Fn(&[Knowledge]) -> Option<KnownValue> + Send + Sync>;

/// Every operation the analysis evaluates, with the rules computing it.
///
/// A rule receives the [`Knowledge`] of each argument and decides by itself
/// how much of it it needs, so one registration covers a function of known
/// values as well as one decided by a type or by a single operand:
///
/// ```ignore
/// rules.register(OperationName::Infix("+"), |[a, b]| a.number()?.checked_add(b.number()?));
/// ```
///
/// An operation may have several rules, `*` multiplying numbers and
/// matrices; the first one registered that answers gives the value.
pub struct Rules {
    /// The rules of each operation, in registration order.
    table: HashMap<OperationName<'static>, Vec<Rule>>,
}

impl Debug for Rules {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.debug_set().entries(self.table.keys()).finish()
    }
}

impl Rules {
    /// The rules of every operation the analysis evaluates.
    pub fn get() -> &'static Self {
        static RULES: LazyLock<Rules> = LazyLock::new(|| {
            let mut rules = Rules {
                table: HashMap::new(),
            };
            rules.arithmetic();
            rules.logic();
            rules.rings();
            rules.types();
            rules
        });
        &RULES
    }

    /// Registers `rule` for `name` applied to exactly `ARITY` arguments.
    pub fn register<const ARITY: usize, V: Into<KnownValue>>(
        &mut self,
        name: OperationName<'static>,
        rule: impl Fn(&[Knowledge; ARITY]) -> Option<V> + Send + Sync + 'static,
    ) {
        self.register_variadic(name, move |arguments| rule(arguments.try_into().ok()?));
    }

    /// Registers `rule` for `name` applied to any number of arguments.
    pub fn register_variadic<V: Into<KnownValue>>(
        &mut self,
        name: OperationName<'static>,
        rule: impl Fn(&[Knowledge]) -> Option<V> + Send + Sync + 'static,
    ) {
        self.table
            .entry(name)
            .or_default()
            .push(Box::new(move |arguments| rule(arguments).map(Into::into)));
    }

    /// Whether any rule is registered for `name`, which tells whether the
    /// knowledge of its arguments is worth gathering.
    pub fn knows(&self, name: OperationName<'_>) -> bool {
        self.table.contains_key(&name)
    }

    /// The value of `name` applied to `arguments`, by its first rule that
    /// answers.
    pub fn apply(&self, name: OperationName<'_>, arguments: &[Knowledge]) -> Option<KnownValue> {
        self.table
            .get(&name)?
            .iter()
            .find_map(|rule| rule(arguments))
    }
}
