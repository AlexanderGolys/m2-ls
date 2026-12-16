//! Completion and navigation features: definition, references, rename, and
//! workspace-symbol queries.

use std::collections::HashMap;

use m2_syn::nodes::{BinaryOperator, Expr, ExprBinary};
use m2_syn::visit::{self, Visit};
use tower_lsp::lsp_types::request::{
    GotoDeclarationResponse, GotoImplementationResponse, GotoTypeDefinitionResponse,
};
use tower_lsp::lsp_types::Range as TextRange;
use tower_lsp::lsp_types::*;

use crate::document::{DocumentSnapshot, SymbolAt, TargetSymbol};
use crate::library_index::LibrarySources;
use crate::macaulay2::Macaulay2Conventions;
use crate::object_registry::ObjectName;
use crate::package_documentation::{DocumentationMarkupKind, DocumentedSubject, TagRole};
use crate::package_index::{is_package_import_trigger, PackageLoadingOption, SourceResolver};
use crate::record_lsp::LspKnowledge;
use crate::source::{SourceNavigation, SyntaxSource};
use crate::string_literal::LiteralSource;
use crate::syntax::{BindingReferences, ExpressionSyntax};
use crate::typesystem::TypeKnowledge;
use crate::workspace_index::{
    ImplementationKind, WorkspaceDefinitionKnowledge, WorkspaceDocumentationKnowledge,
    WorkspaceImplementationKnowledge, WorkspaceSymbolKnowledge,
};

/// The in-file references of the symbol at `position` as LSP locations.
pub fn references_response(
    document: &DocumentSnapshot,
    uri: &Url,
    position: Position,
    include_declaration: bool,
) -> Vec<Location> {
    let ranges = if document.target_symbol_at(position).is_some() {
        collect_reference_ranges(document, position, include_declaration)
    } else {
        document
            .symbol_occurrence_at(position)
            .map(|(name, _)| unbound_reference_ranges(document, name))
            .unwrap_or_default()
    };
    ranges
        .into_iter()
        .map(|range| Location {
            uri: uri.clone(),
            range,
        })
        .collect()
}

/// Workspace declarations matching the query, with source locations and presentation kinds.
#[allow(deprecated)]
pub fn workspace_symbols_response(
    query: &str,
    workspace: &(impl WorkspaceSymbolKnowledge + ?Sized),
) -> Vec<SymbolInformation> {
    workspace
        .matching_symbols(query)
        .into_iter()
        .map(|symbol| SymbolInformation {
            name: symbol.name.to_string(),
            kind: symbol.kind,
            tags: None,
            deprecated: None,
            location: symbol.location,
            container_name: None,
        })
        .collect()
}

/// The declaration, definition, or type location requested by navigation.
#[derive(Debug, Clone, Copy)]
enum NavigationTarget {
    /// Navigates to the declaration that introduces the selected object.
    Declaration,
    /// Navigates to the source defining the selected object.
    Definition,
}

impl NavigationTarget {
    /// Source locations matching the requested object and navigation role.
    fn locations(
        self,
        index: &(impl WorkspaceDefinitionKnowledge + ?Sized),
        name: &str,
        exclude: &Url,
    ) -> Vec<Location> {
        match self {
            NavigationTarget::Declaration => index.declarations(name, exclude),
            NavigationTarget::Definition => index.definitions(name, exclude),
        }
    }
}

/// Declaration locations associated with the symbol or source reference at the cursor.
pub fn goto_declaration_response(
    document: &DocumentSnapshot,
    uri: &Url,
    position: Position,
    knowledge: &(impl LspKnowledge + ?Sized),
    workspace_index: &(impl WorkspaceDefinitionKnowledge + WorkspaceDocumentationKnowledge + ?Sized),
    library: &LibrarySources,
) -> Option<GotoDeclarationResponse> {
    goto_symbol_response(
        document,
        uri,
        position,
        knowledge,
        workspace_index,
        library,
        NavigationTarget::Declaration,
    )
}

/// Definition locations associated with the symbol or source reference at the cursor.
pub fn goto_definition_response(
    document: &DocumentSnapshot,
    uri: &Url,
    position: Position,
    knowledge: &(impl LspKnowledge + ?Sized),
    workspace_index: &(impl WorkspaceDefinitionKnowledge + WorkspaceDocumentationKnowledge + ?Sized),
    library: &LibrarySources,
) -> Option<GotoDefinitionResponse> {
    goto_symbol_response(
        document,
        uri,
        position,
        knowledge,
        workspace_index,
        library,
        NavigationTarget::Definition,
    )
}

/// Resolves the requested symbol-navigation role against local, workspace, and library facts.
fn goto_symbol_response(
    document: &DocumentSnapshot,
    uri: &Url,
    position: Position,
    knowledge: &(impl LspKnowledge + ?Sized),
    workspace_index: &(impl WorkspaceDefinitionKnowledge + WorkspaceDocumentationKnowledge + ?Sized),
    library: &LibrarySources,
    target: NavigationTarget,
) -> Option<GotoDefinitionResponse> {
    if let Some(item) = document.package_documentation().item_at(position) {
        return Some(GotoDefinitionResponse::Scalar(Location::new(
            uri.clone(),
            item.declaration,
        )));
    }
    // A page is what a documentation tag declares and defines; a tag no
    // known page documents navigates as the name it holds, if any.
    if let Some(mention) = document.documentation_tag_at(position) {
        let pages = tag_pages(
            &mention.subject,
            uri,
            position,
            knowledge,
            workspace_index,
            library,
        );
        if !pages.is_empty() {
            return locations_response(pages);
        }
    }
    let cursor = document.cursor_syntax(position);
    let mention = document.symbol_mention_at(position);

    if let NavigationTarget::Definition = target {
        if let Some(load) = document.file_load_at(position) {
            return load
                .resolve(uri, library.source_resolver().path())
                .file()
                .cloned()
                .map(|file| {
                    GotoDefinitionResponse::Scalar(Location::new(file, TextRange::default()))
                });
        }
        for expression in cursor.expressions.iter().rev() {
            if let Some(content) = expression.literal_content_bytes(document) {
                let is_package = document
                    .package_mentions()
                    .iter()
                    .any(|mention| mention.byte_span() == (content.start, content.end));
                if !is_package {
                    continue;
                }
                let package_name = document.text().get(content)?;
                if let Some(path) = library.source_resolver().resolve_package_file(package_name) {
                    if let Ok(uri) = Url::from_file_path(path) {
                        return Some(GotoDefinitionResponse::Scalar(Location {
                            uri,
                            range: TextRange::new(pos!(), pos!()),
                        }));
                    }
                }
            }
        }
    }

    let imported_definitions = |position| {
        let import = document.analysis().imported_symbol_at(position)?;
        let locations = library.locations(uri, Some(import.package.clone()), |sources| {
            sources.definitions(import.name.name(), uri)
        });
        locations_response(locations)
    };
    if let NavigationTarget::Definition = target {
        if let Some(response) = imported_definitions(position) {
            return Some(response);
        }
    }

    let node_text = if let Some(mention) = mention.as_ref() {
        mention.name(document.text())
    } else {
        cursor.symbol?.text()
    };

    let local_binding = match target {
        NavigationTarget::Declaration => document
            .binding_at_position(position)
            .or_else(|| document.future_assignment_binding_at(node_text, position)),
        NavigationTarget::Definition => document
            .source_binding_at(node_text, position)
            .or_else(|| document.future_assignment_binding_at(node_text, position)),
    };
    if let Some(binding) = local_binding {
        // An imported name is defined where its package's sources define it.
        if let NavigationTarget::Definition = target {
            if let Some(response) = imported_definitions(binding.range.start) {
                return Some(response);
            }
        }
        let ranges = match target {
            NavigationTarget::Declaration => vec![binding.range],
            NavigationTarget::Definition => binding
                .states
                .iter()
                .map(|state| state.span)
                .collect::<Vec<_>>(),
        };
        return locations_response(ranges.into_iter().map(|range| Location {
            uri: uri.clone(),
            range,
        }));
    }

    let workspace_locations = target.locations(workspace_index, node_text, uri);
    if !workspace_locations.is_empty() {
        return locations_response(workspace_locations);
    }

    let library_record = knowledge.get_record_with_package(&ObjectName::new(node_text));
    let record_package = library_record
        .as_ref()
        .map(|(package, _)| ObjectName::new(package));
    let library_locations = library.locations(uri, record_package.clone(), |sources| {
        target.locations(sources, node_text, uri)
    });
    if !library_locations.is_empty() {
        return locations_response(library_locations);
    }
    if matches!(target, NavigationTarget::Definition)
        && library_record
            .as_ref()
            .and_then(|(_, record)| record.callable())
            .is_some_and(|callable| callable.is_method_function())
    {
        // Core also creates method functions through setup calls rather than
        // assignments. Their installed methods still provide source definitions.
        let installations = library.method_installations(
            uri,
            record_package.clone().into_iter().collect(),
            node_text,
        );
        if !installations.is_empty() {
            return locations_response(installations);
        }
    }
    // Catalog locations may identify the first read of a symbol, including
    // a call on an assignment's right-hand side. Only source bindings and
    // method installations establish a definition target.
    if matches!(target, NavigationTarget::Definition) {
        if let Some(recorded) = library_record
            .as_ref()
            .and_then(|(_, record)| record.source_location())
        {
            let definitions = library.recorded_definitions(node_text, recorded);
            if !definitions.is_empty() {
                return locations_response(definitions);
            }
        }
        // Without Macaulay2 source to show, as for a compiled function, the
        // documentation page is what defines the name to its reader.
        if let Some(documentation) = library_record
            .as_ref()
            .and_then(|(_, record)| record.documentation_location())
            .and_then(|recorded| library.recorded_documentation(recorded))
        {
            return locations_response(vec![documentation]);
        }
    }
    // A library name is defined by its package, so it has a location only in
    // that package's `.m2` sources: none when they are not on disk, or when
    // they do not assign it, as for a builtin of the interpreter.
    if record_package.is_some() {
        return None;
    }
    match target {
        // A name nothing defines becomes a global symbol where Macaulay2 first
        // reads it, so that first occurrence declares it.
        NavigationTarget::Declaration => unbound_reference_ranges(document, node_text)
            .into_iter()
            .next()
            .map(|range| {
                GotoDefinitionResponse::Scalar(Location {
                    uri: uri.clone(),
                    range,
                })
            }),
        NavigationTarget::Definition => None,
    }
}

/// The keys of the pages documenting `subject`, the tag the document `uri`
/// writes at `position`: the pages of the workspace, or else those the sources
/// of the library package documenting it write, `Macaulay2Doc` for Core.
fn tag_pages(
    subject: &DocumentedSubject,
    uri: &Url,
    position: Position,
    knowledge: &(impl LspKnowledge + ?Sized),
    workspace_index: &(impl WorkspaceDocumentationKnowledge + ?Sized),
    library: &LibrarySources,
) -> Vec<Location> {
    let tag = subject.tag();
    let pages = workspace_index.tag_locations(&tag, uri, position, &[TagRole::Key]);
    if !pages.is_empty() {
        return pages;
    }
    let (qualifier, key) = tag.qualified();
    let package = qualifier.or_else(|| {
        let (package, _) = knowledge.get_record_with_package(subject.documented_name()?)?;
        Some(ObjectName::new(
            Macaulay2Conventions::documentation_package(&package),
        ))
    });
    library.locations(uri, package, |sources| {
        sources.tag_locations_in(None, key, &[TagRole::Key])
    })
}

/// Source locations of the runtime classes inferred for the selected value.
pub fn goto_type_definition_response(
    document: &DocumentSnapshot,
    uri: &Url,
    position: Position,
    knowledge: &(impl LspKnowledge + ?Sized),
    workspace_index: &(impl WorkspaceDefinitionKnowledge + ?Sized),
    library: &LibrarySources,
) -> Option<GotoTypeDefinitionResponse> {
    let symbol = document.reference_symbol_at(position)?;
    let inferred_type = document
        .binding_at_position(position)
        .and_then(|binding| binding.state.inferred_type.as_ref())
        .and_then(crate::typesystem::InferredType::single)
        .cloned()
        .or_else(|| {
            document.analysis().infer_expression_static_type(
                symbol.expression?,
                document,
                knowledge,
            )
        })?;
    if inferred_type.name() == "Thing" {
        return None;
    }

    if let Some(binding) = document.source_binding_at(inferred_type.name(), position) {
        if binding.state.source_type.is_some() {
            return locations_response([Location {
                uri: uri.clone(),
                range: binding.range,
            }]);
        }
    }

    let workspace_locations = workspace_index.type_definitions(inferred_type.name(), uri);
    if !workspace_locations.is_empty() {
        return locations_response(workspace_locations);
    }

    let (package, record) = knowledge.get_record_with_package(&inferred_type)?;
    record.type_info()?;
    locations_response(
        library.locations(uri, Some(ObjectName::new(&package)), |sources| {
            sources.type_definitions(inferred_type.name(), uri)
        }),
    )
}

/// Source implementations applicable to the selected callable or method.
pub fn goto_implementation_response(
    document: &DocumentSnapshot,
    position: Position,
    uri: &Url,
    knowledge: &(impl LspKnowledge + ?Sized),
    workspace_index: &(impl WorkspaceImplementationKnowledge + ?Sized),
    library: &LibrarySources,
) -> Option<GotoImplementationResponse> {
    let (name, _) = document.symbol_occurrence_at(position)?;
    let analysis = document.analysis();
    let binding = document
        .binding_at_position(position)
        .or_else(|| document.future_assignment_binding_at(name, position));
    let function = binding.and_then(|binding| analysis.function_for_binding(binding));
    let call_installations = function.and_then(|function| {
        let SymbolAt {
            expression: Some(callable),
            parent: Some(Expr::Binary(call)),
            ..
        } = document.reference_symbol_at(position)?
        else {
            return None;
        };
        if !matches!(call.op, BinaryOperator::Space(_))
            || !std::ptr::eq(call.left.as_ref(), callable)
            || document.installing_assignment_at(position).is_some()
        {
            return None;
        }
        Some(analysis.local_call_installations(
            function,
            call,
            document.position_for_syntax(callable)?,
            document,
            knowledge,
        ))
    });
    let pinned_installation = call_installations
        .as_ref()
        .filter(|installations| installations.len() == 1)
        .and_then(|installations| installations.first().copied());
    let local_binding = binding.is_some_and(|binding| binding.scope_idx != 0);
    let library_record = knowledge
        .get_record_with_package(&ObjectName::new(name))
        .filter(|_| !local_binding);
    let library_method = library_record
        .as_ref()
        .and_then(|(_, record)| record.callable())
        .is_some_and(|callable| callable.is_method_function());
    let record_package = library_record.map(|(package, _)| ObjectName::new(package));
    let indexed_method = binding.is_none() && library_method;
    let workspace_method_declared =
        !local_binding && workspace_index.has_method_declaration(name, uri);

    let named_method_ranges = analysis
        .assignment_facts()
        .iter()
        .filter_map(|assignment| {
            let crate::analysis::AssignmentFactKind::MethodInstallation(id) = assignment.kind
            else {
                return None;
            };
            let installation = analysis.method_installation(id)?;
            (assignment.scope_idx == 0
                && (installation.takes_effect()
                    || installation.is_workspace_candidate() && workspace_method_declared)
                && installation.method.head.name().name() == name)
                .then_some(assignment.target_span)
        })
        .collect::<Vec<_>>();
    let workspace_method_locations = if local_binding {
        Vec::new()
    } else {
        workspace_index.implementations(name, ImplementationKind::Method, uri)
    };
    let method_function = function.is_some_and(|function| function.is_method_function())
        || indexed_method
        || (binding.is_none()
            && (!named_method_ranges.is_empty() || !workspace_method_locations.is_empty()));

    let mut locations = if method_function {
        let ranges = function.map_or(named_method_ranges, |function| {
            analysis
                .assignment_facts()
                .iter()
                .filter_map(|assignment| {
                    let crate::analysis::AssignmentFactKind::MethodInstallation(id) =
                        assignment.kind
                    else {
                        return None;
                    };
                    let included = call_installations.as_ref().map_or_else(
                        || function.installations.contains(&id),
                        |installations| {
                            installations
                                .iter()
                                .any(|installation| installation.id == id)
                        },
                    );
                    included.then_some(assignment.target_span)
                })
                .collect()
        });
        let mut locations = ranges
            .into_iter()
            .map(|range| Location {
                uri: uri.clone(),
                range,
            })
            .collect::<Vec<_>>();
        if pinned_installation.is_none() && !local_binding {
            locations.extend(workspace_method_locations);
            // Any loaded package may install a library method.
            let installing_packages = if library_method {
                record_package
                    .into_iter()
                    .chain(knowledge.loaded_packages())
                    .collect()
            } else {
                Vec::new()
            };
            locations.extend(library.method_installations(uri, installing_packages, name));
        }
        locations
    } else {
        let lambda_ranges = document.lambda_value_ranges();
        let ranges = binding.map_or_else(Vec::new, |binding| {
            binding
                .states
                .iter()
                .filter(|state| {
                    state
                        .value_range
                        .is_some_and(|range| lambda_ranges.contains(&range))
                })
                .map(|state| state.span)
                .collect::<Vec<_>>()
        });
        let mut locations = ranges
            .into_iter()
            .map(|range| Location {
                uri: uri.clone(),
                range,
            })
            .collect::<Vec<_>>();
        if !local_binding {
            locations.extend(workspace_index.implementations(
                name,
                ImplementationKind::Lambda,
                uri,
            ));
            locations.extend(library.locations(uri, record_package, |sources| {
                sources.implementations(name, ImplementationKind::Lambda, uri)
            }));
        }
        locations
    };

    locations.sort_by(|left, right| {
        left.uri
            .as_str()
            .cmp(right.uri.as_str())
            .then_with(|| left.range.start.cmp(&right.range.start))
    });
    locations.dedup();
    locations_response(locations)
}

/// Links to resolved source files named by load expressions in this document.
pub fn document_links_response(
    document: &DocumentSnapshot,
    uri: &Url,
    sources: &SourceResolver,
) -> Vec<DocumentLink> {
    let mut links = document
        .symbol_mentions()
        .iter()
        .map(|mention| {
            document_link(
                mention.range(),
                uri,
                format!("Open `{}`", mention.name(document.text())),
            )
        })
        .collect::<Vec<_>>();

    document.syntax().visit(&mut PackageLinks {
        document,
        uri,
        links: &mut links,
    });
    links.extend(document.file_loads().iter().filter_map(|load| {
        let file = load.resolve(uri, sources.path()).file()?.clone();
        Some(DocumentLink {
            range: load.literal,
            tooltip: file
                .to_file_path()
                .ok()
                .map(|path| format!("Open `{}`", path.display())),
            target: Some(file),
            data: None,
        })
    }));
    links.sort_by_key(|link| (link.range.start, link.range.end));
    links.dedup_by_key(|link| link.range);
    links
}

/// Collects links for package-name literals in typed import and constructor calls.
struct PackageLinks<'a> {
    /// Document providing literal text and source coordinates.
    document: &'a DocumentSnapshot,
    /// URI used to resolve a link through the usual navigation request.
    uri: &'a Url,
    /// Links accumulated in source order.
    links: &'a mut Vec<DocumentLink>,
}

impl PackageLinks<'_> {
    /// Adds a link for a literal package name with known source coordinates.
    fn add(&mut self, literal: &Expr) {
        if let (Some(name), Some(range)) = (
            literal.literal_source(self.document),
            self.document.range_for_syntax(literal),
        ) {
            self.links.push(document_link(
                range,
                self.uri,
                format!("Open package `{name}`"),
            ));
        }
    }
}

impl<'ast> Visit<'ast> for PackageLinks<'_> {
    fn visit_expr_binary(&mut self, call: &'ast ExprBinary) {
        if !matches!(call.op, BinaryOperator::Space(_)) {
            return visit::visit_expr_binary(self, call);
        }
        if call
            .left
            .symbol_name()
            .is_some_and(is_package_import_trigger)
        {
            if let Some(literal) = call.right.arguments().into_iter().next().flatten() {
                self.add(literal);
            }
        }
        for option in PackageLoadingOption::ALL {
            for literal in option.typed_package_names(call, self.document) {
                self.add(literal);
            }
        }
        visit::visit_expr_binary(self, call);
    }
}

/// Builds a protocol document-link request for the supplied document URI.
pub fn document_link_request(link: &DocumentLink) -> Option<TextDocumentPositionParams> {
    serde_json::from_value(link.data.clone()?).ok()
}

/// Resolves document link against the source position and available object knowledge.
pub fn resolve_document_link(
    mut link: DocumentLink,
    response: GotoDefinitionResponse,
) -> DocumentLink {
    let location = match response {
        GotoDefinitionResponse::Scalar(location) => Some(location),
        GotoDefinitionResponse::Array(locations) => locations.into_iter().next(),
        GotoDefinitionResponse::Link(links) => links.into_iter().next().map(|link| Location {
            uri: link.target_uri,
            range: link.target_selection_range,
        }),
    };
    if let Some(location) = location {
        let mut target = location.uri;
        if location.range.start != pos!() {
            target.set_fragment(Some(&format!(
                "L{},{}",
                location.range.start.line + 1,
                location.range.start.character + 1
            )));
        }
        link.target = Some(target);
        link.data = None;
    }
    link
}

/// Protocol link covering the original source extent of a resolved file reference.
fn document_link(range: TextRange, uri: &Url, tooltip: String) -> DocumentLink {
    let request =
        TextDocumentPositionParams::new(TextDocumentIdentifier::new(uri.clone()), range.start);
    DocumentLink {
        range,
        target: None,
        tooltip: Some(tooltip),
        data: serde_json::to_value(request).ok(),
    }
}

/// Encodes resolved locations in the protocol's scalar-or-array navigation response.
fn locations_response(
    locations: impl IntoIterator<Item = Location>,
) -> Option<GotoDefinitionResponse> {
    let mut locations = locations.into_iter().collect::<Vec<_>>();
    match locations.len() {
        0 => None,
        1 => Some(GotoDefinitionResponse::Scalar(locations.remove(0))),
        _ => Some(GotoDefinitionResponse::Array(locations)),
    }
}

/// Every in-file range referring to the same binding as the symbol at
/// `position` (scope-aware: shadowed names in other scopes are excluded).
pub fn collect_reference_ranges(
    document: &DocumentSnapshot,
    position: Position,
    include_declaration: bool,
) -> Vec<TextRange> {
    let Some(target) = document.target_symbol_at(position) else {
        return Vec::new();
    };
    reference_ranges_resolved(target, document, include_declaration)
}

/// The reference-range collection step, given a pre-resolved target. Split out
/// of [`collect_reference_ranges`] so a caller that has already resolved the
/// target (e.g. document highlight, which also needs the declaration range) can
/// reuse it instead of resolving a second time.
pub fn reference_ranges_resolved(
    target: TargetSymbol<'_>,
    document: &DocumentSnapshot,
    include_declaration: bool,
) -> Vec<TextRange> {
    let target_name = target.name;
    let target_range = target.symbol.range;

    let mut references = Vec::new();
    for range in binding_reference_ranges(document, target_name) {
        if let Some(symbol) = document.source_symbol_at(target_name, range.start) {
            if symbol.range == target_range && (include_declaration || range != target_range) {
                references.push(range);
            }
        }
    }
    for mention in document.symbol_mentions() {
        if mention.name(document.text()) != target_name {
            continue;
        }
        let range = mention.range();
        if let Some(symbol) = document.mention_symbol(mention) {
            if symbol.range == target_range && (include_declaration || range != target_range) {
                references.push(range);
            }
        }
    }

    references.sort_by_key(|range| (range.start, range.end));
    references.dedup();
    references
}

/// The range of the name that would be renamed at `position`, or `None` if the
/// position is not on a renameable name: a documentation item, a package name
/// (whose rename the workspace decides, refusing library packages), or a user
/// symbol with a resolvable binding. Builtins are excluded, since renaming them
/// would silently break the calls they stand for.
pub fn prepare_rename_range(
    document: &DocumentSnapshot,
    position: Position,
    knowledge: &(impl TypeKnowledge + ?Sized),
) -> Option<TextRange> {
    if let Some(item) = document.package_documentation().item_at(position) {
        return item.occurrence_at(position);
    }
    if let Some((_, range)) = document.package_name_at(position, knowledge) {
        return Some(range);
    }
    let target = document.target_symbol_at(position)?;
    Some(target.range)
}

/// A workspace edit renaming every in-file reference of the symbol at `position`
/// (including its declaration) to `new_name`, or `None` if there is nothing to
/// rename. References are resolved scope-aware via [`collect_reference_ranges`],
/// so shadowed names in other scopes are left untouched.
pub fn rename_edits(
    document: &DocumentSnapshot,
    uri: &Url,
    position: Position,
    new_name: &str,
) -> Option<WorkspaceEdit> {
    if new_name.trim().is_empty() {
        return None;
    }
    let ranges = collect_reference_ranges(document, position, true);
    if ranges.is_empty() {
        return None;
    }
    let edits = ranges
        .into_iter()
        .map(|range| TextEdit {
            range,
            new_text: new_name.to_string(),
        })
        .collect();
    Some(WorkspaceEdit {
        changes: Some(HashMap::from([(uri.clone(), edits)])),
        document_changes: None,
        change_annotations: None,
    })
}

/// What a references request at `position` targets. A local binding's references
/// stay in the document; a global (top-level / workspace) symbol's references
/// span every file.
pub enum ReferenceTarget {
    /// The lexically visible source binding.
    Local,
    /// A global name resolved through package and catalog knowledge.
    Global(String),
}

/// Classify the symbol at `position`: a binding in an inner scope is `Local`; a
/// top-level binding, or an undefined-here name that is defined at top level
/// elsewhere in the workspace, is `Global`.
pub fn reference_target(
    document: &DocumentSnapshot,
    uri: &Url,
    position: Position,
    workspace_index: &(impl WorkspaceDefinitionKnowledge + ?Sized),
) -> Option<ReferenceTarget> {
    let (name, _) = document.symbol_occurrence_at(position)?;
    let name = name.to_string();
    match document.binding_at_position(position) {
        Some(binding) if binding.scope_idx != 0 => Some(ReferenceTarget::Local),
        Some(_) => Some(ReferenceTarget::Global(name)),
        None => workspace_index
            .is_defined(&name, uri)
            .then_some(ReferenceTarget::Global(name)),
    }
}

/// Every occurrence of `name` in `document` that refers to a global (top-level)
/// definition — i.e. one not shadowed by a local binding at that point. Used to
/// gather a workspace-global symbol's references file by file.
///
/// TEST blocks and documentation examples run in a session loading the
/// package, so they share the name only when the package exports it: the
/// package `document` declares, or for a file declaring none, such as the
/// `Package/documentation.m2` a package loads, the package loading it, whose
/// export of `name` is `exported_by_loader`.
pub fn global_reference_ranges(
    document: &DocumentSnapshot,
    name: &str,
    exported_by_loader: bool,
) -> Vec<TextRange> {
    let analysis = document.analysis();
    let mut references = Vec::new();
    for range in binding_reference_ranges(document, name) {
        let position = range.start;
        // A use is global unless a local binding shadows the name here.
        let shadowed = analysis
            .get_binding_at(name, position)
            .is_some_and(|binding| binding.scope_idx != 0);
        if !shadowed {
            references.push(range);
        }
    }
    for mention in document.symbol_mentions() {
        if mention.name(document.text()) != name {
            continue;
        }
        let range = mention.range();
        let shadowed = document
            .mention_symbol(mention)
            .is_some_and(|binding| binding.scope_idx != 0);
        if !shadowed {
            references.push(range);
        }
    }
    // Code documentation only shows, as its `Usage` lines, names the global
    // without evaluating it.
    references.extend(
        document
            .package_documentation()
            .markup()
            .iter()
            .filter(|markup| {
                markup.kind == DocumentationMarkupKind::Name
                    && document.text().get(markup.bytes.clone()) == Some(name)
            })
            .map(|markup| document.range_for_bytes(markup.bytes.clone())),
    );
    // Package-session code sees the document's globals only through its
    // package's exports, so it shares only the exported ones.
    for session in document.package_sessions() {
        let package_exports_name = match &session.code.package {
            Some(session_package) => document.packages().declarations().iter().any(|package| {
                &package.name == session_package && package.export_named(name).is_some()
            }),
            None => exported_by_loader,
        };
        if package_exports_name {
            references.extend(global_reference_ranges(&session.snapshot, name, false));
        }
    }
    references.sort_by_key(|range| (range.start, range.end));
    references.dedup();
    references
}

/// Every occurrence of `name` that is not bound by user code at that source
/// position. Used for in-document builtin highlighting: local shadows must not
/// light up with the library object they replace.
pub fn unbound_reference_ranges(document: &DocumentSnapshot, name: &str) -> Vec<TextRange> {
    let analysis = document.analysis();
    let mut references = binding_reference_ranges(document, name)
        .into_iter()
        .filter(|range| analysis.get_binding_at(name, range.start).is_none())
        .collect::<Vec<_>>();

    references.extend(
        document
            .symbol_mentions()
            .iter()
            .filter(|mention| mention.name(document.text()) == name)
            .filter_map(|mention| {
                let range = mention.range();
                document.mention_symbol(mention).is_none().then_some(range)
            }),
    );
    references.sort_by_key(|range| (range.start, range.end));
    references.dedup();
    references
}

/// Typed symbol occurrences that can refer to a binding, excluding member keys.
fn binding_reference_ranges(document: &DocumentSnapshot, name: &str) -> Vec<TextRange> {
    let mut references = BindingReferences::default();
    document.syntax().visit(&mut references);
    references
        .0
        .into_iter()
        .filter(|symbol| symbol.text() == name)
        .filter_map(|symbol| document.range_for_syntax(symbol))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::DocumentSnapshot;
    use crate::library_index::LibraryIndex;
    use crate::object_registry::ObjectRegistry;
    use crate::package_index::SourceResolver;
    use crate::test_support::NoTypeKnowledge;
    use crate::workspace_index::WorkspaceIndex;
    use tower_lsp::lsp_types::Range as TextRange;

    fn document(text: &str) -> DocumentSnapshot {
        DocumentSnapshot::from_text(text.to_string(), &ObjectRegistry::default())
            .expect("fixture should parse")
    }

    /// The document every fixture stands for.
    fn test_uri() -> Url {
        Url::parse("file:///t.m2").expect("uri")
    }

    /// The library of a machine without Macaulay2 sources.
    fn sourceless_library(registry: &ObjectRegistry) -> LibraryIndex {
        LibraryIndex::new(SourceResolver::default(), registry.clone())
    }

    #[test]
    fn collect_reference_ranges_finds_same_file_local_symbols() {
        let text = "f := x -> (y := x + x; y)\nf 1";
        let document = document(text);

        let with_declaration = collect_reference_ranges(&document, pos!(0, 16), true);
        let without_declaration = collect_reference_ranges(&document, pos!(0, 16), false);

        assert_eq!(
            with_declaration,
            vec![
                TextRange::new(pos!(0, 5), pos!(0, 6)),
                TextRange::new(pos!(0, 16), pos!(0, 17)),
                TextRange::new(pos!(0, 20), pos!(0, 21)),
            ]
        );
        assert_eq!(
            without_declaration,
            vec![
                TextRange::new(pos!(0, 16), pos!(0, 17)),
                TextRange::new(pos!(0, 20), pos!(0, 21)),
            ]
        );
    }

    /// `x.k` is `x#(global k)`: the key is the symbol `k` itself, so a binding
    /// named `k` is neither referenced by it nor reachable from it.
    #[test]
    fn member_keys_are_not_references_to_a_binding_of_the_same_name() {
        let text = "f := value -> (output.value = value; output.?value)\n";
        let document = document(text);

        assert_eq!(
            collect_reference_ranges(&document, pos!(0, 5), true),
            vec![
                TextRange::new(pos!(0, 5), pos!(0, 10)),
                TextRange::new(pos!(0, 30), pos!(0, 35)),
            ],
            "the parameter's references skip both member keys"
        );
        assert_eq!(
            collect_reference_ranges(&document, pos!(0, 23), true),
            Vec::<TextRange>::new(),
            "a member key refers to no binding"
        );
        assert!(document.binding_at_position(pos!(0, 46)).is_none());
    }

    /// `x = v` assigns whatever local `x` is visible where it is written, even
    /// from a nested branch or closure; M2 v1.26.05 returns `2` from
    /// `(() -> (t := 1; if true then t = 2; t))()`. A closure written before
    /// the local is declared still assigns the global symbol.
    #[test]
    fn assignment_to_an_enclosing_local_references_that_local() {
        let ranges = |text: &str, line_column: u32| {
            collect_reference_ranges(&document(text), pos!(0, line_column), true)
                .into_iter()
                .map(|range| range.start.character)
                .collect::<Vec<_>>()
        };

        assert_eq!(
            ranges("f := v -> (t := v; if t === null then t = 1; t)", 11),
            [11, 22, 38, 45],
            "the branch assignment updates the local"
        );
        assert_eq!(
            ranges("g := () -> (u := 1; h := () -> (u = 5); h(); u)", 12),
            [12, 32, 45],
            "the closure assignment updates the enclosing local"
        );
        assert_eq!(
            ranges("k := () -> (h := () -> (w = 5); w := 1; w)", 32),
            [32, 40],
            "a closure written before the local is declared does not see it"
        );
    }

    #[test]
    fn collect_reference_ranges_finds_forward_references_through_closures() {
        // `h` is used in `g`'s body before `h` is defined. M2 closures are
        // late-bound, so the use binds to the later top-level `h`; rename and
        // highlight must include it.
        let text = "g := x -> h x\nh := y -> y\n";
        let document = document(text);

        // Resolve from the declaration of `h` (line 1).
        let ranges = collect_reference_ranges(&document, pos!(1, 0), true);

        assert!(
            ranges.contains(&TextRange::new(pos!(0, 10), pos!(0, 11))),
            "forward reference to `h` in g's body must be collected, got {ranges:?}"
        );
        assert!(
            ranges.contains(&TextRange::new(pos!(1, 0), pos!(1, 1))),
            "the declaration of `h` must be collected, got {ranges:?}"
        );
    }

    #[test]
    fn wikilink_documentation_mentions_are_scope_aware_references() {
        let text = "x := 1\n-- use [[x]]\ny := x\n";
        let document = document(text);
        let ranges = collect_reference_ranges(&document, pos!(1, 9), true);

        assert_eq!(
            ranges,
            vec![
                TextRange::new(pos!(), pos!(0, 1)),
                TextRange::new(pos!(1, 9), pos!(1, 10)),
                TextRange::new(pos!(2, 5), pos!(2, 6)),
            ]
        );
        assert!(matches!(
            reference_target(
                &document,
                &test_uri(),
                pos!(1, 9),
                &WorkspaceIndex::default()
            ),
            Some(ReferenceTarget::Global(name)) if name == "x"
        ));
    }

    #[test]
    fn wikilink_documentation_mentions_resolve_later_bindings() {
        let text = "-- use [[x]]\nx := 1\nx\n";
        let document = document(text);
        let ranges = collect_reference_ranges(&document, pos!(0, 9), true);

        assert_eq!(
            ranges,
            vec![
                TextRange::new(pos!(0, 9), pos!(0, 10)),
                TextRange::new(pos!(1, 0), pos!(1, 1)),
                TextRange::new(pos!(2, 0), pos!(2, 1)),
            ]
        );
        assert!(matches!(
            reference_target(
                &document,
                &test_uri(),
                pos!(0, 9),
                &WorkspaceIndex::default()
            ),
            Some(ReferenceTarget::Global(name)) if name == "x"
        ));
    }

    #[test]
    fn goto_definition_does_not_jump_forward_from_documentation() {
        let text = "-- use [[x]]\nx := 1\n";
        let document = document(text);
        let index = crate::object_registry::ObjectRegistry::load(crate::catalog::test_corpus());
        let scoped = index.with_source_imports(text);
        let uri = Url::parse("file:///t.m2").expect("uri");
        let library = sourceless_library(&index);

        assert_eq!(
            goto_definition_response(
                &document,
                &uri,
                pos!(0, 9),
                &scoped,
                &WorkspaceIndex::default(),
                &library.sources(),
            ),
            None
        );
    }

    /// A builtin is declared by its package, not by its first use in the file;
    /// only a name nothing defines is declared where it first appears.
    #[test]
    fn declaration_of_a_builtin_is_not_its_first_use() {
        let text = "a = toString 1\nb = toString 2\nc = undefinedName\nd = undefinedName\n";
        let document = document(text);
        let index = crate::object_registry::ObjectRegistry::load(crate::catalog::test_corpus());
        let scoped = index.with_source_imports(text);
        let uri = Url::parse("file:///t.m2").expect("uri");
        let library = sourceless_library(&index);
        let declaration = |position| {
            goto_declaration_response(
                &document,
                &uri,
                position,
                &scoped,
                &WorkspaceIndex::default(),
                &library.sources(),
            )
        };

        assert_eq!(
            declaration(pos!(1, 6)),
            None,
            "without Core sources there is no location for the builtin"
        );
        assert_eq!(
            declaration(pos!(3, 6)),
            Some(GotoDefinitionResponse::Scalar(Location {
                uri: uri.clone(),
                range: TextRange::new(pos!(2, 4), pos!(2, 17)),
            })),
            "an undefined name is declared by its first occurrence"
        );
    }

    #[test]
    fn rename_from_code_updates_wikilink_documentation_mentions() {
        let text = "f := x -> (\n-- Alias docs: [[x]]\ny := x;\ny + x)\n";
        let document = document(text);
        let uri = Url::parse("file:///t.m2").expect("uri");
        let edits = rename_edits(&document, &uri, pos!(0, 5), "value")
            .expect("parameter should be renameable")
            .changes
            .expect("simple changes")[&uri]
            .iter()
            .map(|edit| edit.range)
            .collect::<Vec<_>>();

        assert_eq!(
            edits,
            vec![
                TextRange::new(pos!(0, 5), pos!(0, 6)),
                TextRange::new(pos!(1, 17), pos!(1, 18)),
                TextRange::new(pos!(2, 5), pos!(2, 6)),
                TextRange::new(pos!(3, 4), pos!(3, 5)),
            ]
        );
    }

    #[test]
    fn reference_ranges_use_lsp_utf16_columns() {
        let text = "f := x -> (\"😀\"; x + x)";
        let document = document(text);

        let ranges = collect_reference_ranges(&document, pos!(0, 17), true);

        assert_eq!(
            ranges,
            vec![
                TextRange::new(pos!(0, 5), pos!(0, 6)),
                TextRange::new(pos!(0, 17), pos!(0, 18)),
                TextRange::new(pos!(0, 21), pos!(0, 22)),
            ]
        );
    }

    #[test]
    fn rename_edits_replace_every_in_scope_reference() {
        let text = "f := x -> (y := x + x; y)\nf 1";
        let document = document(text);
        let uri = Url::parse("file:///test.m2").expect("uri");

        // Cursor on a use of `x`; rename to `z`.
        let edit = rename_edits(&document, &uri, pos!(0, 16), "z")
            .expect("local symbol should be renameable");
        let edits = &edit.changes.expect("simple changes")[&uri];

        // Declaration + both uses, all rewritten to the new name.
        assert_eq!(
            edits.iter().map(|e| e.range).collect::<Vec<_>>(),
            vec![
                TextRange::new(pos!(0, 5), pos!(0, 6)),
                TextRange::new(pos!(0, 16), pos!(0, 17)),
                TextRange::new(pos!(0, 20), pos!(0, 21)),
            ]
        );
        assert!(edits.iter().all(|e| e.new_text == "z"));
    }

    #[test]
    fn prepare_rename_accepts_user_symbols_and_rejects_others() {
        let text = "f := x -> (x + x)";
        let document = document(text);
        // On the parameter `x`.
        assert!(prepare_rename_range(&document, pos!(0, 5), &NoTypeKnowledge).is_some());
        // Empty new name is refused.
        let uri = Url::parse("file:///t.m2").expect("uri");
        assert!(rename_edits(&document, &uri, pos!(0, 5), "  ").is_none());
    }

    #[test]
    fn rename_leaves_quoted_names_alone() {
        // `symbol M` is the `Symbol` object whatever `M` is bound to, so
        // renaming the parameter `M` must not rewrite it.
        let text = "f := M -> (symbol M; M + 1)";
        let document = document(text);
        let uri = Url::parse("file:///t.m2").expect("uri");
        let edits = rename_edits(&document, &uri, pos!(0, 5), "N")
            .expect("user symbol should be renameable")
            .changes
            .expect("simple changes")[&uri]
            .iter()
            .map(|edit| edit.range.start.character)
            .collect::<Vec<_>>();
        assert_eq!(edits, vec![5, 21]);
    }

    #[test]
    fn rename_rejects_symbols_not_defined_by_the_user() {
        let uri = Url::parse("file:///t.m2").expect("uri");
        // `Algorithm` is a global reserved option key, not a user definition.
        let opt = document("g := gens gb(I, Algorithm => Homogeneous)");
        assert!(rename_edits(&opt, &uri, pos!(0, 16), "Z").is_none());
        assert!(prepare_rename_range(&opt, pos!(0, 16), &NoTypeKnowledge).is_none());
        // Keywords and punctuation that the grammar resolves into symbols.
        let kw = document("z = a and b");
        assert!(rename_edits(&kw, &uri, pos!(0, 6), "Z").is_none());
        let brace = document("x = {1, 2}");
        assert!(rename_edits(&brace, &uri, pos!(0, 4), "Z").is_none());
    }

    #[test]
    fn reference_target_classifies_local_versus_global() {
        struct KnownGlobal;

        impl WorkspaceDefinitionKnowledge for KnownGlobal {
            fn declarations(&self, _name: &str, _exclude: &Url) -> Vec<Location> {
                Vec::new()
            }

            fn definitions(&self, _name: &str, _exclude: &Url) -> Vec<Location> {
                Vec::new()
            }

            fn type_definitions(&self, _name: &str, _exclude: &Url) -> Vec<Location> {
                Vec::new()
            }

            fn is_defined(&self, name: &str, _exclude: &Url) -> bool {
                name == "shared"
            }

            fn semantic_token(
                &self,
                _name: &str,
                _exclude: &Url,
            ) -> Option<crate::semantic_token::M2SemanticToken> {
                None
            }

            fn is_protected_export(&self, _name: &str) -> bool {
                false
            }

            fn defining_package(
                &self,
                _name: &str,
                _exclude: &Url,
            ) -> Option<crate::object_registry::ObjectName> {
                None
            }

            fn package_at(
                &self,
                _uri: &Url,
                _position: Position,
            ) -> Option<crate::object_registry::ObjectName> {
                None
            }
        }

        let index = crate::workspace_index::WorkspaceIndex::default();
        // Lambda parameter -> local (references stay in-file).
        let local = document("f := x -> (x + x)");
        assert!(matches!(
            reference_target(&local, &test_uri(), pos!(0, 5), &index),
            Some(ReferenceTarget::Local)
        ));
        // Top-level binding -> global.
        let global = document("y = 5\nz = y");
        assert!(matches!(
            reference_target(&global, &test_uri(), pos!(), &index),
            Some(ReferenceTarget::Global(name)) if name == "y"
        ));
        let external = document("shared");
        assert!(matches!(
            reference_target(&external, &test_uri(), pos!(), &KnownGlobal),
            Some(ReferenceTarget::Global(name)) if name == "shared"
        ));
    }

    #[test]
    fn global_reference_ranges_skip_local_shadows() {
        // `g` is a top-level global; `f`'s parameter `g` shadows it inside `f`.
        let document = document("g = 1\nf := g -> (g + g)\nh = g + g");
        let ranges = global_reference_ranges(&document, "g", false);
        // The global definition and its top-level uses, not the shadowed uses.
        assert_eq!(
            ranges,
            vec![
                TextRange::new(pos!(), pos!(0, 1)),
                TextRange::new(pos!(2, 4), pos!(2, 5)),
                TextRange::new(pos!(2, 8), pos!(2, 9)),
            ]
        );
    }
}
