use std::iter;

use crate::object_registry::ObjectName;

/// Declares an enum of the types a tree of `parent` edges lists, written as
/// that tree: a type's subtypes follow it in braces. Each variant is named
/// as Macaulay2 names the type, unless `= "name"` gives a spelling Rust does
/// not accept. The enum gets `name`, its inverse `named`, and `parent`.
///
/// The macro flattens the tree one node at a time, carrying the parent the
/// next node hangs below; `@up` restores the parent once a subtree ends.
macro_rules! type_tree {
    (
        $(#[$meta:meta])*
        $vis:vis enum $enum:ident { $root:ident { $($tree:tt)* } }
    ) => {
        type_tree!(@flat [$(#[$meta])* $vis enum $enum]
            [$root (stringify!($root))]
            [{ $root (stringify!($root)) [] }]
            $($tree)*);
    };
    (@flat $head:tt $parent:tt [$($node:tt)*]) => {
        type_tree!(@emit $head $($node)*);
    };
    (@flat $head:tt $finished:tt $nodes:tt @up $parent:tt $($rest:tt)*) => {
        type_tree!(@flat $head $parent $nodes $($rest)*);
    };
    (@flat $head:tt $parent:tt $nodes:tt $name:ident = $shown:literal $($rest:tt)*) => {
        type_tree!(@node $head $parent $nodes $name ($shown) $($rest)*);
    };
    (@flat $head:tt $parent:tt $nodes:tt $name:ident $($rest:tt)*) => {
        type_tree!(@node $head $parent $nodes $name (stringify!($name)) $($rest)*);
    };
    (@node $head:tt $parent:tt [$($node:tt)*] $name:ident $shown:tt { $($children:tt)* } $($rest:tt)*) => {
        type_tree!(@flat $head [$name $shown] [$($node)* { $name $shown $parent }]
            $($children)* @up $parent $($rest)*);
    };
    (@node $head:tt $parent:tt [$($node:tt)*] $name:ident $shown:tt $($rest:tt)*) => {
        type_tree!(@flat $head $parent [$($node)* { $name $shown $parent }] $($rest)*);
    };
    (
        @emit [$(#[$meta:meta])* $vis:vis enum $enum:ident]
        $({ $name:ident ($($shown:tt)*) [$($parent:ident ($($parent_shown:tt)*))?] })*
    ) => {
        $(#[$meta])*
        $vis enum $enum {
            $(
                #[doc = concat!("`", $($shown)*, "`", $(", below `", $($parent_shown)*, "`",)? ".")]
                $name,
            )*
        }

        impl $enum {
            /// The name Macaulay2 gives the type.
            pub const fn name(self) -> &'static str {
                match self {
                    $(Self::$name => $($shown)*,)*
                }
            }

            /// The type Macaulay2 names `name`.
            pub fn named(name: &str) -> Option<Self> {
                match name {
                    $($($shown)* => Some(Self::$name),)*
                    _ => None,
                }
            }

            /// The type's parent; `None` for the root.
            pub const fn parent(self) -> Option<Self> {
                match self {
                    $(Self::$name => type_tree!(@parent $($parent)?),)*
                }
            }
        }
    };
    (@parent) => { None };
    (@parent $parent:ident) => { Some(Self::$parent) };
}

type_tree! {
    /// A type the `Core` package defines, placed in the tree of `parent`
    /// edges as Macaulay2 1.26.06 places it. A value is an instance of every
    /// type on the path from its class to `Thing`: the integer `3` has class
    /// `ZZ`, so it is an instance of `ZZ`, `Number` and `Thing`.
    ///
    /// ```text
    /// CoreType::ZZ.parent() == Some(CoreType::Number)
    /// CoreType::MethodFunctionSingle.descends_from(CoreType::MethodFunction) == false
    /// ```
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    #[allow(clippy::upper_case_acronyms, reason = "variants keep Macaulay2's spelling")]
    pub enum CoreType {
        Thing {
            AtomicInt
            BasicList {
                Command
                Eliminate
                Expression {
                    Adjacent
                    AssociativeExpression { DirectSum Equation Product Sum TensorProduct }
                    BinaryOperation
                    Divide
                    FunctionApplication
                    Holder { Describe OneExpression Parenthesize ZeroExpression }
                    MapExpression
                    MatrixExpression
                    Minus
                    Power
                    RowExpression
                    SparseMonomialVectorExpression
                    SparseVectorExpression
                    Subscript
                    Superscript
                    Table
                    VectorExpression
                }
                FilePosition
                IndexedVariable
                Manipulator
                MutableList { Bag }
                Option
                Partition
                ProductOrder
                RingElement
                Time
                URL
                Vector
                VisibleList {
                    AngleBarList
                    Array
                    List { VerticalList { NumberedVerticalList } }
                    Sequence
                }
            }
            Boolean
            Database
            Dictionary { GlobalDictionary LocalDictionary }
            Error
            File
            Function {
                CompiledFunction
                CompiledFunctionClosure { MethodFunction }
                FunctionClosure {
                    Iterator
                    MethodFunctionBinary
                    MethodFunctionSingle
                    MethodFunctionWithOptions
                }
            }
            FunctionBody { CompiledFunctionBody }
            HashTable {
                DocumentTag
                Ideal { MonomialIdeal }
                ImmutableType { Module }
                Matrix
                MonoidElement
                MutableHashTable {
                    CacheTable
                    Descent
                    GroebnerBasis
                    IndexedVariableTable
                    Package
                    Resolution
                    ScriptedFunctor
                    Type {
                        HeaderType
                        Monoid { OrderedMonoid { GeneralOrderedMonoid } }
                        Ring {
                            EngineRing {
                                FractionField
                                GaloisField
                                InexactField { ComplexField RealField }
                                PolynomialRing
                                QuotientRing
                            }
                        }
                        RingFamily { InexactFieldFamily }
                        SelfInitializingType
                        WrapperType
                    }
                }
                MutableMatrix
                OptionTable { GroebnerBasisOptions }
                Program
                ProgramRun
                ProjectiveHilbertPolynomial
                RingMap
                TestInput
                VirtualTally {
                    BettiTally { MultigradedBettiTally }
                    Tally { Set }
                }
            }
            Mutex
            Net { String }
            NetFile
            Nothing
            Number {
                Constant
                IndeterminateNumber
                InexactNumber { CC CCi RR RRi }
                InexactNumberPrime = "InexactNumber'" {
                    CCPrime = "CC'"
                    CCiPrime = "CCi'"
                    RRPrime = "RR'"
                    RRiPrime = "RRi'"
                }
                InfiniteNumber
                QQ
                ZZ
            }
            Pseudocode { PseudocodeClosure }
            Symbol { Keyword }
            SymbolBody
            Task
        }
    }
}

impl CoreType {
    /// The name Macaulay2 gives the type, as a lookup key.
    pub fn object_name(self) -> ObjectName {
        ObjectName::new(self.name())
    }

    /// The type and its ancestors, up to `Thing`.
    pub fn ancestors(self) -> impl Iterator<Item = Self> {
        iter::successors(Some(self), |class| class.parent())
    }

    /// Whether `ancestor` is the type or one of its ancestors, so that every
    /// instance of the type is an instance of `ancestor`.
    pub fn descends_from(self, ancestor: Self) -> bool {
        self.ancestors().any(|class| class == ancestor)
    }
}
