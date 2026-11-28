//! Operations a type decides: what is known of a value's class answers them
//! where the value itself is unknown.

use m2_syn::Token;

use super::rules::OperationName::{Call, Infix};
use super::{Knowledge, Rules};
use crate::analysis::known_value::ExactNumber;

/// The class of integers, whose product with the integer zero is that zero.
const INTEGERS: &str = "ZZ";

impl Knowledge {
    /// The exact zero this number is, when it is one.
    fn zero(&self) -> Option<ExactNumber> {
        self.number()
            .filter(|number| number.is_identical(ExactNumber::integer(0)))
    }
}

impl Rules {
    /// Registers the membership test of a class and the product with zero.
    pub(super) fn types(&mut self) {
        // `instance(x, T)` needs the class of `x`, not its value.
        self.register(Call("instance"), |[subject, class]| {
            subject.is_within(class.denoted_type.as_ref()?)
        });
        // An integer times the integer zero is zero, whichever integer it is.
        self.register(Infix(<Token![*]>::SPELLING), |[left, right]| {
            [(left, right), (right, left)]
                .into_iter()
                .find_map(|(factor, zero)| {
                    zero.zero()
                        .filter(|_| factor.inferred_type.is_exactly(INTEGERS))
                })
        });
    }
}
