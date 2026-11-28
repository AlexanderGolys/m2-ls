//! Compile-time evaluation of rings, matrices and ideals: the invariants of
//! the rings the program writes out, and the dimensions of its matrices and
//! ideals.
//!
//! Only what is cheap and certain is evaluated; a polynomial ring modulo an
//! ideal, for one, has no known invariants rather than approximate ones.

use m2_syn::nodes::{Expr, ExprBinary};
use m2_syn::Token;
use strum::EnumString;

use super::*;
use crate::analysis::evaluation::OperationName::{Call, Infix};
use crate::analysis::evaluation::{Evaluator, Knowledge, Rules};
use crate::analysis::known_value::{ExactNumber, KnownRing, MatrixShape, RingProperties};
use crate::syntax::ExpressionSyntax;

/// The most trial divisions spent finding the characteristic of a field `GF q`.
const MAX_TRIAL_DIVISIONS: i128 = 1 << 22;

/// The constructor of a matrix from its rows, `matrix {{1, 2}, {3, 4}}`.
const MATRIX: &str = "matrix";

/// The constructor of an ideal from its generators, `ideal(f, g)`.
const IDEAL: &str = "ideal";

/// The Krull dimension of a field.
const FIELD_DIMENSION: u64 = 0;

/// How the dimensions of two matrices combine under an operator, absent
/// when they do not.
type ShapeCombination = fn(MatrixShape, MatrixShape) -> Option<MatrixShape>;

/// The rings the program uses without defining them, whose invariants are
/// known: `ZZ` has dimension 1, the field `QQ` dimension 0, both characteristic 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumString)]
enum NumberRing {
    /// The integers.
    #[strum(serialize = "ZZ")]
    Integers,
    /// The rationals.
    #[strum(serialize = "QQ")]
    Rationals,
}

impl NumberRing {
    /// The invariants of the ring.
    fn properties(self) -> RingProperties {
        RingProperties {
            variables: 0,
            characteristic: Some(0),
            dimension: Some(match self {
                Self::Integers => 1,
                Self::Rationals => FIELD_DIMENSION,
            }),
        }
    }
}

impl RingProperties {
    /// The invariants of a field of the given characteristic.
    fn of_field(characteristic: u128) -> Self {
        Self {
            variables: 0,
            characteristic: Some(characteristic),
            dimension: Some(FIELD_DIMENSION),
        }
    }

    /// The prime `p` when `order` is a power of `p`, as the order of a field
    /// `GF order` must be.
    fn prime_of_prime_power(order: i128) -> Option<u128> {
        if order < 2 {
            return None;
        }
        let mut divisor: i128 = 2;
        while divisor <= MAX_TRIAL_DIVISIONS && divisor * divisor <= order {
            if order % divisor == 0 {
                let mut rest = order;
                while rest % divisor == 0 {
                    rest /= divisor;
                }
                return (rest == 1).then_some(u128::try_from(divisor).ok()?);
            }
            divisor += 1;
        }
        (divisor * divisor > order).then_some(u128::try_from(order).ok()?)
    }
}

impl KnownRing {
    /// A ring without variables that has the given invariants.
    fn basic(properties: RingProperties) -> Self {
        Self {
            structure: RingValue::Basic,
            properties: Some(properties),
        }
    }
}

impl MatrixShape {
    /// The dimensions of the sum or difference with `other`, which needs
    /// matrices of one shape.
    fn sum(self, other: Self) -> Option<Self> {
        (self == other).then_some(self)
    }

    /// The dimensions of the product with `other`, whose rows must match
    /// these columns.
    fn product(self, other: Self) -> Option<Self> {
        (self.columns == other.rows).then_some(Self {
            rows: self.rows,
            columns: other.columns,
        })
    }

    /// The dimensions of the transpose.
    fn transpose(self) -> Self {
        Self {
            rows: self.columns,
            columns: self.rows,
        }
    }
}

impl Knowledge {
    /// The invariants of the ring the expression evaluates to.
    fn ring_properties(&self) -> Option<RingProperties> {
        self.ring()?.properties
    }
}

impl Rules {
    /// Registers the invariants of rings, the dimensions of matrices, and the
    /// rings built from the rings of numbers.
    pub(in crate::analysis) fn rings(&mut self) {
        self.register(Call("numgens"), |[object]| match &object.value {
            Some(KnownValue::Ideal { generators }) => ExactNumber::count(*generators),
            _ => ExactNumber::count(object.ring_properties()?.variables),
        });
        self.register(Call("dim"), |[ring]| {
            ExactNumber::count(usize::try_from(ring.ring_properties()?.dimension?).ok()?)
        });
        self.register(Call("char"), |[ring]| {
            let characteristic = ring.ring_properties()?.characteristic?;
            Some(ExactNumber::integer(i128::try_from(characteristic).ok()?))
        });

        self.register(Call("numRows"), |[matrix]| {
            ExactNumber::count(matrix.matrix()?.rows)
        });
        self.register(Call("numColumns"), |[matrix]| {
            ExactNumber::count(matrix.matrix()?.columns)
        });
        self.register(Call("transpose"), |[matrix]| {
            Some(matrix.matrix()?.transpose())
        });
        let combinations: [(&str, ShapeCombination); 3] = [
            (<Token![+]>::SPELLING, MatrixShape::sum),
            (<Token![-]>::SPELLING, MatrixShape::sum),
            (<Token![*]>::SPELLING, MatrixShape::product),
        ];
        for (operator, combine) in combinations {
            self.register(Infix(operator), move |[left, right]| {
                combine(left.matrix()?, right.matrix()?)
            });
        }

        // `GF q` is the field of `q` elements.
        self.register(Call("GF"), |[order]| {
            let order = order.number()?.as_integer()?;
            Some(KnownRing::basic(RingProperties::of_field(
                RingProperties::prime_of_prime_power(order)?,
            )))
        });
        // `ZZ/n`: the quotient of a ring of dimension 1 without variables.
        self.register(Infix(<Token![/]>::SPELLING), |[ring, modulus]| {
            let known = ring.ring()?;
            let properties = known.properties?;
            if properties.variables != 0 || properties.dimension != Some(1) {
                return None;
            }
            let modulus = u128::try_from(modulus.number()?.as_integer()?)
                .ok()
                .filter(|modulus| *modulus >= 2)?;
            Some(KnownRing {
                structure: RingValue::Quotient(Box::new(known.structure.clone())),
                properties: Some(RingProperties::of_field(modulus)),
            })
        });
    }
}

impl<'ast, S, K> Evaluator<'_, 'ast, '_, S, K>
where
    S: SourceNavigation + ?Sized,
    K: PositionedTypeKnowledge + ?Sized,
{
    /// The ring of numbers `name` is, when the program leaves it alone.
    pub(in crate::analysis) fn number_ring(name: &str) -> Option<KnownRing> {
        name.parse::<NumberRing>()
            .ok()
            .map(|ring| KnownRing::basic(ring.properties()))
    }

    /// The ring `coefficients[variables]` that `whole` constructs: a
    /// polynomial ring over a ring of known dimension has that dimension
    /// plus its variables.
    pub(in crate::analysis) fn polynomial_ring(
        &self,
        whole: &'ast Expr,
        constructor: &'ast ExprBinary,
    ) -> Option<KnownRing> {
        syntax::RingSyntax::constructor_variables(constructor)?;
        let structure = self
            .session
            .ring_values(self.session.scope_at(whole))
            .value(whole)?;
        let RingValue::Polynomial { variables, .. } = &structure else {
            return None;
        };
        let adjoined = variables
            .iter()
            .map(RingGenerator::variable_count)
            .sum::<Option<usize>>()?;
        let coefficients = self.value(&constructor.left)?.ring()?.properties?;
        Some(KnownRing {
            properties: Some(RingProperties {
                variables: adjoined,
                characteristic: coefficients.characteristic,
                dimension: coefficients
                    .dimension
                    .and_then(|dimension| dimension.checked_add(u64::try_from(adjoined).ok()?)),
            }),
            structure,
        })
    }

    /// The object `constructor` builds from `arguments` written out, whose
    /// dimensions are those of the source: the rows of a `matrix`, the
    /// generators of an `ideal`.
    pub(in crate::analysis) fn written_out(
        &self,
        constructor: &str,
        arguments: &[&'ast Expr],
    ) -> Option<KnownValue> {
        match (constructor, arguments) {
            (MATRIX, [.., rows]) => Self::matrix_literal(rows).map(Into::into),
            (IDEAL, [generators]) => {
                Self::list_length(generators).map(|generators| KnownValue::Ideal { generators })
            }
            (IDEAL, [_, _, ..]) => Some(KnownValue::Ideal {
                generators: arguments.len(),
            }),
            _ => None,
        }
    }

    /// The number of elements of a list written out in the source.
    fn list_length(list: &Expr) -> Option<usize> {
        let list = list.unparenthesized()?;
        matches!(list, Expr::List(_))
            .then(|| list.collection_elements().map(|elements| elements.len()))?
    }

    /// The dimensions of the matrix `{{...}, ...}` of rows written out, whose
    /// rows must have one length.
    fn matrix_literal(rows: &Expr) -> Option<MatrixShape> {
        let lengths = rows
            .unparenthesized()?
            .collection_elements()?
            .into_iter()
            .map(|row| Self::list_length(row?))
            .collect::<Option<Vec<_>>>()?;
        let columns = *lengths.first()?;
        lengths
            .iter()
            .all(|length| *length == columns)
            .then_some(MatrixShape {
                rows: lengths.len(),
                columns,
            })
    }
}
