//! Typed structural queries shared by expression inference and call handling.

use crate::analysis::{DispatchKey, MethodDeclarationOption, MethodOptions, Operator};
use crate::macaulay2::Macaulay2Conventions;
use crate::object_registry::{ObjectName, OperatorForm};
use crate::syntax::ExpressionSyntax;
use crate::typesystem::TypeRole;
use m2_syn::{nodes::*, Span, Spanned};

/// The value produced by each generated assignment alternative.
pub trait AssignmentValue {
    /// Borrows the assigned expression without recovering it through navigation.
    fn assigned_value(&self) -> &Expr;
}

impl AssignmentValue for ExprAssign {
    fn assigned_value(&self) -> &Expr {
        &self.right
    }
}

/// A typed call of `method`, whose own options determine its runtime class.
pub trait MethodConstructor {
    /// The option's last entry among this call's immediate arguments, as
    /// `Dispatch => Thing` in `method(Dispatch => Thing)`.
    fn method_option_entry(&self, option: MethodDeclarationOption) -> Option<&ExprOption>;
    /// The value of the option's last entry among this call's immediate arguments.
    fn method_option(&self, option: MethodDeclarationOption) -> Option<&Expr> {
        self.method_option_entry(option)
            .map(|entry| entry.value.as_ref())
    }
    /// How the created method takes options: not at all when `Options` is
    /// absent or `null`, forwarded for `true`, and as a table for any other
    /// value, an empty list and `false` included.
    fn method_options(&self) -> MethodOptions {
        match self.method_option(MethodDeclarationOption::Options) {
            None => MethodOptions::Absent,
            Some(options) => match options.symbol_name() {
                Some("null") => MethodOptions::Absent,
                Some("true") => MethodOptions::Forwarded,
                _ => MethodOptions::Table,
            },
        }
    }
    /// Whether this call has the option `Binary => true`.
    fn is_binary_method_constructor(&self) -> bool {
        self.method_option(MethodDeclarationOption::Binary)
            .and_then(ExpressionSyntax::symbol_name)
            == Some("true")
    }
    /// Runtime class when this call is a method constructor.
    fn method_class(&self) -> Option<TypeRole>;
}
impl MethodConstructor for ExprBinary {
    fn method_option_entry(&self, option: MethodDeclarationOption) -> Option<&ExprOption> {
        self.right
            .arguments()
            .into_iter()
            .flatten()
            .filter_map(|argument| match argument {
                Expr::Option(entry) if entry.key.symbol_name() == Some(option.name()) => {
                    Some(entry)
                }
                _ => None,
            })
            .next_back()
    }
    fn method_class(&self) -> Option<TypeRole> {
        if self.left.symbol_name() != Some("method") {
            return None;
        }
        Some(if self.is_binary_method_constructor() {
            TypeRole::MethodFunctionBinary
        } else if self
            .method_option(MethodDeclarationOption::Dispatch)
            .and_then(ExpressionSyntax::symbol_name)
            .is_some_and(|name| DispatchKey::declared_by(name).is_some())
        {
            TypeRole::MethodFunctionSingle
        } else if self.method_options() != MethodOptions::Absent {
            TypeRole::MethodFunctionWithOptions
        } else {
            TypeRole::MethodFunction
        })
    }
}

/// An expression applying an operator, as dispatch sees it: `a + b` applies
/// `+` to `(a, b)`, `f x` applies `SPACE` to `(f, x)`, `- a` applies prefix
/// `-` to `(a)` and `n !` postfix `!` to `(n)`.
pub struct OperatorApplication<'ast> {
    /// The operator and the form it is written in.
    pub operator: Operator,
    /// The operands, in dispatch order.
    pub operands: Vec<&'ast Expr>,
    /// The first and last expression of the source showing the application:
    /// the operator with the values beside it. A chain of the same operator
    /// shows only its element nearest the operator, so the second `|` of
    /// `a | "(" | x`, applied to `(a | "(", x)`, shows as `"(" | x`.
    pub extent: (&'ast Expr, &'ast Expr),
}

/// Recognizes the operator an expression applies.
pub trait OperatorSyntax {
    /// The operator application the expression is; `None` for any other
    /// expression.
    fn operator_application(&self) -> Option<OperatorApplication<'_>>;
}

impl OperatorSyntax for Expr {
    fn operator_application(&self) -> Option<OperatorApplication<'_>> {
        let (token, form, operands, extent) = match self {
            Self::Binary(binary) => (
                match binary.op {
                    BinaryOperator::Space(_) => Macaulay2Conventions::APPLICATION_OPERATOR,
                    _ => binary.op.spelling(),
                },
                OperatorForm::Binary,
                vec![&*binary.left, &*binary.right],
                (
                    binary.left.chain_element(binary, |link| &link.right),
                    binary.right.chain_element(binary, |link| &link.left),
                ),
            ),
            Self::Prefix(prefix) => (
                prefix.op.spelling(),
                OperatorForm::Prefix,
                vec![&*prefix.expr],
                (self, self),
            ),
            Self::Postfix(postfix) => (
                postfix.op.spelling(),
                OperatorForm::Postfix,
                vec![&*postfix.expr],
                (self, self),
            ),
            _ => return None,
        };
        Some(OperatorApplication {
            operator: Operator {
                token: ObjectName::new(token),
                form,
            },
            operands,
            extent,
        })
    }
}

/// Walks chains of one binary operator, as the parser associates them.
trait OperatorChain {
    /// The element of `operator`'s chain this operand ends in on the side
    /// `toward` follows: in `a | b | c`, the left operand `a | b` of the
    /// outer `|` ends in `b` toward its right.
    fn chain_element(&self, operator: &ExprBinary, toward: fn(&ExprBinary) -> &Expr) -> &Expr;
}

impl OperatorChain for Expr {
    fn chain_element(&self, operator: &ExprBinary, toward: fn(&ExprBinary) -> &Expr) -> &Expr {
        match self {
            Self::Binary(link) if link.op.spelling() == operator.op.spelling() => {
                toward(link).chain_element(operator, toward)
            }
            _ => self,
        }
    }
}

/// Typed value operands of an explicit infix operation used for application precedence.
pub struct InfixOperands<'ast> {
    /// Operand to which the delimited application binds first.
    pub left: &'ast Expr,
    /// Operand evaluated after the application result.
    pub right: &'ast Expr,
    /// Canonical operator spelling.
    pub operator: &'static str,
    /// Where the operator is written.
    pub operator_span: Option<Span>,
}

/// Recognizes explicit infix structure without classifying navigation nodes.
pub trait InfixSyntax {
    /// Typed operands of an explicit infix expression; implicit application is excluded.
    fn infix_operands(&self) -> Option<InfixOperands<'_>>;
}

impl InfixSyntax for Expr {
    fn infix_operands(&self) -> Option<InfixOperands<'_>> {
        match self {
            Self::Binary(binary) => binary.infix_operands(),
            _ => None,
        }
    }
}

impl InfixSyntax for ExprBinary {
    fn infix_operands(&self) -> Option<InfixOperands<'_>> {
        if matches!(self.op, BinaryOperator::Space(_)) {
            return None;
        }
        Some(InfixOperands {
            left: &self.left,
            right: &self.right,
            operator: self.op.spelling(),
            operator_span: self.op.try_span(),
        })
    }
}
