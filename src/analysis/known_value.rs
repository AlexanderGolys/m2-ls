//! Values the analysis knows at compile time, beyond their types: what lets
//! `S_6` evaluate to the generator `z` where its type says only that it is
//! an element of `S`, and `2^10` to `1024`.

use std::fmt::{self, Display, Formatter};

use super::ring::RingValue;

mod number;

pub use number::ExactNumber;

/// What is statically known of a ring: its generator count, characteristic and
/// Krull dimension, each absent when the program does not determine it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingProperties {
    /// The variables the ring adjoins to its coefficient ring: `numgens`.
    pub variables: usize,
    /// The characteristic, where it is determined.
    pub characteristic: Option<u128>,
    /// The Krull dimension, where it is determined.
    pub dimension: Option<u64>,
}

impl Display for RingProperties {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        let noun = if self.variables == 1 {
            "variable"
        } else {
            "variables"
        };
        write!(formatter, "{} {noun}", self.variables)?;
        if let Some(characteristic) = self.characteristic {
            write!(formatter, ", char {characteristic}")?;
        }
        if let Some(dimension) = self.dimension {
            write!(formatter, ", dim {dimension}")?;
        }
        Ok(())
    }
}

/// A ring the program determines: the variables its subscripts select, and
/// its invariants where they follow. `QQ[x, y]` has the variables `x`, `y` and
/// the invariants "2 variables, char 0, dim 2"; `R/I` keeps the variables of
/// `R` and has no known invariants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownRing {
    /// Which variables the subscripts of the ring select.
    pub structure: RingValue,
    /// Generator count, characteristic and dimension, where determined.
    pub properties: Option<RingProperties>,
}

impl Display for KnownRing {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self.properties {
            Some(properties) => properties.fmt(formatter),
            None => formatter.write_str("ring"),
        }
    }
}

/// The dimensions of a matrix the program writes out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatrixShape {
    /// Number of rows: the generators of its target.
    pub rows: usize,
    /// Number of columns: the generators of its source.
    pub columns: usize,
}

impl Display for MatrixShape {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}×{} matrix", self.rows, self.columns)
    }
}

/// A value the program certainly computes, recorded on the binding state
/// holding it or derived from the expression supplying it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum KnownValue {
    /// A ring the program writes out, `QQ[x, y]`.
    Ring(KnownRing),
    /// An exact number.
    Number(ExactNumber),
    /// A truth value.
    Boolean(bool),
    /// A matrix whose dimensions the program determines.
    Matrix(MatrixShape),
    /// An ideal whose number of generators the program determines.
    Ideal {
        /// The generators written out.
        generators: usize,
    },
}

impl Display for KnownValue {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ring(ring) => ring.fmt(formatter),
            Self::Number(number) => number.fmt(formatter),
            Self::Boolean(value) => value.fmt(formatter),
            Self::Matrix(shape) => shape.fmt(formatter),
            Self::Ideal { generators } => {
                let noun = if *generators == 1 {
                    "generator"
                } else {
                    "generators"
                };
                write!(formatter, "ideal with {generators} {noun}")
            }
        }
    }
}

/// Declares, for each listed variant, the conversion of its payload into a
/// [`KnownValue`] and the accessor reading that payload back.
macro_rules! payloads {
    ($($(#[$doc:meta])* $accessor:ident: $variant:ident($payload:ty)),* $(,)?) => {
        $(impl From<$payload> for KnownValue {
            fn from(value: $payload) -> Self {
                Self::$variant(value)
            }
        })*

        impl KnownValue {
            $($(#[$doc])*
            pub fn $accessor(&self) -> Option<&$payload> {
                match self {
                    Self::$variant(value) => Some(value),
                    _ => None,
                }
            })*
        }
    };
}

payloads! {
    /// The ring, when the value is one.
    ring: Ring(KnownRing),
    /// The exact number, when the value is one.
    number: Number(ExactNumber),
    /// The truth value, when the value is one.
    boolean: Boolean(bool),
    /// The dimensions, when the value is a matrix.
    matrix: Matrix(MatrixShape),
}
