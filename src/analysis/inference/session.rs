//! Positioned inference sessions with borrowed expression identity and scope-aware caching.

use std::cell::{OnceCell, Ref, RefCell};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::ptr;

use m2_syn::visit::{self, Visit};
use m2_syn::{nodes::*, Spanned};
use tower_lsp::lsp_types::Position;

use crate::analysis::{
    CallStaticFacts, CellOutput, Evaluator, KnownValue, Operator, OutputHistory, OutputKnowledge,
    OutputReference, TypeChecker,
};
use crate::node_metadata::SyntaxSnapshot;
use crate::object_registry::{ObjectKnowledge, ObjectName, OperatorForm};
use crate::source::SourceNavigation;
use crate::typesystem::{
    CoreType, InferredType, LiteralOption, PositionedTypeKnowledge, SubtypeEvidence, Type,
    TypeKnowledge,
};

use super::syntax::{InfixSyntax, MethodConstructor};
use super::{InferType, InferenceContext};
use crate::analysis::ring::values::RingValues;
use crate::analysis::SourceRangeKey;
use crate::syntax::{CursorSyntax, ExpressionSyntax};

/// Borrowed identity of one generated expression, independent of source-span equality.
#[derive(Debug, Clone, Copy)]
struct ExpressionIdentity<'ast>(&'ast Expr);
impl PartialEq for ExpressionIdentity<'_> {
    fn eq(&self, other: &Self) -> bool {
        ptr::eq(self.0, other.0)
    }
}
impl Eq for ExpressionIdentity<'_> {}
impl Hash for ExpressionIdentity<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        ptr::from_ref(self.0).hash(state);
    }
}

/// One immutable syntax revision and knowledge view with a transient inference cache.
pub struct InferenceSession<'ast, 'request, S: ?Sized, K: ?Sized> {
    /// Semantic analysis and external knowledge used by all queries in this session.
    checker: &'request TypeChecker<'request, 'request, K>,
    /// Original document text and the revision's cell-offset mapping.
    source: &'request S,
    /// Retained cells supplying output-history values and AST ownership.
    snapshot: &'ast SyntaxSnapshot,
    /// Typed expression locations for retained binding values and symbolic selectors.
    expressions: OnceCell<HashMap<SourceRangeKey, &'ast Expr>>,
    /// Results for exact AST allocations in their requested lexical scopes.
    cache: RefCell<HashMap<(ExpressionIdentity<'ast>, usize), InferredType>>,
    /// Values of exact AST allocations, absent ones included.
    values: RefCell<HashMap<ExpressionIdentity<'ast>, Option<KnownValue>>>,
    /// Outputs of the leading inputs, grown as output references need them.
    outputs: RefCell<OutputHistory>,
}

impl<'ast, 'request, S, K> InferenceSession<'ast, 'request, S, K>
where
    S: SourceNavigation + ?Sized,
    K: PositionedTypeKnowledge + ?Sized,
{
    /// Starts a cache whose borrowed keys cannot outlive this syntax revision.
    pub fn new(
        checker: &'request TypeChecker<'request, 'request, K>,
        source: &'request S,
        snapshot: &'ast SyntaxSnapshot,
    ) -> Self {
        Self {
            checker,
            source,
            snapshot,
            expressions: OnceCell::new(),
            cache: RefCell::new(HashMap::new()),
            values: RefCell::new(HashMap::new()),
            outputs: RefCell::new(OutputHistory::new(InferredType::exact_from_id(
                CoreType::Symbol.object_name(),
            ))),
        }
    }

    /// Ring-value queries share this session's typed operands and inference cache.
    pub fn ring_values(
        &self,
        scope: usize,
    ) -> RingValues<'ast, '_, S, K, impl Fn(&'ast Expr, usize) -> InferredType + '_> {
        RingValues::new(
            self.checker,
            self.source,
            self.snapshot,
            &self.expressions,
            scope,
            |expression, scope| self.infer(expression, scope),
        )
    }

    /// Compile-time evaluation sharing this session's types and values.
    pub fn evaluator(&self) -> Evaluator<'_, 'ast, 'request, S, K> {
        Evaluator::new(self)
    }

    /// The value of `expression` as `compute` finds it, computed once.
    pub fn remembered_value(
        &self,
        expression: &'ast Expr,
        compute: impl FnOnce() -> Option<KnownValue>,
    ) -> Option<KnownValue> {
        let key = ExpressionIdentity(expression);
        if let Some(value) = self.values.borrow().get(&key) {
            return value.clone();
        }
        let value = compute();
        self.values.borrow_mut().insert(key, value.clone());
        value
    }

    /// The analysis and knowledge every query of this session reads.
    pub fn checker(&self) -> &'request TypeChecker<'request, 'request, K> {
        self.checker
    }

    /// The source mapping typed syntax to text and coordinates.
    pub fn source(&self) -> &'request S {
        self.source
    }

    /// Binds expression rules to one lexical scope without creating another cache.
    pub fn context(&self, scope: usize) -> ExpressionContext<'_, 'ast, 'request, S, K> {
        ExpressionContext {
            session: self,
            scope,
        }
    }

    /// Lexical scope containing typed syntax, defaulting to the document scope.
    pub fn scope_at(&self, syntax: &dyn Spanned) -> usize {
        self.source
            .range_for_syntax(syntax)
            .and_then(|range| self.checker.find_scope_at(range.start))
            .unwrap_or(0)
    }

    /// The document's inputs with their extents: the cells holding code, which
    /// Macaulay2 numbers `i1`, `i2`, … whether a newline or a `;` ends them.
    fn inputs(&self) -> impl Iterator<Item = (Range<usize>, &'ast Cell)> + '_ {
        self.snapshot
            .cells()
            .iter()
            .filter_map(|cell| Some((cell.document_range(), cell.syntax()?)))
    }

    /// The output history covering at least the first `inputs` inputs.
    fn outputs_before(&self, inputs: usize) -> Ref<'_, OutputHistory> {
        let known = self.outputs.borrow().inputs();
        for (_, cell) in self.inputs().take(inputs).skip(known) {
            let output = self.cell_output(cell);
            self.outputs.borrow_mut().push(output);
        }
        self.outputs.borrow()
    }

    /// What the output variable `symbol` holds where it is read. A function
    /// body reads it when called, after outputs no document order fixes.
    pub fn output(&self, symbol: &'ast Symbol, reference: OutputReference) -> OutputKnowledge {
        let Some(bytes) = self.source.syntax_bytes(symbol) else {
            return OutputKnowledge::unknown();
        };
        let (input, cell) = self
            .inputs()
            .enumerate()
            .find_map(|(input, (range, cell))| {
                range.contains(&bytes.start).then_some((input, cell))
            })
            .expect("a document symbol lies in an input");
        let in_function = CursorSyntax::at([cell], bytes.start, self.source)
            .expressions
            .iter()
            .any(|expression| matches!(expression, Expr::Function(_)));
        if in_function {
            return OutputKnowledge::unknown();
        }
        self.outputs_before(input).reference(reference, input)
    }

    /// What `cell` leaves for the output variables, inferred and evaluated
    /// against the outputs of the inputs before it.
    fn cell_output(&self, cell: &'ast Cell) -> CellOutput {
        let position = self
            .source
            .range_for_syntax(&cell.elems)
            .expect("a document input has a source range")
            .start;
        let scope = self.checker.find_scope_at(position).unwrap_or(0);
        let value = cell.elems.infer(&self.context(scope));
        let knowledge = self.checker.knowledge_at(position);
        let nothing = CoreType::Nothing.object_name();
        let may_be_null = value.possibility_by(&nothing, |candidate, bound| {
            self.checker
                .subtype_evidence(candidate, bound, position, &knowledge)
        }) != SubtypeEvidence::Disproven;
        let classes = value.without_leaf(&nothing);
        let value = match &cell.elems {
            Elements::Single(expression) => self.evaluator().value(expression),
            Elements::Pack(_) => None,
        };
        CellOutput::new(
            (classes != InferredType::diverges()).then(|| OutputKnowledge::new(classes, value)),
            may_be_null,
        )
    }

    /// Infers an expression, distinguishing identical spans and different lexical scopes.
    pub fn infer(&self, expression: &'ast Expr, scope: usize) -> InferredType {
        let key = (ExpressionIdentity(expression), scope);
        if let Some(result) = self.cache.borrow().get(&key) {
            return result.clone();
        }
        let result = expression.infer(&self.context(scope));
        self.cache.borrow_mut().insert(key, result.clone());
        result
    }
}

/// Context inherited by typed operands while inferring one expression.
pub struct ExpressionContext<'session, 'ast, 'request, S: ?Sized, K: ?Sized> {
    /// Session whose cache and knowledge are shared by recursive operands.
    session: &'session InferenceSession<'ast, 'request, S, K>,
    /// Lexical scope requested by the caller; part of the memoization key.
    scope: usize,
}

impl<'ast, S, K> ExpressionContext<'_, 'ast, '_, S, K>
where
    S: SourceNavigation + ?Sized,
    K: PositionedTypeKnowledge + ?Sized,
{
    /// Source position of a typed construct in this revision, absent for foreign syntax.
    pub fn position(&self, syntax: &dyn Spanned) -> Option<Position> {
        Some(self.session.source.range_for_syntax(syntax)?.start)
    }

    /// The original spelling of a typed expression, retaining string delimiters.
    pub fn text(&self, syntax: &dyn Spanned) -> Option<&str> {
        self.session
            .source
            .text()
            .get(self.session.source.syntax_bytes(syntax)?)
    }

    /// Argument types and literal option values, preserving empty positional slots.
    pub fn call_facts(
        &self,
        argument: &'ast Expr,
        callable: Option<&str>,
        knowledge: &(impl TypeKnowledge + ?Sized),
    ) -> CallStaticFacts {
        let argument = argument.unparenthesized().unwrap_or(argument);
        let argument_owner = argument;
        let receives_sequence = callable.is_some_and(|name| {
            self.position(argument).is_some_and(|position| {
                self.session
                    .checker
                    .callable_receives_sequence(name, self.scope, position, knowledge)
            })
        });
        let arguments = if receives_sequence {
            vec![Some(argument)]
        } else {
            argument.arguments()
        };
        let mut facts = CallStaticFacts::default();
        for argument in arguments {
            if let Some(Expr::Option(option)) = argument {
                if let (Some(key), Some(value)) = (
                    option.key.symbol_name(),
                    self.literal_option_value(&option.value),
                ) {
                    facts.literal_options.push(LiteralOption {
                        option: ObjectName::new(key),
                        value: ObjectName::new(value),
                    });
                    continue;
                }
            }
            facts.argument_types.push(argument.map_or_else(
                || self.exact(argument_owner, CoreType::Nothing),
                |value| self.expression(value),
            ));
            facts
                .named_types
                .push(argument.and_then(|value| self.named_type(value, knowledge)));
        }
        facts
    }

    /// The type `expression` names, exactly, when it is a type's name: `RR`
    /// names `RR`, while its class is `InexactFieldFamily`.
    fn named_type(
        &self,
        expression: &'ast Expr,
        knowledge: &(impl TypeKnowledge + ?Sized),
    ) -> Option<InferredType> {
        let name = ObjectName::new(expression.symbol_name()?);
        self.session
            .checker
            .resolve_type_at(&name, self.position(expression)?, knowledge)
            .map(InferredType::exact_type)
    }

    /// Original literal spelling accepted by the option dispatch table.
    pub fn literal_option_value(&self, expression: &Expr) -> Option<&str> {
        match expression {
            Expr::Symbol(_) | Expr::Literal(_) => self.text(expression),
            _ => None,
        }
    }

    /// The classes the output variable `symbol` holds where it is read.
    pub fn output_type(&self, symbol: &'ast Symbol, reference: OutputReference) -> InferredType {
        let Some(position) = self.position(symbol) else {
            return InferredType::unknown();
        };
        let knowledge = self.session.checker.knowledge_at(position);
        let held = self.session.output(symbol, reference).classes;
        held.resolved_by(|name| {
            self.session
                .checker
                .resolve_type_at(name, position, &knowledge)
        })
    }

    /// Infers application with an explicitly selected argument, including precedence lowering.
    pub fn application_argument(
        &self,
        application: &'ast ExprBinary,
        argument: &'ast Expr,
    ) -> InferredType {
        if let Some(result) = self.trailing_operator(application, argument) {
            return result;
        }
        let Some(position) = self.position(application) else {
            return InferredType::unknown();
        };
        let checker = self.session.checker;
        let knowledge = checker.knowledge_at(position);
        let callable = &application.left;
        let name = callable.symbol_name();
        let facts = self.call_facts(argument, name, &knowledge);
        let Some(callable_position) = self.position(callable.as_ref()) else {
            return InferredType::unknown();
        };
        if let Some(name) = name {
            if let Some(function) =
                checker.local_function_at(name, self.scope, callable_position, &knowledge)
            {
                return checker
                    .resolve_local_call_return_type(
                        function,
                        &function.dispatch_keys.lookup_types(&facts),
                        callable_position,
                        &knowledge,
                    )
                    .unwrap_or_else(InferredType::unknown);
            }
            if name == "error"
                && checker
                    .visible_source_binding_from_scope(
                        name,
                        self.scope,
                        callable_position,
                        &knowledge,
                    )
                    .is_none()
                && knowledge.get_record(&ObjectName::new(name)).is_some()
            {
                return InferredType::diverges();
            }
        }
        let head = self.expression(callable);
        if head
            .single()
            .is_some_and(|class| knowledge.descends_from(class, CoreType::Function))
        {
            return name
                .and_then(|name| {
                    let documented = checker.resolve_external_call_return_type(
                        &ObjectName::new(name),
                        &facts.argument_types,
                        &facts.literal_options,
                        position,
                        &knowledge,
                    )?;
                    // The program's own installations may return what they
                    // declare instead of the documented type.
                    Some(
                        checker
                            .overriding_codomains(name, facts.argument_types.len())
                            .fold(documented, |result, codomain| {
                                result | InferredType::upward_from_id(codomain.clone())
                            }),
                    )
                })
                .unwrap_or_else(InferredType::unknown);
        }
        if let (Some(name), Some(class)) = (name, head.single()) {
            let constructs_instance = [CoreType::SelfInitializingType, CoreType::WrapperType]
                .into_iter()
                .any(|role| checker.is_subtype(class, &role.object_name(), position, &knowledge));
            let constructs_list = checker.is_subtype(
                class,
                &CoreType::HeaderType.object_name(),
                position,
                &knowledge,
            ) && self.expression(argument).single().is_some_and(
                |argument_class| {
                    [CoreType::List, CoreType::Sequence]
                        .into_iter()
                        .any(|role| {
                            checker.is_subtype(
                                argument_class,
                                &role.object_name(),
                                position,
                                &knowledge,
                            )
                        })
                },
            );
            if constructs_instance || constructs_list {
                return self.named_class(callable.as_ref(), name);
            }
        }
        checker.dispatch_codomain(
            &knowledge,
            &Operator {
                token: ObjectName::new(
                    crate::macaulay2::Macaulay2Conventions::APPLICATION_OPERATOR,
                ),
                form: OperatorForm::Binary,
            },
            &[head, self.expression(argument)],
            &facts.literal_options,
            position,
        )
    }

    /// Applies delimited arguments before a trailing infix operator without reparsing source.
    pub fn trailing_operator(
        &self,
        application: &'ast ExprBinary,
        argument: &'ast Expr,
    ) -> Option<InferredType> {
        let binary = argument.infix_operands()?;
        let left = binary.left;
        let applied = if matches!(
            left,
            Expr::Array(_) | Expr::List(_) | Expr::Sequence(_) | Expr::AngleBar(_) | Expr::Paren(_)
        ) {
            self.application_argument(application, left)
        } else {
            self.trailing_operator(application, left)?
        };
        let position = self.position(argument)?;
        let knowledge = self.session.checker.knowledge_at(position);
        Some(self.session.checker.dispatch_codomain(
            &knowledge,
            &Operator {
                token: ObjectName::new(binary.operator),
                form: OperatorForm::Binary,
            },
            &[applied, self.expression(binary.right)],
            &[],
            position,
        ))
    }
}

impl<'ast, S, K> InferenceContext<'ast> for ExpressionContext<'_, 'ast, '_, S, K>
where
    S: SourceNavigation + ?Sized,
    K: PositionedTypeKnowledge + ?Sized,
{
    fn expression(&self, expression: &'ast Expr) -> InferredType {
        self.session.infer(expression, self.scope)
    }
    fn exact(&self, syntax: &dyn Spanned, class: CoreType) -> InferredType {
        self.named_class(syntax, class.object_name().name())
    }
    fn named_class(&self, syntax: &dyn Spanned, name: &str) -> InferredType {
        let Some(position) = self.position(syntax) else {
            return InferredType::unknown();
        };
        let knowledge = self.session.checker.knowledge_at(position);
        let name = ObjectName::new(name);
        self.session
            .checker
            .resolve_type_at(&name, position, &knowledge)
            .map(InferredType::exact_type)
            .unwrap_or_else(|| InferredType::exact_from_id(name))
    }
    fn symbol(&self, symbol: &'ast Symbol) -> InferredType {
        let Some(position) = self.position(symbol) else {
            return InferredType::unknown();
        };
        let checker = self.session.checker;
        let knowledge = checker.knowledge_at(position);
        let name = symbol.text();
        if let Some(binding) =
            checker.visible_source_binding_from_scope(name, self.scope, position, &knowledge)
        {
            return binding
                .state
                .inferred_type
                .clone()
                .unwrap_or_else(InferredType::unknown);
        }
        if let Some(reference) = OutputReference::parse(name) {
            return self.output_type(symbol, reference);
        }
        // A record's class is the object's runtime class, an exact point. No
        // object's class is `Thing` itself, so a record classed `Thing` is one
        // whose class is unknown, such as a global another file assigns
        // `join(…)`: it is some `Thing`, never exactly `Thing`.
        knowledge.get_record(&ObjectName::new(name)).map_or_else(
            || self.exact(symbol, CoreType::Symbol),
            |record| {
                if record.class == CoreType::Thing.object_name() {
                    return InferredType::unknown();
                }
                record
                    .class_id
                    .clone()
                    .and_then(|class| {
                        Type::from_id(
                            record.class.clone(),
                            class,
                            &checker.object_relations(&knowledge),
                        )
                    })
                    .map(InferredType::exact_type)
                    .unwrap_or_else(|| InferredType::exact_from_id(record.class.clone()))
            },
        )
    }
    fn application(&self, application: &'ast ExprBinary) -> InferredType {
        if let Some(class) = application.method_class() {
            return self.exact(application, class);
        }
        self.application_argument(application, &application.right)
    }
    fn field(&self, field: &'ast ExprField) -> InferredType {
        let Some(position) = self.position(field) else {
            return InferredType::unknown();
        };
        let checker = self.session.checker;
        let knowledge = checker.knowledge_at(position);
        let operator = match field.op {
            FieldOperator::Dot(_) => ".",
            FieldOperator::OptionalDot(_) => ".?",
        };
        checker.dispatch_codomain(
            &knowledge,
            &Operator {
                token: ObjectName::new(operator),
                form: OperatorForm::Binary,
            },
            &[
                self.expression(&field.base),
                self.exact(&field.member, CoreType::Symbol),
            ],
            &[],
            position,
        )
    }
    fn binary(
        &self,
        syntax: &dyn Spanned,
        operator: &str,
        left: &'ast Expr,
        right: &'ast Expr,
    ) -> InferredType {
        let Some(position) = self.position(syntax) else {
            return InferredType::unknown();
        };
        let checker = self.session.checker;
        let knowledge = checker.knowledge_at(position);
        if let Some(result) = self
            .session
            .ring_values(self.scope)
            .operator(operator, left, right)
        {
            return result;
        }
        let operator = Operator {
            token: ObjectName::new(operator),
            form: OperatorForm::Binary,
        };
        let arguments = [self.expression(left), self.expression(right)];
        if operator.is_comparison() {
            checker
                .resolved_dispatch_codomain(&knowledge, &operator, &arguments, &[], position)
                .unwrap_or_else(|| self.exact(syntax, CoreType::Boolean))
        } else {
            checker.dispatch_codomain(&knowledge, &operator, &arguments, &[], position)
        }
    }
    fn unary(
        &self,
        syntax: &dyn Spanned,
        operator: &str,
        operand: &'ast Expr,
        form: OperatorForm,
    ) -> InferredType {
        let Some(position) = self.position(syntax) else {
            return InferredType::unknown();
        };
        let checker = self.session.checker;
        let knowledge = checker.knowledge_at(position);
        checker.dispatch_codomain(
            &knowledge,
            &Operator {
                token: ObjectName::new(operator),
                form,
            },
            &[self.expression(operand)],
            &[],
            position,
        )
    }
    fn join(&self, syntax: &dyn Spanned, left: InferredType, right: InferredType) -> InferredType {
        let Some(position) = self.position(syntax) else {
            return InferredType::unknown();
        };
        let knowledge = self.session.checker.knowledge_at(position);
        self.session
            .checker
            .join_types(left, right, position, &knowledge)
    }
}

/// The inferred types of every expression of visited syntax, each after the
/// operands it depends on.
pub struct ExpressionTypes<'ast, 'request, 'query, S: ?Sized, K: ?Sized> {
    /// The shared typed cache and positioned semantic context.
    session: &'query InferenceSession<'ast, 'request, S, K>,
    /// Expressions with their inferred types, in postorder.
    found: Vec<(&'ast Expr, InferredType)>,
}

impl<'ast, 'request, 'query, S, K> ExpressionTypes<'ast, 'request, 'query, S, K>
where
    S: SourceNavigation + ?Sized,
    K: PositionedTypeKnowledge + ?Sized,
{
    /// The types of the expressions of every cell of `snapshot`, in postorder.
    pub fn collect(
        session: &'query InferenceSession<'ast, 'request, S, K>,
        snapshot: &'ast SyntaxSnapshot,
    ) -> Vec<(&'ast Expr, InferredType)> {
        let mut visitor = Self {
            session,
            found: Vec::new(),
        };
        snapshot.visit(&mut visitor);
        visitor.found
    }
}

impl<'ast, S, K> Visit<'ast> for ExpressionTypes<'ast, '_, '_, S, K>
where
    S: SourceNavigation + ?Sized,
    K: PositionedTypeKnowledge + ?Sized,
{
    fn visit_expr(&mut self, expression: &'ast Expr) {
        visit::visit_expr(self, expression);
        match expression {
            // Their values never reach the expression around them.
            Expr::Catch(_) | Expr::Throw(_) | Expr::Trap(_) => return,
            // A computed class has no static instance type.
            Expr::New(new) if new.class.symbol_name().is_none() => return,
            _ => {}
        }
        let inferred = self
            .session
            .infer(expression, self.session.scope_at(expression));
        self.found.push((expression, inferred));
    }
}

#[cfg(test)]
mod tests {
    //! Cache correctness when one borrowed expression is queried in distinct scopes.

    use super::*;
    use crate::document::DocumentSnapshot;
    use crate::object_registry::ObjectRegistry;
    use crate::source::SyntaxSource;
    use m2_syn::visit::Visit;

    /// Finds a variadic lambda's typed body without using navigation casts.
    #[derive(Default)]
    struct LambdaBody<'ast> {
        /// Borrowed generated body collected by the visitor.
        expression: Option<&'ast Expr>,
    }
    impl<'ast> Visit<'ast> for LambdaBody<'ast> {
        fn visit_expr_function(&mut self, lambda: &'ast ExprFunction) {
            self.expression = Some(&lambda.body);
        }
    }

    /// A cache entry in the document scope cannot supply the result for the same
    /// AST allocation under a lambda parameter that shadows the document binding.
    #[test]
    fn expression_cache_distinguishes_requested_lexical_scopes() {
        let registry = ObjectRegistry::default();
        let document = DocumentSnapshot::from_text(
            "value = \"outer\"\nreader = value -> value\n".into(),
            &registry,
        )
        .unwrap();
        let syntax = document.syntax();
        let mut body = LambdaBody::default();
        syntax.visit(&mut body);
        let expression = body.expression.unwrap();
        let checker = TypeChecker::new(document.analysis(), &registry);
        let session = InferenceSession::new(&checker, &document, syntax);
        let scope = checker
            .find_scope_at(document.range_for_syntax(expression).unwrap().start)
            .unwrap();
        assert_ne!(scope, 0);
        assert_eq!(
            session.infer(expression, 0).single().map(ObjectName::name),
            Some("String")
        );
        assert_eq!(session.infer(expression, scope), InferredType::unknown());
        assert_eq!(
            session.infer(expression, 0).single().map(ObjectName::name),
            Some("String")
        );
    }
}
