//! Analyzing a revision of a text from its first changed cell.
//!
//! Top-level code runs in source order, so the cells before an edit read the
//! same text as before and their analysis stands: a revision keeps every
//! scope, binding state, installation, callable, and token of those cells
//! and runs the passes over the edited cell and the cells after it only.
//! Typing in the last line of
//!
//! ```m2
//! R = QQ[x, y]
//! f = method()
//! f ZZ := n -> n + 1
//! f 3
//! ```
//!
//! analyzes `f 3` alone, against the ring, method and installation the first
//! three lines made.
//!
//! What the earlier cells learned from later ones — a function body reads a
//! global at call time, after any line of the file — is kept as it was until
//! the document is analyzed whole again, as on save.

use super::*;

impl Analysis {
    /// The analysis of `syntax`, a revision whose first `unchanged` bytes
    /// hold the same cells as the text this analysis is of: the analysis of
    /// those cells kept, and of the cells after them run again against
    /// `knowledge`.
    pub fn revised(
        &self,
        unchanged: usize,
        syntax: &SyntaxSnapshot,
        source: &(impl SourceNavigation + ?Sized),
        knowledge: &(impl PositionedTypeKnowledge + ?Sized),
    ) -> Self {
        let end = source.position_for_byte(unchanged);
        Self {
            registry: self.prefix(end, unchanged),
        }
        .analyzed_from(unchanged, syntax, source, knowledge)
    }

    /// What the cells before `end`, at byte `end_byte`, made: everything
    /// written there, with what later cells added to it removed. Bindings
    /// keep their order and are numbered again without those that only
    /// later cells bind.
    fn prefix(&self, end: Position, end_byte: usize) -> SemanticRegistry {
        let registry = &self.registry;
        let before = |range: &TextRange| range.start < end;
        let key_before = |key: &SourceRangeKey| Position::new(key[0], key[1]) < end;
        let mark = registry
            .enrichment_marks
            .iter()
            .find(|mark| mark.cell_start >= end)
            .copied()
            .unwrap_or(EnrichmentMark {
                cell_start: end,
                callables: registry.callable_objects.len(),
                installations: registry.installations.len(),
            });
        let earlier_installations = |function: &FunctionInfo| FunctionInfo {
            installations: function
                .installations
                .iter()
                .copied()
                .filter(|id| id.0 < mark.installations)
                .collect(),
            ..function.clone()
        };

        let mut bindings = Vec::new();
        let mut renumbered = HashMap::new();
        for binding in &registry.bindings {
            let id = BindingId(bindings.len() as u32);
            let states = binding
                .states
                .iter()
                .enumerate()
                .filter(|(_, state)| before(&state.span))
                .enumerate()
                .map(|(state, (old_state, info))| {
                    renumbered.insert(
                        (binding.binding_id, old_state),
                        BindingStateId { binding: id, state },
                    );
                    info.clone()
                })
                .collect::<Vec<_>>();
            if !states.is_empty() {
                bindings.push(BindingInfo {
                    binding_id: id,
                    name: binding.name.clone(),
                    role: binding.role,
                    potential_export: binding.potential_export,
                    range: binding.range,
                    scope_idx: binding.scope_idx,
                    states,
                    introduced_by_assignment: binding.introduced_by_assignment,
                });
            }
        }
        let mut bindings_by_name = HashMap::<ObjectName, Vec<BindingId>>::new();
        for binding in &bindings {
            bindings_by_name
                .entry(binding.name.clone())
                .or_default()
                .push(binding.binding_id);
        }
        // Filtered rather than rebuilt: where two states share a range, the
        // later write decided which one the range names.
        let binding_states_by_range = registry
            .binding_states_by_range
            .iter()
            .filter_map(|(key, state)| {
                Some((*key, *renumbered.get(&(state.binding, state.state))?))
            })
            .collect();

        let source_types = {
            let kept = bindings
                .iter()
                .flat_map(|binding| &binding.states)
                .filter_map(|state| state.source_type.as_ref())
                .collect::<HashSet<_>>();
            let objects = renumbered
                .keys()
                .map(|&(binding, state)| {
                    registry.bindings[binding.0 as usize].states[state]
                        .value_identity
                        .clone()
                        .unwrap_or_else(|| self.source_object_id(binding, state))
                })
                .collect::<HashSet<_>>();
            let mut facts = SourceTypeFacts {
                data: registry.source_types.data.clone(),
                namespace: registry.source_types.namespace,
                classes: registry.source_types.classes.clone(),
            };
            facts.data.retain(|type_id, _| kept.contains(type_id));
            facts.classes.retain(|object, _| objects.contains(object));
            facts
        };

        let mut prefix = SemanticRegistry {
            scopes: registry.scopes.truncated(end),
            bindings,
            bindings_by_name,
            binding_states_by_range,
            callable_objects: registry.callable_objects[..mark.callables]
                .iter()
                .map(earlier_installations)
                .collect(),
            indexed_callable_objects: registry.indexed_callable_objects.clone(),
            operator_functions: registry
                .operator_functions
                .iter()
                .map(|(operator, function)| (operator.clone(), earlier_installations(function)))
                .collect(),
            installations: registry.installations[..mark.installations].to_vec(),
            installations_by_argument_lambda: registry.installations_by_argument_lambda.clone(),
            argument_lambda_classes: registry.argument_lambda_classes.clone(),
            rewritten_names: HashSet::new(),
            assignment_facts: registry.assignment_facts.clone(),
            imported_symbols: registry.imported_symbols.clone(),
            pending_source_semantic_roles: Vec::new(),
            source_semantic_tokens: registry.source_semantic_tokens.clone(),
            source_types,
            ring_generators: registry.ring_generators.clone(),
            ring_generator_specs: registry.ring_generator_specs.clone(),
            enrichment_marks: registry.enrichment_marks.clone(),
        };
        prefix
            .indexed_callable_objects
            .retain(|_, id| id.0 < mark.callables);
        prefix
            .operator_functions
            .retain(|_, function| !function.installations.is_empty());
        prefix
            .installations_by_argument_lambda
            .retain(|lambda, _| key_before(lambda));
        prefix
            .argument_lambda_classes
            .retain(|lambda, _| key_before(lambda));
        prefix.assignment_facts.retain(|fact| before(&fact.span));
        prefix
            .imported_symbols
            .retain(|import| before(&import.target));
        prefix
            .source_semantic_tokens
            .retain(|token| token.span.bytes().start < end_byte);
        for declarations in prefix.ring_generators.values_mut() {
            declarations.retain(|declaration| before(&declaration.declared));
        }
        prefix
            .ring_generators
            .retain(|_, declarations| !declarations.is_empty());
        prefix.ring_generator_specs.retain(before);
        prefix.enrichment_marks.retain(|mark| mark.cell_start < end);
        prefix
    }
}
