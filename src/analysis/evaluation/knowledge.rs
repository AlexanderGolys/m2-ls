//! What the analysis knows of one expression, as the rules of evaluation
//! receive their arguments.

use crate::analysis::known_value::{ExactNumber, KnownRing, KnownValue, MatrixShape};
use crate::typesystem::{InferredType, SubtypeEvidence, Type};

/// Everything statically known about one expression: the classes its value
/// may have, and the value itself where the program determines it.
///
/// `2^10` has the type `ZZ` and the value `1024`; the `e` of
/// `e := expression x` has the type `↑Expression` and no value; `Expression`
/// has the type `Type` and denotes the type `Expression`. A rule reads
/// whichever part it needs: `a + b` both values, `instance(e, Expression)`
/// the type of `e` and the type `Expression` denotes, `false and x` nothing
/// of `x`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Knowledge {
    /// The classes the value may have, with their ancestry resolved where
    /// the program and its libraries name them.
    pub inferred_type: InferredType,
    /// The type the expression is, when it names one.
    pub denoted_type: Option<Type>,
    /// The value, where the program determines it.
    pub value: Option<KnownValue>,
}

impl Knowledge {
    /// The exact number the expression evaluates to.
    pub fn number(&self) -> Option<ExactNumber> {
        self.value.as_ref()?.number().copied()
    }

    /// The truth value the expression evaluates to.
    pub fn boolean(&self) -> Option<bool> {
        self.value.as_ref()?.boolean().copied()
    }

    /// The dimensions of the matrix the expression evaluates to.
    pub fn matrix(&self) -> Option<MatrixShape> {
        self.value.as_ref()?.matrix().copied()
    }

    /// The ring the expression evaluates to.
    pub fn ring(&self) -> Option<&KnownRing> {
        self.value.as_ref()?.ring()
    }

    /// Whether the value is certainly an instance of `class`, or certainly
    /// not; absent when its type leaves both open.
    pub fn is_within(&self, class: &Type) -> Option<bool> {
        match self.inferred_type.containment(class) {
            SubtypeEvidence::Proven => Some(true),
            SubtypeEvidence::Disproven => Some(false),
            SubtypeEvidence::Unknown => None,
        }
    }
}
