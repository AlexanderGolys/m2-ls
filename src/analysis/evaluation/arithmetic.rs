//! The arithmetic of exact numbers. `ZZ` and `QQ` arithmetic is native to
//! the interpreter and cannot be overloaded, so these rules hold whatever
//! methods the program installs.

use std::cmp::Ordering;

use m2_syn::Token;

use super::rules::OperationName::{self, Call, Infix, Prefix};
use super::{Knowledge, Rules};
use crate::analysis::known_value::ExactNumber;

/// The largest exponent `^` evaluates, keeping a power cheap.
const LARGEST_EXPONENT: u32 = 1 << 12;

/// An operation on two exact numbers.
type NumberOperation = fn(ExactNumber, ExactNumber) -> Option<ExactNumber>;

/// What an ordering of two numbers must be for a comparison to hold.
type OrderingTest = fn(Ordering) -> bool;

impl Rules {
    /// Registers `compute` as the value of `name` applied to two exact numbers.
    fn of_two_numbers(&mut self, name: OperationName<'static>, compute: NumberOperation) {
        self.register(name, move |[left, right]| {
            compute(left.number()?, right.number()?)
        });
    }

    /// Registers the largest or smallest of any exact numbers, whichever
    /// compares as `wanted` with the others.
    fn extremum(&mut self, name: &'static str, wanted: Ordering) {
        self.register_variadic(Call(name), move |arguments| {
            let mut numbers = arguments.iter().map(Knowledge::number);
            numbers.next()?.and_then(|first| {
                numbers.try_fold(first, |best, candidate| {
                    let candidate = candidate?;
                    Some(if candidate.compare(best)? == wanted {
                        candidate
                    } else {
                        best
                    })
                })
            })
        });
    }

    /// Registers the arithmetic, comparisons and number-theoretic functions
    /// of exact numbers.
    pub(super) fn arithmetic(&mut self) {
        let operations: [(OperationName<'static>, NumberOperation); 9] = [
            (Infix(<Token![+]>::SPELLING), ExactNumber::checked_add),
            (Infix(<Token![-]>::SPELLING), ExactNumber::checked_sub),
            (Infix(<Token![*]>::SPELLING), ExactNumber::checked_mul),
            (Infix(<Token![/]>::SPELLING), ExactNumber::checked_div),
            (
                Infix(<Token![/ /]>::SPELLING),
                ExactNumber::euclidean_quotient,
            ),
            (
                Infix(<Token![%]>::SPELLING),
                ExactNumber::euclidean_remainder,
            ),
            (Call("binomial"), ExactNumber::binomial),
            (Call("gcd"), ExactNumber::gcd),
            (Call("lcm"), ExactNumber::lcm),
        ];
        for (name, compute) in operations {
            self.of_two_numbers(name, compute);
        }
        self.of_two_numbers(Infix(<Token![^]>::SPELLING), |base, exponent| {
            base.checked_pow(exponent.as_integer()?, LARGEST_EXPONENT)
        });

        let comparisons: [(&str, OrderingTest); 6] = [
            (<Token![<]>::SPELLING, Ordering::is_lt),
            (<Token![>]>::SPELLING, Ordering::is_gt),
            (<Token![<=]>::SPELLING, Ordering::is_le),
            (<Token![>=]>::SPELLING, Ordering::is_ge),
            (<Token![==]>::SPELLING, Ordering::is_eq),
            (<Token![!=]>::SPELLING, Ordering::is_ne),
        ];
        for (operator, holds) in comparisons {
            self.register(Infix(operator), move |[left, right]| {
                Some(holds(left.number()?.compare(right.number()?)?))
            });
        }
        // `===` tells the classes apart: `1 === 1/1` is false.
        for (operator, identical) in [
            (<Token![===]>::SPELLING, true),
            (<Token![=!=]>::SPELLING, false),
        ] {
            self.register(Infix(operator), move |[left, right]| {
                Some(left.number()?.is_identical(right.number()?) == identical)
            });
        }

        self.register(Prefix(<Token![-]>::SPELLING), |[operand]| {
            operand.number()?.checked_neg()
        });
        self.register(Prefix(<Token![+]>::SPELLING), |[operand]| operand.number());
        self.register(Call("abs"), |[operand]| operand.number()?.checked_abs());
        self.extremum("max", Ordering::Greater);
        self.extremum("min", Ordering::Less);
    }
}
