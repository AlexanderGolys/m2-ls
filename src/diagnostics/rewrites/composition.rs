//! Typed recognition of composed lambdas and semantic checks for mapping them.

use m2_syn::nodes::{Expr, ExprBinary, FunctionParams};
use m2_syn::Spanned;

use crate::analysis::Analysis;
use crate::object_registry::{ObjectKnowledge, ObjectName, ObjectRegistry};
use crate::source::{SourceNavigation, SyntaxSource};
use crate::syntax::ExpressionSyntax;
use crate::typesystem::{CoreType, TypeKnowledge};

use super::first_element::FirstElement;
use super::unary_call::UnarySymbolCall;

/// Standard mapping function whose two-argument form has operator notation.
const APPLY: &str = "apply";

/// `apply(collection, x -> outer(inner(x)))` with symbol-valued functions.
/// Restricting the function heads avoids hoisting computed callees out of the
/// callback, where they would be evaluated once instead of for each element.
#[derive(Debug, Clone, Copy)]
pub struct MappingComposition<'ast> {
    /// Original mapping call, used to check whether `apply` is shadowed.
    call: &'ast ExprBinary,
    /// Input traversed by `apply` and by `/`.
    pub collection: &'ast Expr,
    /// The callback, applied to each input element.
    pub composition: LambdaComposition<'ast>,
}

impl<'ast> MappingComposition<'ast> {
    /// Recognizes two unary calls forwarding a callback's sole parameter.
    /// Rejects extra arguments, multiple parameters, and use of the parameter
    /// as a function head, since that binding disappears in the replacement.
    pub fn of(expression: &'ast Expr) -> Option<Self> {
        let call = UnarySymbolCall::application(expression)?;
        if call.left.symbol_name()? != APPLY {
            return None;
        }
        let arguments = UnarySymbolCall::grouped_value(&call.right)?.arguments();
        let [Some(collection), Some(callback)] = arguments.as_slice() else {
            return None;
        };
        Some(Self {
            call,
            collection,
            composition: LambdaComposition::of(UnarySymbolCall::grouped_value(callback)?)?,
        })
    }

    /// Whether the call uses standard `apply` with a non-count input and
    /// lowercase function names. PascalCase callees are excluded as type
    /// constructors by convention; no proof of a `Function` type is required.
    pub fn is_applicable(
        &self,
        analysis: &Analysis,
        source: &(impl SyntaxSource + ?Sized),
        registry: &ObjectRegistry,
    ) -> bool {
        let Some(position) = source.position_for_syntax(self.call) else {
            return false;
        };
        let knowledge = registry.at(position);
        if analysis
            .infer_expression_static_type(self.collection, source, &knowledge)
            .is_some_and(|ty| knowledge.descends_from(&ty, CoreType::ZZ))
        {
            // `apply(n, f)` traverses `0 ..< n`; integers do not support `/ f`.
            return false;
        }
        analysis
            .visible_source_binding_at(APPLY, position, &knowledge)
            .is_none()
            && self
                .composition
                .inner
                .is_applicable(self.call, analysis, source, registry)
            && self.composition.has_function_names()
    }
}

/// The function a composition applies first: a named callee, or `first`
/// where the lambda takes its parameter's first element.
#[derive(Debug, Clone, Copy)]
pub enum InnerFunction<'ast> {
    /// `g` of `x -> f g x`.
    Named(&'ast Expr),
    /// `first`, from `x -> f x#0`.
    First,
}

impl InnerFunction<'_> {
    /// The function's source text: `g`, or `first`.
    pub fn text(self, source: &(impl SourceNavigation + ?Sized)) -> &str {
        match self {
            Self::Named(function) => source.text_for_syntax(function).unwrap_or_default().trim(),
            Self::First => FirstElement::FUNCTION,
        }
    }

    /// Whether the callee follows the lowercase function naming convention,
    /// as `first` does.
    fn has_function_name(self) -> bool {
        match self {
            Self::Named(function) => UnarySymbolCall::has_function_name(function),
            Self::First => true,
        }
    }

    /// Whether the function is what its text names at `site`: `first` must
    /// be the standard one.
    pub fn is_applicable(
        self,
        site: &(impl Spanned + ?Sized),
        analysis: &Analysis,
        source: &(impl SyntaxSource + ?Sized),
        registry: &ObjectRegistry,
    ) -> bool {
        match self {
            Self::Named(_) => true,
            Self::First => FirstElement::is_standard_function(site, analysis, source, registry),
        }
    }
}

/// Two unary calls forwarding a variadic lambda's sole parameter, the inner
/// one possibly its first element: `x -> f g x` and `x -> f x#0`.
/// Named callees avoid hoisting computed expressions out of the callback.
#[derive(Debug, Clone, Copy)]
pub struct LambdaComposition<'ast> {
    /// Function applied to the inner call's result.
    pub outer: &'ast Expr,
    /// Function receiving the forwarded parameter.
    pub inner: InnerFunction<'ast>,
    /// The `x#0` the composition replaces with `first`.
    pub first_element: Option<&'ast Expr>,
}

impl<'ast> LambdaComposition<'ast> {
    /// Recognizes `x -> outer(inner x)` and `x -> outer x#0` with
    /// statement-free grouping. Fixed parameter lists unpack sequences
    /// differently and are excluded, as are extra arguments and callees
    /// referring to the removed parameter.
    pub fn of(expression: &'ast Expr) -> Option<Self> {
        let Expr::Function(lambda) = expression else {
            return None;
        };
        let FunctionParams::Variadic(parameter) = &lambda.params else {
            return None;
        };
        let parameter = parameter.text();
        let outer = UnarySymbolCall::of(&lambda.body)?;
        if outer.function.symbol_name()? == parameter {
            return None;
        }
        if let Some(first) = FirstElement::of(outer.argument) {
            return (first.subject.symbol_name()? == parameter).then_some(Self {
                outer: outer.function,
                inner: InnerFunction::First,
                first_element: Some(outer.argument),
            });
        }
        let inner = UnarySymbolCall::of(outer.argument)?;
        (inner.argument.symbol_name()? == parameter && inner.function.symbol_name()? != parameter)
            .then_some(Self {
                outer: outer.function,
                inner: InnerFunction::Named(inner.function),
                first_element: None,
            })
    }

    /// Whether both callees follow the lowercase function naming convention.
    /// PascalCase names may denote constructors rather than functions.
    pub fn has_function_names(self) -> bool {
        UnarySymbolCall::has_function_name(self.outer) && self.inner.has_function_name()
    }
}

/// A variadic lambda applying one named function to its sole parameter,
/// `x -> f x`, which `f` replaces. Naming the function alone evaluates it
/// where the lambda is written rather than where it is called, so the name
/// must already be bound there, and only lowercase names, which denote
/// functions rather than type constructors, are accepted.
#[derive(Debug, Clone, Copy)]
pub struct ForwardingLambda<'ast> {
    /// The function the lambda forwards to.
    pub function: &'ast Expr,
}

impl<'ast> ForwardingLambda<'ast> {
    /// Recognizes `x -> f x` where `f` is not the parameter itself.
    pub fn of(expression: &'ast Expr) -> Option<Self> {
        let Expr::Function(lambda) = expression else {
            return None;
        };
        let FunctionParams::Variadic(parameter) = &lambda.params else {
            return None;
        };
        let call = UnarySymbolCall::of(&lambda.body)?;
        let parameter = parameter.text();
        (call.argument.symbol_name()? == parameter
            && call.function.symbol_name()? != parameter
            && UnarySymbolCall::has_function_name(call.function))
        .then_some(Self {
            function: call.function,
        })
    }
}

impl ForwardingLambda<'_> {
    /// Whether the function is bound where `lambda` is written: by the
    /// source above it or by a library, so that naming it there and calling
    /// it later reach the same function.
    pub fn is_bound_before(
        self,
        lambda: &Expr,
        analysis: &Analysis,
        source: &(impl SyntaxSource + ?Sized),
        registry: &ObjectRegistry,
    ) -> bool {
        let (Some(name), Some(position)) = (
            self.function.symbol_name(),
            source.position_for_syntax(lambda),
        ) else {
            return false;
        };
        let knowledge = registry.at(position);
        // The lambda's own scope defers its body, so a name bound further
        // down still resolves from inside it; here only a binding above counts.
        analysis
            .visible_source_binding_at(name, position, &knowledge)
            .is_some_and(|binding| binding.range.start <= position)
            || knowledge.get_record(&ObjectName::new(name)).is_some()
    }
}
