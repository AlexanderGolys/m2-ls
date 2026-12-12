//! The operand types the interpreter evaluates without any installed method,
//! as [`InterpreterOperatorDomains::FILE`] lists them.

use std::collections::HashMap;
use std::sync::LazyLock;

use serde::Deserialize;

use crate::object_registry::ObjectName;

/// The domains of [`InterpreterOperatorDomains::FILE`]: `^` evaluates
/// `Number ^ Number` itself, though no method `(^, ZZ, ZZ)` is installed.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InterpreterOperatorDomains {
    /// The domains by operator, each a list of operand type names.
    domains: HashMap<ObjectName, Vec<Vec<ObjectName>>>,
}

impl InterpreterOperatorDomains {
    /// The compiled-in domain list.
    pub const FILE: &str = include_str!("data/interpreter_operator_domains.toml");

    /// The domains [`Self::FILE`] gives.
    pub fn get() -> &'static Self {
        static TABLE: LazyLock<InterpreterOperatorDomains> = LazyLock::new(|| {
            toml::from_str(InterpreterOperatorDomains::FILE)
                .unwrap_or_else(|error| panic!("the interpreter operator domains file: {error}"))
        });
        &TABLE
    }

    /// The domains the interpreter evaluates `operator` on itself; empty for
    /// an operator only its methods evaluate.
    pub fn domains(&self, operator: &ObjectName) -> &[Vec<ObjectName>] {
        self.domains.get(operator).map_or(&[], Vec::as_slice)
    }
}
