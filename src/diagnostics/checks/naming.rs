//! Naming conventions shared by declaration and option diagnostics.

use crate::macaulay2::Macaulay2Conventions;

/// Whether a name starts with an ASCII letter of the requested case and
/// continues as an identifier does, primes included: `AttribToken'` is
/// PascalCase. Leading underscores mark unused locals.
pub(super) fn follows_case(name: &str, uppercase: bool) -> bool {
    let name = name.trim_start_matches('_');
    let mut characters = name.chars();
    characters.next().is_some_and(|first| {
        if uppercase {
            first.is_ascii_uppercase()
        } else {
            first.is_ascii_lowercase()
        }
    }) && characters.all(Macaulay2Conventions::continues_identifier)
}

/// The prefix of the name of a predicate.
const PREDICATE_PREFIX: &str = "is";

/// Whether a name is that of a predicate: `is` and an uppercase letter, as in
/// `isPrime`.
pub(super) fn is_predicate(name: &str) -> bool {
    name.strip_prefix(PREDICATE_PREFIX)
        .is_some_and(|rest| rest.starts_with(|first: char| first.is_ascii_uppercase()))
}
