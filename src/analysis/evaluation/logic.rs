//! The logic of truth values. `and`, `or` and `not` on `Boolean` operands
//! are native to the interpreter and cannot be overloaded.

use m2_syn::Token;

use super::rules::OperationName::{Infix, Prefix};
use super::Rules;

impl Rules {
    /// Registers a connective that one operand decides: `and` is `false`
    /// once either side is, `or` is `true` once either side is, whatever the
    /// other side evaluates to. With neither side `deciding`, both must be
    /// known.
    fn connective(&mut self, operator: &'static str, deciding: bool) {
        self.register(Infix(operator), move |[left, right]| {
            let operands = [left.boolean(), right.boolean()];
            if operands.contains(&Some(deciding)) {
                Some(deciding)
            } else {
                operands.iter().all(Option::is_some).then_some(!deciding)
            }
        });
    }

    /// Registers negation, the connectives, and the strict comparisons of
    /// truth values.
    pub(super) fn logic(&mut self) {
        self.register(Prefix(<Token![not]>::SPELLING), |[operand]| {
            operand.boolean().map(|value| !value)
        });
        self.connective(<Token![and]>::SPELLING, false);
        self.connective(<Token![or]>::SPELLING, true);
        for (operator, identical) in [
            (<Token![===]>::SPELLING, true),
            (<Token![=!=]>::SPELLING, false),
        ] {
            self.register(Infix(operator), move |[left, right]| {
                Some((left.boolean()? == right.boolean()?) == identical)
            });
        }
    }
}
