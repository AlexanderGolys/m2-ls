//! Binding enrichment: the second analysis pass.
//!
//! Once the first pass has bound every name, this pass reads the values bound
//! to them. Each assignment contributes the type of its value, the callable
//! it creates, the method installation it makes, and the ring generators its
//! ring declares; each lambda types its parameters from the installation
//! receiving its arguments. The pass follows generated fields from each
//! assignment, lambda, and call it visits.

use m2_syn::nodes::{BinaryOperator, Cell, Expr, ExprAssign, ExprBinary, ExprFunction, Symbol};
use m2_syn::visit::{self, Visit};

use super::first_pass::BindingFact;
use super::installation::{InstalledFunction, MethodDeclaration};
use super::ring::RingSemantics;
use super::*;
use crate::source::SyntaxSource;
use crate::syntax::{
    AssignmentOperator, AssignmentParts, AssignmentSyntax, AssignmentTarget, BoundSymbols,
    ClauseSyntax, LambdaSyntax,
};

impl Analysis {
    /// Traverses the cells starting at byte `start` or later to enrich
    /// callable and binding type facts.
    pub(super) fn enrich_types(
        &mut self,
        source: &(impl SyntaxSource + ?Sized),
        start: usize,
        knowledge_provider: &(impl PositionedTypeKnowledge + ?Sized),
    ) {
        source.syntax().visit_from(
            start,
            &mut TypeEnricher {
                analysis: self,
                source,
                knowledge_provider,
            },
        );
    }

    /// Types a lambda's parameters by the domains of the installations
    /// receiving its arguments: a parameter of a lambda that chained
    /// installations share may have the class any of them gives it.
    fn enrich_lambda(&mut self, lambda: &ExprFunction, source: &(impl SourceNavigation + ?Sized)) {
        let parameters = lambda.bound_symbols();
        let installed = self.argument_lambda_classes(lambda, source);
        let parameter_types = (!installed.is_empty()
            && installed
                .iter()
                .all(|classes| classes.len() == parameters.len()))
        .then(|| {
            (0..parameters.len())
                .map(|index| {
                    installed
                        .iter()
                        .map(|classes| classes[index].clone())
                        .reduce(|types, class| types | class)
                        .expect("a lambda with domains has one")
                })
                .collect::<Vec<_>>()
        });
        for (index, parameter) in parameters.into_iter().enumerate() {
            self.enrich_symbol(
                parameter,
                source,
                BindingEnrichment {
                    presentation_kind: SymbolKind::VARIABLE,
                    inferred_type: parameter_types.as_ref().map(|types| types[index].clone()),
                    object_id: None,
                    indexed_element_type: None,
                    parent_type: None,
                },
            );
        }
    }

    /// Records what one assignment binds: the value's type and callable,
    /// the method it installs, and the ring generators its ring declares.
    fn enrich_assignment(
        &mut self,
        assignment: &ExprAssign,
        source: &(impl SyntaxSource + ?Sized),
        scope_idx: usize,
        knowledge_provider: &(impl PositionedTypeKnowledge + ?Sized),
    ) {
        let Some(position) = source.position_for_syntax(assignment) else {
            return;
        };
        let parts = assignment.parts();
        let value = parts.value;
        let knowledge = knowledge_provider.at_position(position);
        let installation_id = self.record_method_installation(assignment, source, &knowledge);
        let declaration = MethodDeclaration::of(value);
        let inferred_type = match declaration {
            Some(declaration) => {
                InferredType::exact_from_id(declaration.runtime_class().object_name())
            }
            None => TypeChecker::new(self, knowledge_provider).infer_type(value, source, scope_idx),
        };
        let type_name = inferred_type.single();
        let parent_type = source
            .position_for_syntax(value)
            .and_then(|position| self.declared_type_parent(value, type_name, position, &knowledge));
        let presentation_kind = if matches!(value, Expr::Function(_))
            || declaration.is_some()
            || type_name
                .is_some_and(|type_name| knowledge.descends_from(type_name, CoreType::Function))
        {
            SymbolKind::FUNCTION
        } else if type_name.is_some_and(|type_name| {
            parts.target.bytes(source).is_some_and(|target| {
                TypeChecker::new(self, &knowledge).is_subtype(
                    type_name,
                    &CoreType::Type.object_name(),
                    source.position_for_byte(target.start),
                    &knowledge,
                )
            })
        }) {
            SymbolKind::CLASS
        } else {
            SymbolKind::VARIABLE
        };
        let assigned_symbol = match parts.target {
            AssignmentTarget::Symbol(symbol) => Some(symbol),
            _ => None,
        };
        let object_id = assigned_symbol
            .and_then(|_| self.callable_object_for_value(value, source, scope_idx, &knowledge));

        if !matches!(parts.target, AssignmentTarget::New(_))
            && matches!(
                parts.operator,
                AssignmentOperator::Local | AssignmentOperator::Global
            )
        {
            self.enrich_definitions(
                parts.target,
                source,
                BindingEnrichment {
                    presentation_kind,
                    inferred_type: Some(inferred_type.clone()),
                    object_id,
                    indexed_element_type: None,
                    parent_type,
                },
            );
        }

        if let Some(symbol) = assigned_symbol {
            self.enrich_alias_identity(symbol, value, source, &knowledge);
        }

        if let Some(symbol) = assigned_symbol {
            // Generators rebound to a quotient are registered at the ring's
            // own target range, so its state is resolved before they take
            // that key.
            let assigned = source
                .range_for_syntax(symbol)
                .and_then(|range| self.binding_state_assigned_at(range));
            let may_be_ring = RingSemantics::may_be_ring(&inferred_type, &knowledge);
            if may_be_ring {
                self.collect_ring_generator_bindings(symbol, value, scope_idx, source, &knowledge);
            }
            if let Some(assigned) = assigned {
                self.retain_known_value(assigned, value, may_be_ring, source, &knowledge);
            }
        }

        if parts.operator == AssignmentOperator::Global {
            if let AssignmentTarget::Operator(Expr::Binary(target)) = parts.target {
                let value_type = type_name
                    .cloned()
                    .unwrap_or_else(|| CoreType::Thing.object_name());
                self.register_indexed_assignment(target, value_type, source);
            }
        }

        self.record_assignment_fact(assignment, &parts, scope_idx, installation_id, source);
    }

    /// An alias names the same object, including types and packages from either origin.
    fn enrich_alias_identity(
        &mut self,
        target: &Symbol,
        value: &Expr,
        source: &(impl SourceNavigation + ?Sized),
        knowledge: &(impl TypeKnowledge + ?Sized),
    ) {
        let Some(name) = value
            .unparenthesized()
            .and_then(ExpressionSyntax::symbol_name)
        else {
            return;
        };
        let Some(position) = source.position_for_syntax(value) else {
            return;
        };
        let identity = self
            .visible_source_binding_at(name, position, knowledge)
            .map(|binding| {
                (
                    self.binding_object_id(binding),
                    binding.state.source_type.clone(),
                )
            })
            .or_else(|| {
                // An unbound `oo` or `o3` names an earlier output, no object.
                if OutputReference::parse(name).is_some() {
                    return None;
                }
                let object = knowledge.resolve_object(&ObjectName::new(name))?;
                let type_id = knowledge.type_id(&object);
                Some((object, type_id))
            });
        let Some((identity, type_id)) = identity else {
            return;
        };
        let Some(state) = source.range_for_syntax(target).and_then(|range| {
            self.registry
                .binding_states_by_range
                .get(&source_range_key(range))
                .copied()
        }) else {
            return;
        };
        if let Some(binding) = self
            .registry
            .bindings
            .get_mut(state.binding.0 as usize)
            .and_then(|binding| binding.states.get_mut(state.state))
        {
            binding.value_identity = Some(identity);
            binding.source_type = type_id;
        }
    }

    /// Records an assignment fact for later editor queries: installations,
    /// writes to indexed variables, and callables assigned through an
    /// operator expression.
    fn record_assignment_fact(
        &mut self,
        assignment: &ExprAssign,
        parts: &AssignmentParts<'_>,
        scope_idx: usize,
        installation_id: Option<MethodInstallationId>,
        source: &(impl SourceNavigation + ?Sized),
    ) {
        let kind = match (installation_id, parts.operator, parts.target) {
            (Some(id), _, _) => AssignmentFactKind::MethodInstallation(id),
            (
                None,
                AssignmentOperator::Global,
                AssignmentTarget::Operator(Expr::Binary(target)),
            ) if target.op.spelling() == <m2_syn::Token![_]>::SPELLING => {
                AssignmentFactKind::IndexedVariable
            }
            (None, AssignmentOperator::Global, AssignmentTarget::Operator(Expr::Binary(_))) => {
                AssignmentFactKind::ScopedCallable
            }
            _ => return,
        };
        let (Some(span), Some(target)) = (
            source.range_for_syntax(assignment),
            parts.target.bytes(source),
        ) else {
            return;
        };
        self.registry.assignment_facts.push(AssignmentFact {
            label: source.text()[target.clone()].trim_end().to_string(),
            span,
            target_span: source.range_for_bytes(target),
            value_span: source.range_for_syntax(parts.value),
            scope_idx,
            kind,
        });
    }

    /// Enriches the symbols an assignment target binds. A structured target
    /// binds parts of the value, so the value's type and callable do not
    /// apply to them.
    fn enrich_definitions(
        &mut self,
        target: AssignmentTarget<'_>,
        source: &(impl SourceNavigation + ?Sized),
        enrichment: BindingEnrichment,
    ) {
        let structured_target = !matches!(target, AssignmentTarget::Symbol(_));
        for symbol in target.bound_symbols() {
            let enrichment = if structured_target {
                BindingEnrichment {
                    inferred_type: None,
                    object_id: None,
                    ..enrichment.clone()
                }
            } else {
                enrichment.clone()
            };
            self.enrich_symbol(symbol, source, enrichment);
        }
    }

    /// A `newPackage` name string binds its global symbol to the new package.
    fn enrich_package_declaration(
        &mut self,
        call: &ExprBinary,
        source: &(impl SourceNavigation + ?Sized),
    ) {
        let Some(binding_state) = BindingFact::package_name_bytes(call, source).and_then(|name| {
            self.registry
                .binding_states_by_range
                .get(&source_range_key(source.range_for_bytes(name)))
                .copied()
        }) else {
            return;
        };
        self.enrich_binding_state(
            binding_state.binding,
            binding_state.state,
            BindingEnrichment {
                presentation_kind: SymbolKind::NAMESPACE,
                inferred_type: Some(InferredType::exact_from_id(CoreType::Package.object_name())),
                object_id: None,
                indexed_element_type: None,
                parent_type: None,
            },
        );
    }

    /// Records the names an `importFrom` or `exportFrom` call binds, with the
    /// package whose symbols they are bound to.
    fn record_symbol_import(
        &mut self,
        call: &ExprBinary,
        source: &(impl SourceNavigation + ?Sized),
    ) {
        let Some(import) = SymbolImport::of(call) else {
            return;
        };
        let Some(package) = import.package_name(source) else {
            return;
        };
        for name in import.names {
            let Some(content) = BindingFact::name_bytes(name, source) else {
                continue;
            };
            self.registry.imported_symbols.push(ImportedSymbol {
                name: ObjectName::new(&source.text()[content.clone()]),
                package: package.clone(),
                target: source.range_for_bytes(content),
            });
        }
    }

    /// Enriches the binding state a symbol writes.
    fn enrich_symbol(
        &mut self,
        symbol: &Symbol,
        source: &(impl SourceNavigation + ?Sized),
        enrichment: BindingEnrichment,
    ) {
        let Some(binding_state) = source.range_for_syntax(symbol).and_then(|range| {
            self.registry
                .binding_states_by_range
                .get(&source_range_key(range))
                .copied()
        }) else {
            return;
        };
        self.enrich_binding_state(binding_state.binding, binding_state.state, enrichment);
    }

    /// Type parent explicitly provided by the source declaration: a ring's
    /// parent from its construction, or the `of` clause of `new T of P`.
    /// Without an `of` clause the parent is not the class `T`: the builtin
    /// `new` leaves it `Nothing`, and a `new T from` method may pick any, as
    /// `Rod = new Enum from {...}` building `new Enum of EnumValue` does.
    fn declared_type_parent(
        &self,
        value: &Expr,
        type_name: Option<&ObjectName>,
        position: Position,
        knowledge: &(impl TypeKnowledge + ?Sized),
    ) -> Option<TypeId> {
        if let Some(parent) = ring::RingSemantics::value_parent(type_name, knowledge) {
            return TypeChecker::new(self, knowledge)
                .resolve_type_id_at(&parent, position, knowledge);
        }
        let Expr::New(new) = value else {
            return None;
        };
        let checker = TypeChecker::new(self, knowledge);
        type_name.filter(|type_name| {
            checker.is_subtype(
                type_name,
                &CoreType::Type.object_name(),
                position,
                knowledge,
            )
        })?;
        let parent = ObjectName::new(new.of_clause.as_ref()?.clause_value().symbol_name()?);
        checker.resolve_type_id_at(&parent, position, knowledge)
    }

    /// Callable identity attached to a source value, recognizing aliases and function declarations.
    fn callable_object_for_value(
        &mut self,
        value: &Expr,
        source: &(impl SourceNavigation + ?Sized),
        scope_idx: usize,
        knowledge: &(impl TypeKnowledge + ?Sized),
    ) -> Option<CallableObjectId> {
        let value = value.unparenthesized()?;
        if let Expr::Symbol(symbol) = value {
            return self.callable_object_for_symbol(symbol, source, scope_idx, knowledge);
        }
        let function = if let Some(declaration) = MethodDeclaration::of(value) {
            FunctionInfo {
                typical_value: declaration.typical_value(),
                installations: Vec::new(),
                dispatch: None,
                runtime_class: Some(declaration.runtime_class()),
                dispatch_keys: declaration.dispatch_keys(),
                indexed_callable: None,
                kind: LocalFunctionKind::Method(declaration.options()),
                declared_options: declaration.declared_options(),
                option_slot: declaration.option_slot(source),
            }
        } else if let Expr::Function(lambda) = value {
            FunctionInfo {
                typical_value: None,
                installations: Vec::new(),
                runtime_class: None,
                dispatch_keys: DispatchKeys::default(),
                indexed_callable: None,
                dispatch: Some(lambda.dispatch()),
                kind: LocalFunctionKind::Plain,
                declared_options: None,
                option_slot: None,
            }
        } else if let Some(InstalledFunction::OptionDeclaring { declaration, .. }) =
            InstalledFunction::of(value)
        {
            FunctionInfo {
                typical_value: None,
                installations: Vec::new(),
                runtime_class: None,
                dispatch_keys: DispatchKeys::default(),
                indexed_callable: None,
                dispatch: None,
                kind: LocalFunctionKind::Plain,
                declared_options: OptionDeclaration::declared_options(&declaration.left),
                option_slot: None,
            }
        } else {
            return None;
        };
        let id = CallableObjectId(self.registry.callable_objects.len());
        self.registry.callable_objects.push(function);
        Some(id)
    }

    /// Callable identity of a named value: the local binding's, or the
    /// catalog callable's, registered once per catalog object.
    fn callable_object_for_symbol(
        &mut self,
        symbol: &Symbol,
        source: &(impl SourceNavigation + ?Sized),
        scope_idx: usize,
        knowledge: &(impl TypeKnowledge + ?Sized),
    ) -> Option<CallableObjectId> {
        if let Some(binding) = source
            .position_for_syntax(symbol)
            .and_then(|position| self.get_binding_from_scope(symbol.text(), scope_idx, position))
        {
            if binding.scope_idx != 0
                || !knowledge.shadows_source(&binding.name, binding.state.span.start)
            {
                return binding.state.object_id;
            }
        }
        let indexed_id = knowledge.resolve_object(&ObjectName::new(symbol.text()))?;
        self.indexed_callable_object(indexed_id, knowledge)
    }

    /// Callable identity of the catalog callable `indexed_id`, registered
    /// once per catalog object: every name for `value` and every method the
    /// program installs on it, as `value EnumValue := …`, share it.
    pub fn indexed_callable_object(
        &mut self,
        indexed_id: ObjectId,
        knowledge: &(impl TypeKnowledge + ?Sized),
    ) -> Option<CallableObjectId> {
        if let Some(object_id) = self
            .registry
            .indexed_callable_objects
            .get(&indexed_id)
            .copied()
        {
            return Some(object_id);
        }
        let record = knowledge.object(&indexed_id)?;
        let callable = record.callable()?;
        let function = FunctionInfo {
            typical_value: callable
                .typical_value
                .as_ref()
                .and_then(|type_id| knowledge.type_name(type_id))
                .cloned(),
            installations: Vec::new(),
            dispatch: None,
            runtime_class: [
                CoreType::MethodFunctionSingle,
                CoreType::MethodFunctionBinary,
            ]
            .into_iter()
            .find(|ancestor| knowledge.descends_from(&record.class, *ancestor)),
            dispatch_keys: DispatchKeys::default(),
            indexed_callable: Some(record.name.clone()),
            kind: match callable.kind {
                CallableKind::MethodFunction => {
                    LocalFunctionKind::Method(Self::catalog_method_options(record, knowledge))
                }
                CallableKind::Function | CallableKind::Operator(_) => LocalFunctionKind::Plain,
            },
            declared_options: None,
            option_slot: None,
        };
        let object_id = CallableObjectId(self.registry.callable_objects.len());
        self.registry.callable_objects.push(function);
        self.registry
            .indexed_callable_objects
            .insert(indexed_id, object_id);
        Some(object_id)
    }
}

/// AST visitor recording types and installations after binding collection.
struct TypeEnricher<'analysis, 'source, 'knowledge, Source: ?Sized, Knowledge: ?Sized> {
    /// Semantic facts for the current document snapshot.
    analysis: &'analysis mut Analysis,
    /// Source navigation over the visited syntax revision.
    source: &'source Source,
    /// Object and type knowledge queried at each source position.
    knowledge_provider: &'knowledge Knowledge,
}

impl<'ast, Source, Knowledge> Visit<'ast> for TypeEnricher<'_, '_, '_, Source, Knowledge>
where
    Source: SyntaxSource + ?Sized,
    Knowledge: PositionedTypeKnowledge + ?Sized,
{
    fn visit_cell(&mut self, node: &'ast Cell) {
        if let Some(cell_start) = self.source.position_for_syntax(node) {
            let registry = &mut self.analysis.registry;
            registry.enrichment_marks.push(EnrichmentMark {
                cell_start,
                callables: registry.callable_objects.len(),
                installations: registry.installations.len(),
            });
        }
        visit::visit_cell(self, node);
    }

    fn visit_expr_assign(&mut self, node: &'ast ExprAssign) {
        let scope_idx = self
            .source
            .position_for_syntax(node)
            .and_then(|position| self.analysis.find_scope_at(position))
            .unwrap_or(0);
        self.analysis
            .enrich_assignment(node, self.source, scope_idx, self.knowledge_provider);
        visit::visit_expr_assign(self, node);
    }

    fn visit_expr_function(&mut self, node: &'ast ExprFunction) {
        self.analysis.enrich_lambda(node, self.source);
        visit::visit_expr_function(self, node);
    }

    fn visit_expr_binary(&mut self, call: &'ast ExprBinary) {
        if matches!(call.op, BinaryOperator::Space(_)) {
            if let Some(position) = self.source.position_for_syntax(call) {
                let knowledge = self.knowledge_provider.at_position(position);
                let _ = self
                    .analysis
                    .record_install_method_call(call, self.source, &knowledge);
                self.analysis.enrich_package_declaration(call, self.source);
                self.analysis.record_symbol_import(call, self.source);
                self.analysis
                    .bind_anonymous_ring_generators(call, self.source, &knowledge);
                self.analysis
                    .rebind_ring_generators_on_use(call, self.source);
            }
        }
        visit::visit_expr_binary(self, call);
    }
}
