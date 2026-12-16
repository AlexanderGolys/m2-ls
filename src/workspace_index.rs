//! Repository source discovery and explicit dependency visibility.
//!
//! All workspace source files contribute navigation candidates. Only explicit
//! dependencies and preceding package-loader bindings supply a file's semantic
//! environment. File locals remain private, and initialization globals are
//! available only to sessions selecting those initialization files.
//!
//! Since visibility follows load, import and init-file edges alone, a change
//! to one file can only change the environment of the files linked with it
//! by those edges ([`WorkspaceIndex::linked_with`]). Linking compares each
//! such file's new environment with the one it was analyzed with and
//! analyzes again only those that differ
//! ([`WorkspaceIndex::refresh_closed_contexts`]).

use dashmap::{DashMap, DashSet};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use tower_lsp::lsp_types::{Location, Position, Range as TextRange, Url};

use crate::analysis::AssignmentFactKind;
use crate::capabilities::document_symbols::{collect_workspace_symbols, WorkspaceSourceSymbol};
use crate::diagnostics::M2Diagnostic;
use crate::document::DocumentSnapshot;
use crate::file_load::FileLoad;
use crate::macaulay2::Macaulay2Conventions;
use crate::object_hierarchy::HierarchySnapshot;
use crate::object_registry::{ObjectName, ObjectRegistry};
use crate::package_documentation::{
    DocumentTag, DocumentationKey, DocumentedSubject, TagMention, TagRole,
};
use crate::package_index::{PackageImport, SourceResolver};
use crate::semantic_token::{
    local_symbol_semantic_token, M2SemanticToken, M2SemanticTokenModifier, M2SemanticTokenType,
};
use crate::settings::SettingsStore;
use crate::settings::WorkspaceSettings;
use crate::source_package::{ExportAccess, PackageDeclaration, PackageExport};

mod repository;

use repository::RepositorySources;

/// Where one global is bound at the top level of an indexed file, with what
/// requests about it answer.
#[derive(Debug, Clone)]
struct DefLocation {
    /// The file.
    uri: Url,
    /// The assignment binding the name.
    range: TextRange,
    /// How the name is highlighted where other files use it.
    semantic_token: M2SemanticToken,
    /// Whether this is where the name is declared, its first binding; later
    /// assignments only rebind it.
    is_declaration: bool,
    /// Whether this binding belongs to a shared dictionary rather than a file local.
    shared: bool,
    /// The statement defining the name, as written, when it is more than
    /// the name.
    code: Option<String>,
}

/// How a top-level definition implements a global function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImplementationKind {
    /// A function bound to a name: `f = x -> …`.
    Lambda,
    /// A method installation: `f ZZ := …`.
    Method,
}

/// Where one implementation of a global function is, at the top level of an
/// indexed file.
#[derive(Debug, Clone)]
struct ImplementationLocation {
    /// The file.
    uri: Url,
    /// The assignment installing or binding it.
    range: TextRange,
    /// Whether it is a bound function or a method installation.
    kind: ImplementationKind,
    /// Whether it takes effect only once another file declares the name a
    /// method, as an installation on a name not yet a method there does.
    requires_declaration: bool,
}

/// One export of an indexed package.
#[derive(Debug, Clone)]
struct IndexedExport {
    /// The file declaring the package.
    file: Url,
    /// The exporting package.
    package: ObjectName,
    /// The export, with the global it names.
    export: PackageExport,
}

/// One documentation page of an indexed file, filed under the name one of
/// its keys documents.
#[derive(Debug, Clone)]
struct IndexedPage {
    /// The file writing the page.
    file: Url,
    /// The key documenting the name.
    key: DocumentedSubject,
    /// The page as Markdown.
    markdown: String,
}

impl IndexedPage {
    /// How directly the page's key documents its name: the name itself
    /// before an optional argument it is, before a method it heads.
    fn directness(&self) -> u8 {
        match self.key {
            DocumentedSubject::Name(_) => 0,
            DocumentedSubject::OptionalArgument { .. } => 1,
            DocumentedSubject::Method { .. } | DocumentedSubject::Expression(_) => 2,
        }
    }
}

/// Whether the index hides a package's unexported globals from the files
/// outside the package.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PackagePrivacy {
    /// Files outside a package see only its exports: the user's workspace.
    #[default]
    Enforced,
    /// Every global is visible: the library sources, whose corpus records
    /// already decide which names a document sees before the sources are
    /// asked where they are defined.
    Waived,
}

/// Who a workspace query answers for, deciding which package globals it sees
/// and which file's definitions its own analysis already knows.
#[derive(Debug, Clone, Copy)]
enum WorkspaceViewer<'a> {
    /// A document, whose own definitions its analysis answers for. It sees
    /// the private globals of the package it belongs to.
    Document(&'a Url),
    /// Code run in a package session, such as a TEST block or a
    /// documentation example. Analyzed on its own, it knows none of the
    /// definitions of the document holding it, and sees every package, its
    /// own included, only through the exports.
    PackageSession,
}

/// What the workspace says about a name besides where it is defined: its
/// documentation pages, which are global — every session that loads a package
/// sees its documentation — and the code defining it.
pub trait WorkspaceDocumentationKnowledge {
    /// The Markdown of the page documenting `name` most directly.
    fn documentation(&self, name: &str) -> Option<String>;

    /// The statement defining the global `name` that the document `exclude`
    /// sees in another file, as written.
    fn declaration_code(&self, name: &str, exclude: &Url) -> Option<String>;
    /// Where the documentation writes `tag` in one of `roles`, for the tag
    /// the document `viewer` writes at `position`: one naming no package
    /// names a page of the package the document runs in there.
    fn tag_locations(
        &self,
        tag: &DocumentTag,
        viewer: &Url,
        position: Position,
        roles: &[TagRole],
    ) -> Vec<Location>;
}

/// The source symbols of the workspace, for workspace symbol search.
pub trait WorkspaceSymbolKnowledge {
    /// Every symbol whose name matches `query`.
    fn matching_symbols(&self, query: &str) -> Vec<WorkspaceSourceSymbol>;
}

/// The method implementations of the workspace. `exclude` is the requesting
/// document: its analysis answers for its own implementations.
pub trait WorkspaceImplementationKnowledge {
    /// Where the global function `name` is implemented as `kind`, outside
    /// `exclude`.
    fn implementations(&self, name: &str, kind: ImplementationKind, exclude: &Url)
        -> Vec<Location>;
    /// Whether a file other than `exclude` declares `name` a method.
    fn has_method_declaration(&self, name: &str, exclude: &Url) -> bool;
}

impl<T: WorkspaceImplementationKnowledge + ?Sized> WorkspaceImplementationKnowledge for Arc<T> {
    fn implementations(
        &self,
        name: &str,
        kind: ImplementationKind,
        exclude: &Url,
    ) -> Vec<Location> {
        self.as_ref().implementations(name, kind, exclude)
    }

    fn has_method_declaration(&self, name: &str, exclude: &Url) -> bool {
        self.as_ref().has_method_declaration(name, exclude)
    }
}

impl<T: WorkspaceSymbolKnowledge + ?Sized> WorkspaceSymbolKnowledge for Arc<T> {
    fn matching_symbols(&self, query: &str) -> Vec<WorkspaceSourceSymbol> {
        self.as_ref().matching_symbols(query)
    }
}

/// The global definitions of the workspace. `exclude` is the requesting
/// document: its analysis answers for its own definitions.
pub trait WorkspaceDefinitionKnowledge {
    /// Where the global `name` that `exclude` sees is declared, its first
    /// binding in each file.
    fn declarations(&self, name: &str, exclude: &Url) -> Vec<Location>;
    /// Every binding of the global `name` that `exclude` sees.
    fn definitions(&self, name: &str, exclude: &Url) -> Vec<Location>;
    /// Where the type `name` that `exclude` sees is defined.
    fn type_definitions(&self, name: &str, exclude: &Url) -> Vec<Location>;
    /// Whether `exclude` sees a global `name` defined elsewhere in the
    /// workspace.
    fn is_defined(&self, name: &str, exclude: &Url) -> bool;
    /// How `exclude` highlights the global `name` defined elsewhere in the
    /// workspace.
    fn semantic_token(&self, name: &str, exclude: &Url) -> Option<M2SemanticToken>;
    /// Whether a package of the workspace exports `name` as protected from
    /// assignment by the sessions loading it.
    fn is_protected_export(&self, name: &str) -> bool;
    /// The defining package of the visible global, including exported synonyms.
    fn defining_package(&self, name: &str, exclude: &Url) -> Option<ObjectName>;
    /// The package owning global definitions at a source position, including
    /// files loaded by a package whose own source declares no package section.
    fn package_at(&self, uri: &Url, position: Position) -> Option<ObjectName>;
}

impl<T: WorkspaceDefinitionKnowledge + ?Sized> WorkspaceDefinitionKnowledge for Arc<T> {
    fn declarations(&self, name: &str, exclude: &Url) -> Vec<Location> {
        self.as_ref().declarations(name, exclude)
    }

    fn definitions(&self, name: &str, exclude: &Url) -> Vec<Location> {
        self.as_ref().definitions(name, exclude)
    }

    fn type_definitions(&self, name: &str, exclude: &Url) -> Vec<Location> {
        self.as_ref().type_definitions(name, exclude)
    }

    fn is_defined(&self, name: &str, exclude: &Url) -> bool {
        self.as_ref().is_defined(name, exclude)
    }

    fn semantic_token(&self, name: &str, exclude: &Url) -> Option<M2SemanticToken> {
        self.as_ref().semantic_token(name, exclude)
    }

    fn is_protected_export(&self, name: &str) -> bool {
        self.as_ref().is_protected_export(name)
    }

    fn defining_package(&self, name: &str, exclude: &Url) -> Option<ObjectName> {
        self.as_ref().defining_package(name, exclude)
    }

    fn package_at(&self, uri: &Url, position: Position) -> Option<ObjectName> {
        self.as_ref().package_at(uri, position)
    }
}

/// Global navigation index, keyed by symbol name, kept in sync with edits and
/// on-disk changes. Open documents are indexed from their live text; the files
/// they load and the user packages they import, from disk.
#[derive(Debug, Default)]
pub struct WorkspaceIndex {
    /// Shared object and namespace relations retained from the indexed analysis.
    hierarchies_by_file: DashMap<Url, Arc<HierarchySnapshot>>,
    /// The top-level bindings of every indexed file, by name.
    definitions_by_name: DashMap<ObjectName, Vec<DefLocation>>,
    /// The bound functions and method installations of every indexed file, by
    /// function name.
    implementations_by_name: DashMap<ObjectName, Vec<ImplementationLocation>>,
    /// Where each name is declared a method with `method()`.
    method_declarations_by_name: DashMap<ObjectName, Vec<Location>>,
    /// The documentation pages of every indexed file, by the name they
    /// document.
    pages_by_name: DashMap<ObjectName, Vec<IndexedPage>>,
    /// The documentation keys and link keys every indexed file writes.
    tag_mentions_by_file: DashMap<Url, Vec<TagMention>>,
    /// Direct documentation keys and explicit exemptions, retained with positions
    /// so coverage can be restricted to the package owning each key.
    documentation_keys_by_file: DashMap<Url, Vec<DocumentationKey>>,
    /// Export declarations from package fragments, owned by their loading packages.
    fragment_exports_by_file: DashMap<Url, Vec<PackageExport>>,
    /// The names each indexed file contributes to the tables above, for
    /// removing them again.
    names_by_file: DashMap<Url, Vec<ObjectName>>,
    /// The source symbols of each indexed file, for workspace symbol search.
    symbols_by_file: DashMap<Url, Vec<WorkspaceSourceSymbol>>,
    /// Every indexed file, mapped to the files it loads and the user packages
    /// it imports.
    loads_by_file: DashMap<Url, Vec<Url>>,
    /// The `load`/`needs`/`input` calls of each indexed file, whether or not
    /// the files they name exist.
    file_loads_by_file: DashMap<Url, Vec<FileLoad>>,
    /// The packages each indexed file declares.
    declared_packages_by_file: DashMap<Url, Vec<PackageDeclaration>>,
    /// The package a file belongs to because it is loaded from inside the
    /// package's section.
    package_of_loaded_file: DashMap<Url, BTreeSet<ObjectName>>,
    /// Directories from which repository sources have been discovered this
    /// session, nearest first.
    discovered_directories: DashSet<PathBuf>,
    /// The indexed files sessions start with, whose globals only those
    /// sessions see.
    init_files: DashSet<Url>,
    /// The init file each indexed document's session starts with.
    init_file_of_document: DashMap<Url, Vec<Url>>,
    /// Whether files outside a package see only its exports.
    privacy: PackagePrivacy,
    /// Installed sources analyzed as workspace code when builtin metadata is unavailable.
    fallback_sources: SettingsStore<Option<SourceResolver>>,
}

/// The workspace as the source a request is analyzed in sees it.
#[derive(Debug, Clone, Copy)]
pub enum WorkspaceView<'index> {
    /// A document of the workspace.
    Document(&'index WorkspaceIndex),
    /// Code run in a package session, such as a TEST block as `check` runs
    /// it or a documentation example as `installPackage` runs it.
    PackageSession(&'index WorkspaceIndex),
}

impl WorkspaceIndex {
    /// Reports undocumented public exports in `uri`, counting direct keys and
    /// `undocumented` exemptions only from files executing in the same package.
    /// Method and optional-argument keys do not document their head symbol.
    pub fn undocumented_exports(&self, uri: &Url) -> Vec<M2Diagnostic> {
        let exports = self
            .declared_packages_by_file
            .get(uri)
            .map(|declarations| {
                declarations
                    .iter()
                    .flat_map(|declaration| {
                        declaration
                            .exports
                            .iter()
                            .map(|export| (export.clone(), declaration.name.clone()))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let fragment_exports = self
            .fragment_exports_by_file
            .get(uri)
            .map(|exports| {
                exports
                    .iter()
                    .flat_map(|export| {
                        self.packages_at(uri, export.range.start)
                            .into_iter()
                            .map(|package| (export.clone(), package))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let documented = self
            .documentation_keys_by_file
            .iter()
            .flat_map(|entry| {
                entry
                    .value()
                    .iter()
                    .flat_map(|key| {
                        let DocumentedSubject::Name(name) = &key.subject else {
                            return Vec::new();
                        };
                        self.packages_at(entry.key(), key.range.start)
                            .into_iter()
                            .map(|package| (name.clone(), package))
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<HashSet<_>>();
        let mut reported = BTreeSet::new();
        exports
            .into_iter()
            .chain(fragment_exports)
            .filter(|(export, package)| {
                !documented.contains(&(export.name.clone(), package.clone()))
            })
            .filter(|(export, _)| reported.insert((export.name.clone(), export.range.start)))
            .map(|(export, _)| M2Diagnostic::undocumented_export(&export))
            .collect()
    }

    /// Source records supplied by the file's possible loading contexts. Only
    /// global definitions are shared: `:=` file locals never enter this table.
    /// Conflicting definitions remain navigation candidates rather than becoming
    /// an arbitrarily selected semantic value.
    pub fn context_registry(&self, file: &Url, registry: &ObjectRegistry) -> ObjectRegistry {
        let limits = self.import_context_limits(file);
        let inherited = self.inherited_context_limits(file);
        let snapshots = self
            .hierarchies_by_file
            .iter()
            .map(|entry| (entry.key().clone(), Arc::clone(entry.value())))
            .collect::<HashMap<_, _>>();
        let objects = snapshots
            .values()
            .flat_map(|snapshot| snapshot.source.objects.iter())
            .collect::<std::collections::HashMap<_, _>>();
        let mut records = Vec::new();
        for entry in &self.definitions_by_name {
            let candidates = entry
                .value()
                .iter()
                .filter(|definition| {
                    &definition.uri != file
                        && definition.shared
                        && limits
                            .get(&definition.uri)
                            .is_some_and(|limit| definition.range.start <= *limit)
                        && self.is_visible(
                            WorkspaceViewer::Document(file),
                            entry.key().name(),
                            &definition.uri,
                            definition.range,
                        )
                })
                .filter_map(|definition| {
                    snapshots
                        .get(&definition.uri)?
                        .source
                        .objects
                        .values()
                        .find(|object| {
                            object.location.as_ref().is_some_and(|location| {
                                location.uri == definition.uri && location.range == definition.range
                            })
                        })
                })
                .collect::<Vec<_>>();
            let Some(object) = candidates.first() else {
                continue;
            };
            if candidates.iter().any(|candidate| candidate.id != object.id) {
                continue;
            }
            let contexts = self.packages_at(file, pos!());
            if contexts.len() > 1 {
                let owners = candidates
                    .iter()
                    .filter_map(|candidate| candidate.location.as_ref())
                    .flat_map(|location| self.packages_at(&location.uri, location.range.start))
                    .collect::<BTreeSet<_>>();
                if !contexts.is_subset(&owners) {
                    continue;
                }
            }
            let effective_from = object
                .location
                .as_ref()
                .and_then(|location| {
                    if inherited
                        .get(&location.uri)
                        .is_some_and(|limit| location.range.start <= *limit)
                    {
                        Some(pos!())
                    } else {
                        self.dependency_activation(file, &location.uri)
                    }
                })
                .unwrap_or(pos!());
            records.push((
                object.record(entry.key().clone(), registry, &objects),
                effective_from,
            ));
        }
        registry
            .with_imports(&self.inherited_imports(file, &inherited))
            .with_source_context(records)
    }

    /// The packages the loaders of a package fragment import before they load
    /// it, visible from the fragment's first line: `load` runs the fragment
    /// with the loader's dictionaries. So the `Text` hypertext (`TO`, `UL`, …)
    /// that `beginDocumentation()` loads in `Macaulay2Doc.m2` serves the
    /// `document` pages of every file it loads afterwards.
    fn inherited_imports(
        &self,
        file: &Url,
        inherited: &HashMap<Url, Position>,
    ) -> Vec<PackageImport> {
        inherited
            .iter()
            .filter(|(loader, _)| *loader != file)
            .filter_map(|(loader, load)| {
                let snapshot = self.hierarchies_by_file.get(loader)?;
                Some(
                    snapshot
                        .package_imports
                        .iter()
                        .filter(|import| import.effective_from <= *load)
                        .map(|import| PackageImport {
                            effective_from: pos!(),
                            ..import.clone()
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .flatten()
            .collect()
    }

    /// Whether two documents can refer to the same declared global binding.
    /// Repository discovery alone cannot connect same-named globals for rename
    /// or references. Both documents must see a common shared declaration.
    pub fn shares_global_binding(&self, name: &str, left: &Url, right: &Url) -> bool {
        self.definitions_by_name
            .get(name)
            .is_some_and(|definitions| {
                definitions.iter().any(|definition| {
                    definition.shared
                        && (left == &definition.uri
                            || self.is_visible(
                                WorkspaceViewer::Document(left),
                                name,
                                &definition.uri,
                                definition.range,
                            ))
                        && (right == &definition.uri
                            || self.is_visible(
                                WorkspaceViewer::Document(right),
                                name,
                                &definition.uri,
                                definition.range,
                            ))
                })
            })
    }

    /// Analyzes the `closed` sources again whose context changed since they
    /// were analyzed, until their imported type identities stabilize: a
    /// fragment's new class can change the context of its loader, and back.
    /// A file is read from disk only when it is analyzed again; init files
    /// keep the analysis their own session gives them. Returns whether any
    /// file was analyzed again.
    pub fn refresh_closed_contexts(&self, registry: &ObjectRegistry, closed: &[Url]) -> bool {
        let closed = closed
            .iter()
            .filter(|file| !self.is_init_file(file))
            .collect::<Vec<_>>();
        let mut reanalyzed = false;
        loop {
            let mut changed = false;
            for file in &closed {
                let context = self.context_registry(file, registry);
                if self
                    .hierarchies_by_file
                    .get(*file)
                    .is_some_and(|snapshot| snapshot.session_start.same_session_start(&context))
                {
                    continue;
                }
                let Ok(text) = file
                    .to_file_path()
                    .and_then(|path| fs::read_to_string(path).map_err(drop))
                else {
                    continue;
                };
                self.index_source(file, &text, &context);
                changed = true;
            }
            if !changed {
                return reanalyzed;
            }
            reanalyzed = true;
        }
    }

    /// The indexed files linked with `files` by loads, package imports and
    /// init files, in either direction, `files` included: the only files
    /// whose context can change when theirs does. Visibility follows these
    /// edges alone, so files outside never see each other's names.
    pub fn linked_with(&self, files: &[Url]) -> HashSet<Url> {
        let mut neighbours: HashMap<Url, Vec<Url>> = HashMap::new();
        let edges = self
            .loads_by_file
            .iter()
            .flat_map(|entry| {
                entry
                    .value()
                    .iter()
                    .map(|loaded| (entry.key().clone(), loaded.clone()))
                    .collect::<Vec<_>>()
            })
            .chain(self.init_file_of_document.iter().flat_map(|entry| {
                entry
                    .value()
                    .iter()
                    .map(|init_file| (entry.key().clone(), init_file.clone()))
                    .collect::<Vec<_>>()
            }));
        for (from, to) in edges {
            neighbours.entry(from.clone()).or_default().push(to.clone());
            neighbours.entry(to).or_default().push(from);
        }
        let mut linked = HashSet::new();
        let mut pending = files.to_vec();
        while let Some(file) = pending.pop() {
            if linked.insert(file.clone()) {
                pending.extend(neighbours.remove(&file).unwrap_or_default());
            }
        }
        linked.retain(|file| self.is_indexed(file));
        linked
    }

    /// The sources below `root` within the `limits`, nearest to `start`
    /// first; a walk the limits cut short is recorded in telemetry.
    fn discovered(start: &Path, root: &Path, limits: WorkspaceSettings) -> Vec<Url> {
        let discovered = RepositorySources::nearest_files(start, root, limits);
        if discovered.truncated {
            crate::telemetry::event_at(
                crate::settings::LogLevel::Info,
                serde_json::json!({
                    "operation": "repository_scan_truncated",
                    "root": root, "start": start, "files": discovered.files.len(), "limits": limits,
                }),
            );
        }
        discovered.files
    }

    /// The unindexed sources of the repository holding `file` within the
    /// `limits`, nearest to `file` first, so that opening an included file
    /// also discovers its unopened package entry point and siblings. Each
    /// directory is discovered from once; open buffers remain authoritative.
    pub fn repository_files(
        &self,
        file: &Url,
        folders: &[PathBuf],
        limits: WorkspaceSettings,
    ) -> Vec<Url> {
        let Some(root) = RepositorySources::root(file, folders) else {
            return Vec::new();
        };
        let Some(start) = file
            .to_file_path()
            .ok()
            .and_then(|path| path.parent().map(Path::to_path_buf))
        else {
            return Vec::new();
        };
        if !self.discovered_directories.insert(start.clone()) {
            return Vec::new();
        }
        Self::discovered(&start, &root, limits)
            .into_iter()
            .filter(|source| !self.is_indexed(source))
            .collect()
    }

    /// The source files, within the `limits`, newly created below a workspace path,
    /// including a package entry point that no open fragment explicitly
    /// imports.
    pub fn sources_under(&self, path: &Path, limits: WorkspaceSettings) -> Vec<Url> {
        Self::discovered(path, path, limits)
    }

    /// Reconstructs package ownership through load edges after all files have
    /// been indexed. Keeping every importing package avoids selecting a meaning
    /// arbitrarily when one source file is included by multiple packages.
    pub fn rebuild_import_contexts(&self) {
        self.package_of_loaded_file.clear();
        loop {
            let mut changed = false;
            for entry in &self.file_loads_by_file {
                for load in entry.value() {
                    let Some(loaded) = self.resolve_load(entry.key(), load) else {
                        continue;
                    };
                    let packages = self.packages_at(entry.key(), load.call);
                    if packages.is_empty() {
                        continue;
                    }
                    let mut inherited = self.package_of_loaded_file.entry(loaded).or_default();
                    for package in packages {
                        changed |= inherited.insert(package);
                    }
                }
            }
            if !changed {
                break;
            }
        }
    }

    /// Last visible source position in each file contributing to the environment.
    /// Full dependencies use the maximum position; loaders stop at their include.
    fn import_context_limits(&self, file: &Url) -> HashMap<Url, Position> {
        let mut limits = self.inherited_context_limits(file);
        limits.remove(file);
        self.extend_dependencies(file, pos_max!(), &mut limits);
        limits
    }

    /// Prefixes already executed before a package fragment starts.
    fn inherited_context_limits(&self, file: &Url) -> HashMap<Url, Position> {
        let mut limits = HashMap::from([(file.clone(), pos_max!())]);
        if self.packages_at(file, pos!()).is_empty() {
            return limits;
        }
        let mut pending = vec![file.clone()];
        let mut visited = HashSet::new();
        while let Some(child) = pending.pop() {
            if !visited.insert(child.clone()) {
                continue;
            }
            for entry in &self.file_loads_by_file {
                for load in entry.value() {
                    if self.resolve_load(entry.key(), load).as_ref() == Some(&child)
                        && !self.packages_at(entry.key(), load.call).is_empty()
                    {
                        self.extend_dependencies(entry.key(), load.call, &mut limits);
                        pending.push(entry.key().clone());
                    }
                }
            }
        }
        limits
    }

    /// First explicit import activating a dependency in the requesting file.
    fn dependency_activation(&self, file: &Url, dependency: &Url) -> Option<Position> {
        let mut imports = self
            .file_loads_by_file
            .get(file)
            .map(|loads| {
                loads
                    .iter()
                    .filter_map(|load| {
                        self.resolve_load(file, load)
                            .map(|target| (target, load.literal.end))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if let Some(snapshot) = self.hierarchies_by_file.get(file) {
            for import in &snapshot.package_imports {
                imports.extend(
                    self.declared_packages_by_file
                        .iter()
                        .filter(|entry| {
                            entry
                                .value()
                                .iter()
                                .any(|package| package.name == import.package)
                        })
                        .map(|entry| (entry.key().clone(), import.effective_from)),
                );
            }
        }
        imports
            .into_iter()
            .filter_map(|(root, position)| {
                let mut files = HashMap::new();
                self.extend_dependencies(&root, pos_max!(), &mut files);
                files.contains_key(dependency).then_some(position)
            })
            .min()
    }

    /// Adds dependencies before a source cutoff, terminating include cycles.
    fn extend_dependencies(
        &self,
        file: &Url,
        through: Position,
        limits: &mut HashMap<Url, Position>,
    ) {
        if limits
            .get(file)
            .is_some_and(|previous| *previous >= through)
        {
            return;
        }
        limits.insert(file.clone(), through);
        let loads = self
            .file_loads_by_file
            .get(file)
            .map(|loads| loads.clone())
            .unwrap_or_default();
        for load in &loads {
            if load.call < through {
                if let Some(child) = self.resolve_load(file, load) {
                    self.extend_dependencies(&child, pos_max!(), limits);
                }
            }
        }
        // Package imports are separate from file loads. Their resolved edges
        // are recorded alongside loads, but do not inherit the caller's scope.
        if through == pos_max!() {
            if let Some(children) = self.loads_by_file.get(file) {
                for child in children.value() {
                    if !loads
                        .iter()
                        .any(|load| self.resolve_load(file, load).as_ref() == Some(child))
                    {
                        self.extend_dependencies(child, pos_max!(), limits);
                    }
                }
            }
        }
    }

    /// Resolves an include using the same search paths as ordinary indexing,
    /// retaining already indexed unsaved and virtual files as valid targets.
    fn resolve_load(&self, file: &Url, load: &FileLoad) -> Option<Url> {
        let paths = self
            .fallback_sources
            .snapshot()
            .as_ref()
            .map(SourceResolver::fallback_load_paths)
            .unwrap_or_default();
        load.resolve(file, &paths)
            .file()
            .cloned()
            .or_else(|| load.beside(file).filter(|file| self.is_indexed(file)))
    }
    /// The index of one package's library sources.
    pub fn of_library_sources() -> Self {
        Self {
            privacy: PackagePrivacy::Waived,
            ..Self::default()
        }
    }

    /// Set installed-source lookup for sessions without builtin metadata.
    ///
    /// Normal catalog-backed sessions pass `None` and keep installed packages
    /// out of this index. Source-only sessions include imported package files
    /// and Core, following ordinary loads with the existing parser.
    pub fn configure_fallback_sources(&self, sources: Option<SourceResolver>) {
        self.fallback_sources.replace(sources);
    }

    /// Index `uri` from `text`, then every file it loads and every user
    /// package it imports, transitively, from disk. Files already indexed keep
    /// their facts, so an open document's live text is never clobbered by its
    /// saved copy.
    pub fn index_file(&self, uri: &Url, text: &str, knowledge_provider: &ObjectRegistry) {
        let loaded = self.index_source(uri, text, knowledge_provider);
        self.index_files_from_disk(loaded, knowledge_provider);
    }

    /// Index `files` from disk, then every file they load, transitively. Each
    /// wave of newly discovered files is parsed in parallel; files already
    /// indexed keep their facts.
    pub fn index_files_from_disk(&self, files: Vec<Url>, knowledge_provider: &ObjectRegistry) {
        self.index_files_from_disk_where(files, knowledge_provider, |_| true);
    }

    /// Index disk dependencies accepted by `should_index`, checking every
    /// transitive dependency before reading it. The workspace uses this to
    /// exclude installed sources while library navigation keeps its own cache.
    pub fn index_files_from_disk_where(
        &self,
        files: Vec<Url>,
        knowledge_provider: &ObjectRegistry,
        should_index: impl Fn(&Url) -> bool,
    ) {
        let mut timing = crate::telemetry::Timing::start(
            "workspace.dependencies",
            serde_json::json!({"roots": files.len()}),
        );
        let started = std::time::Instant::now();
        let mut processed = 0;
        let mut cache_hits = 0;
        let mut pending = files;
        while !pending.is_empty() {
            pending.sort();
            pending.dedup();
            let candidates = pending.len();
            pending.retain(|file| !self.is_indexed(file) && should_index(file));
            crate::telemetry::event(
                serde_json::json!({"operation": "workspace.index_wave", "queued": pending.len(), "cache_hits": candidates - pending.len()}),
            );
            cache_hits += candidates - pending.len();
            processed += pending.len();
            let workers = thread::available_parallelism()
                .map_or(1, usize::from)
                .min(pending.len());
            let wave = Mutex::new(pending.into_iter());
            let loaded = Mutex::new(Vec::new());
            thread::scope(|scope| {
                for _ in 0..workers {
                    thread::Builder::new()
                        .stack_size(crate::RUNTIME_THREAD_STACK_BYTES)
                        .spawn_scoped(scope, || loop {
                            // Taken in its own statement, so the lock is
                            // released before the file is parsed.
                            let next_file = wave.lock().expect("wave lock").next();
                            let Some(file) = next_file else {
                                break;
                            };
                            let Ok(text) = file
                                .to_file_path()
                                .and_then(|path| fs::read_to_string(path).map_err(drop))
                            else {
                                continue;
                            };
                            let file_loads = self.index_source(&file, &text, knowledge_provider);
                            loaded.lock().expect("loaded lock").extend(file_loads);
                        })
                        .expect("indexing worker starts");
                }
            });
            pending = loaded.into_inner().expect("loaded lock");
        }
        if processed > 0 {
            let packages = self
                .declared_packages_by_file
                .iter()
                .flat_map(|file| {
                    file.value()
                        .iter()
                        .map(|package| package.name.clone())
                        .collect::<Vec<_>>()
                })
                .collect::<std::collections::HashSet<_>>()
                .len();
            crate::usage_log::record(
                "indexing",
                serde_json::json!({
                    "scope": "workspace", "processed_files": processed,
                    "indexed_files": self.loads_by_file.len(), "packages": packages,
                    "cache_hits": cache_hits, "duration_ms": started.elapsed().as_secs_f64() * 1000.0,
                }),
            );
        }
        timing.record("processed_files", processed);
        timing.record("cached_files", self.loads_by_file.len());
    }

    /// Relations of all indexed files, including unopened loaded source files.
    /// The copy owns its data so protocol handlers do not hold index guards.
    pub fn hierarchy_snapshots(&self) -> std::collections::BTreeMap<Url, HierarchySnapshot> {
        self.hierarchies_by_file
            .iter()
            .map(|entry| {
                let mut snapshot = HierarchySnapshot::clone(entry.value());
                snapshot.package_context = self
                    .package_of_loaded_file
                    .get(entry.key())
                    .filter(|packages| packages.len() == 1)
                    .and_then(|packages| {
                        packages
                            .iter()
                            .next()
                            .map(|package| package.name().to_string())
                    });
                (entry.key().clone(), snapshot)
            })
            .collect()
    }

    /// The identity namespace of the objects `uri` defines, kept for every
    /// later revision of the file; `None` before it is first indexed.
    pub fn source_namespace(&self, uri: &Url) -> Option<u64> {
        self.hierarchies_by_file
            .get(uri)
            .map(|snapshot| snapshot.source_namespace)
    }

    /// Whether `uri` is indexed, even when it could not be parsed.
    pub fn is_indexed(&self, uri: &Url) -> bool {
        self.loads_by_file.contains_key(uri)
    }

    /// Replace the navigation facts recorded for `uri` with those parsed from
    /// `text`, returning the files it loads and the user packages it imports.
    fn index_source(&self, uri: &Url, text: &str, knowledge_provider: &ObjectRegistry) -> Vec<Url> {
        let _timing = crate::telemetry::Timing::start(
            "workspace.index_file",
            serde_json::json!({"uri": uri, "source_bytes": text.len()}),
        );
        let Some(snapshot) = DocumentSnapshot::from_text_in_namespace(
            text.to_string(),
            knowledge_provider,
            Default::default(),
            self.source_namespace(uri),
        ) else {
            self.remove_file(uri);
            self.loads_by_file.insert(uri.clone(), Vec::new());
            return Vec::new();
        };
        self.index_snapshot(uri, &snapshot, knowledge_provider)
    }

    /// Records an existing document's facts without parsing or analyzing its source.
    pub fn index_snapshot(
        &self,
        uri: &Url,
        snapshot: &DocumentSnapshot,
        knowledge_provider: &ObjectRegistry,
    ) -> Vec<Url> {
        self.remove_file(uri);
        self.fragment_exports_by_file
            .insert(uri.clone(), snapshot.packages().fragment_exports().to_vec());
        let documentation = snapshot.package_documentation();
        self.documentation_keys_by_file.insert(
            uri.clone(),
            documentation
                .nodes()
                .iter()
                .flat_map(|node| node.keys.iter())
                .chain(documentation.undocumented())
                .cloned()
                .collect(),
        );
        self.tag_mentions_by_file.insert(
            uri.clone(),
            snapshot.package_documentation().tag_mentions().to_vec(),
        );
        self.hierarchies_by_file
            .insert(uri.clone(), Arc::new(HierarchySnapshot::new(snapshot, uri)));
        let initialization = snapshot
            .object_registry()
            .init_file()
            .files()
            .into_iter()
            .map(|file| file.uri().clone())
            .collect::<Vec<_>>();
        if !initialization.is_empty() {
            self.init_file_of_document
                .insert(uri.clone(), initialization);
        }
        let declarations = snapshot.packages().declarations().to_vec();
        if !declarations.is_empty() {
            self.declared_packages_by_file
                .insert(uri.clone(), declarations);
        }
        let mut loads = self.record_loaded_files(uri, snapshot);
        let fallback = self.fallback_sources.snapshot();
        loads.extend(imported_user_package_files(
            uri,
            snapshot,
            knowledge_provider,
            fallback.as_ref(),
        ));
        for import in snapshot.imported_packages() {
            loads.extend(
                self.declared_packages_by_file
                    .iter()
                    .filter(|entry| {
                        entry
                            .value()
                            .iter()
                            .any(|declaration| declaration.name == import.package)
                    })
                    .map(|entry| entry.key().clone()),
            );
        }
        if let Some(core) = fallback
            .as_ref()
            .and_then(|sources| sources.resolve_package_file(Macaulay2Conventions::CORE))
            .and_then(|path| Url::from_file_path(path).ok())
            .filter(|core| core != uri)
        {
            loads.push(core);
        }
        self.loads_by_file.insert(uri.clone(), loads.clone());
        let definitions = top_level_definitions(uri, snapshot);
        let implementations = top_level_implementations(snapshot);
        let method_declarations = top_level_method_declarations(snapshot);
        let pages = documentation_pages(uri, snapshot);
        let symbols = collect_workspace_symbols(snapshot, uri);
        if !symbols.is_empty() {
            self.symbols_by_file.insert(uri.clone(), symbols);
        }
        if definitions.is_empty()
            && implementations.is_empty()
            && method_declarations.is_empty()
            && pages.is_empty()
        {
            return loads;
        }
        let mut names = Vec::with_capacity(
            definitions.len() + implementations.len() + method_declarations.len() + pages.len(),
        );
        for (name, definition) in definitions {
            self.definitions_by_name
                .entry(name.clone())
                .or_default()
                .push(definition);
            names.push(name);
        }
        for (name, range, kind, requires_declaration) in implementations {
            let name = ObjectName::new(name);
            self.implementations_by_name
                .entry(name.clone())
                .or_default()
                .push(ImplementationLocation {
                    uri: uri.clone(),
                    range,
                    kind,
                    requires_declaration,
                });
            names.push(name);
        }
        for (name, range) in method_declarations {
            let name = ObjectName::new(name);
            self.method_declarations_by_name
                .entry(name.clone())
                .or_default()
                .push(Location::new(uri.clone(), range));
            names.push(name);
        }
        for (name, page) in pages {
            self.pages_by_name
                .entry(name.clone())
                .or_default()
                .push(page);
            names.push(name);
        }
        names.sort();
        names.dedup();
        self.names_by_file.insert(uri.clone(), names);
        loads
    }

    /// The existing files `snapshot` (the document `uri`) loads, resolved
    /// against the directory of `uri` as Macaulay2 resolves them against
    /// `currentFileDirectory`. A file loaded from inside a package's section
    /// is recorded as belonging to that package.
    fn record_loaded_files(&self, uri: &Url, snapshot: &DocumentSnapshot) -> Vec<Url> {
        let mut loaded_files = Vec::new();
        let search_paths = self
            .fallback_sources
            .snapshot()
            .as_ref()
            .map(SourceResolver::fallback_load_paths)
            .unwrap_or_default();
        for load in snapshot.file_loads() {
            let Some(loaded) = load
                .resolve(uri, &search_paths)
                .file()
                .cloned()
                .or_else(|| load.beside(uri).filter(|file| self.is_indexed(file)))
            else {
                continue;
            };
            if let Some(package) = self.package_at(uri, load.call) {
                self.package_of_loaded_file
                    .entry(loaded.clone())
                    .or_default()
                    .insert(package);
            }
            loaded_files.push(loaded);
        }
        self.file_loads_by_file
            .insert(uri.clone(), snapshot.file_loads().to_vec());
        loaded_files
    }

    /// Drop `uri` from the index, along with the package a loading file
    /// placed it in: what remains once it is deleted or moved away.
    pub fn forget_file(&self, uri: &Url) {
        self.remove_file(uri);
        self.package_of_loaded_file.remove(uri);
    }

    /// Where the indexed documentation writes the tag `key` in one of
    /// `roles`, as a page of `package` when one is given. A mention naming a
    /// package, `Macaulay2Doc :: ideal`, is in that package, any other in the
    /// package its file runs in.
    pub fn tag_locations_in(
        &self,
        package: Option<&ObjectName>,
        key: &str,
        roles: &[TagRole],
    ) -> Vec<Location> {
        let mut locations = Vec::new();
        for entry in &self.tag_mentions_by_file {
            for mention in entry.value() {
                let written = mention.subject.tag();
                let (owner, candidate) = written.qualified();
                if candidate == key
                    && roles.contains(&mention.role)
                    && package.is_none_or(|package| {
                        owner
                            .or_else(|| self.package_at(entry.key(), mention.range.start))
                            .as_ref()
                            == Some(package)
                    })
                {
                    locations.push(Location::new(entry.key().clone(), mention.range));
                }
            }
        }
        locations.sort_by(|left, right| {
            (left.uri.as_str(), left.range.start).cmp(&(right.uri.as_str(), right.range.start))
        });
        locations.dedup();
        locations
    }

    /// The files `uri` loads and the user packages it imports, as last indexed.
    pub fn loads_of(&self, uri: &Url) -> Vec<Url> {
        self.loads_by_file
            .get(uri)
            .map(|loads| loads.clone())
            .unwrap_or_default()
    }

    /// The indexed files at or under `path`.
    pub fn files_under(&self, path: &Path) -> Vec<Url> {
        self.loads_by_file
            .iter()
            .map(|entry| entry.key().clone())
            .filter(|file| file.to_file_path().is_ok_and(|file| file.starts_with(path)))
            .collect()
    }

    /// The indexed files with a load naming a file at or under `path`,
    /// whether or not one is there.
    pub fn loaders_under(&self, path: &Path) -> Vec<Url> {
        self.file_loads_by_file
            .iter()
            .filter(|entry| {
                entry.value().iter().any(|load| {
                    load.beside(entry.key())
                        .and_then(|file| file.to_file_path().ok())
                        .is_some_and(|file| file.starts_with(path))
                })
            })
            .map(|entry| entry.key().clone())
            .collect()
    }

    /// Every indexed file with its loads.
    pub fn file_loads(&self) -> Vec<(Url, Vec<FileLoad>)> {
        self.file_loads_by_file
            .iter()
            .map(|entry| (entry.key().clone(), entry.value().clone()))
            .collect()
    }

    /// Drop the facts recorded for `uri`, keeping the package a loading file
    /// placed it in, as when it is about to be indexed again.
    pub fn remove_file(&self, uri: &Url) {
        self.fragment_exports_by_file.remove(uri);
        self.documentation_keys_by_file.remove(uri);
        self.tag_mentions_by_file.remove(uri);
        self.hierarchies_by_file.remove(uri);
        self.loads_by_file.remove(uri);
        self.file_loads_by_file.remove(uri);
        self.symbols_by_file.remove(uri);
        self.declared_packages_by_file.remove(uri);
        self.init_file_of_document.remove(uri);
        let Some((_, names)) = self.names_by_file.remove(uri) else {
            return;
        };
        for name in names {
            let now_empty = if let Some(mut locations) = self.definitions_by_name.get_mut(&name) {
                locations.retain(|location| &location.uri != uri);
                locations.is_empty()
            } else {
                false
            };
            if now_empty {
                self.definitions_by_name.remove(&name);
            }
            let implementations_empty =
                if let Some(mut locations) = self.implementations_by_name.get_mut(&name) {
                    locations.retain(|location| &location.uri != uri);
                    locations.is_empty()
                } else {
                    false
                };
            if implementations_empty {
                self.implementations_by_name.remove(&name);
            }
            let declarations_empty =
                if let Some(mut declarations) = self.method_declarations_by_name.get_mut(&name) {
                    declarations.retain(|declaration| &declaration.uri != uri);
                    declarations.is_empty()
                } else {
                    false
                };
            if declarations_empty {
                self.method_declarations_by_name.remove(&name);
            }
            let pages_empty = if let Some(mut pages) = self.pages_by_name.get_mut(&name) {
                pages.retain(|page| &page.file != uri);
                pages.is_empty()
            } else {
                false
            };
            if pages_empty {
                self.pages_by_name.remove(&name);
            }
        }
    }

    /// Make the globals of the file `uri` known only in the documents whose
    /// sessions start with it, as those of an init file.
    pub fn add_init_file(&self, uri: &Url) {
        self.init_files.insert(uri.clone());
    }

    /// Whether `uri` is indexed as an init file.
    pub fn is_init_file(&self, uri: &Url) -> bool {
        self.init_files.contains(uri)
    }

    /// Every indexed file: the open documents and the files they load.
    pub fn indexed_file_uris(&self) -> Vec<Url> {
        self.loads_by_file
            .iter()
            .map(|entry| entry.key().clone())
            .collect()
    }

    /// The package whose private dictionary a global defined at `position`
    /// of `uri` lands in: the package whose section there contains it in a
    /// file declaring packages, the package loading the file otherwise.
    fn package_at(&self, uri: &Url, position: Position) -> Option<ObjectName> {
        let packages = self.packages_at(uri, position);
        (packages.len() == 1)
            .then(|| packages.into_iter().next())
            .flatten()
    }

    /// Packages in whose dictionary this position can execute. The set may
    /// have multiple members when different entry points include the same file.
    fn packages_at(&self, uri: &Url, position: Position) -> BTreeSet<ObjectName> {
        match self.declared_packages_by_file.get(uri) {
            Some(declarations) => declarations
                .iter()
                .find(|declaration| declaration.contains(position))
                .map(|declaration| declaration.name.clone())
                .into_iter()
                .collect(),
            None => self
                .package_of_loaded_file
                .get(uri)
                .map(|package| package.value().clone())
                .unwrap_or_default(),
        }
    }

    /// Whether a package owning `position` of `uri` exports its global
    /// `definition`, under its own name or a synonym, from any of its files.
    pub fn exports_definition(&self, uri: &Url, position: Position, definition: &str) -> bool {
        let packages = self.packages_at(uri, position);
        let exports = |export: &PackageExport| export.definition.name() == definition;
        self.declared_packages_by_file.iter().any(|declarations| {
            declarations.value().iter().any(|declaration| {
                packages.contains(&declaration.name) && declaration.exports.iter().any(exports)
            })
        }) || self.fragment_exports_by_file.iter().any(|fragment| {
            fragment.value().iter().any(|export| {
                exports(export)
                    && !self
                        .packages_at(fragment.key(), export.range.start)
                        .is_disjoint(&packages)
            })
        })
    }

    /// Whether `uri` is one of the files of `package`: the file declaring
    /// it, or a file loaded from inside its section.
    fn belongs_to_package(&self, uri: &Url, package: &ObjectName) -> bool {
        self.declared_packages_by_file
            .get(uri)
            .is_some_and(|declarations| {
                declarations
                    .iter()
                    .any(|declaration| &declaration.name == package)
            })
            || self
                .package_of_loaded_file
                .get(uri)
                .is_some_and(|loaded_into| loaded_into.value().contains(package))
    }

    /// Every export of `name` by an indexed package, with the file declaring
    /// the package.
    fn exports_named(&self, name: &str) -> Vec<IndexedExport> {
        self.declared_packages_by_file
            .iter()
            .flat_map(|declarations| {
                let uri = declarations.key().clone();
                declarations
                    .value()
                    .iter()
                    .filter_map(|declaration| {
                        declaration.export_named(name).map(|export| IndexedExport {
                            file: uri.clone(),
                            package: declaration.name.clone(),
                            export: export.clone(),
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// Whether `viewer` sees the global `name` defined at `range` of `uri`.
    fn is_visible(
        &self,
        viewer: WorkspaceViewer<'_>,
        name: &str,
        uri: &Url,
        range: TextRange,
    ) -> bool {
        if self.init_files.contains(uri) {
            return match viewer {
                WorkspaceViewer::Document(requester) => self
                    .init_file_of_document
                    .get(requester)
                    .is_some_and(|init_file| init_file.value().contains(uri)),
                WorkspaceViewer::PackageSession => false,
            };
        }
        if self.privacy == PackagePrivacy::Waived {
            return true;
        }
        if !Self::answers_for_itself(viewer, uri)
            && self
                .definitions_by_name
                .get(name)
                .is_some_and(|definitions| {
                    definitions.iter().any(|definition| {
                        &definition.uri == uri && definition.range == range && !definition.shared
                    })
                })
        {
            return false;
        }
        if let WorkspaceViewer::Document(requester) = viewer {
            if requester != uri
                && self
                    .import_context_limits(requester)
                    .get(uri)
                    .is_none_or(|limit| range.start > *limit)
            {
                return false;
            }
        }
        let owners = self.packages_at(uri, range.start);
        if owners.is_empty() {
            return true;
        }
        // `newPackage` binds the package's own name in `PackageDictionary`,
        // which every session sees.
        if owners.iter().any(|owner| owner.name() == name) {
            return true;
        }
        let is_member = match viewer {
            WorkspaceViewer::Document(requester) => owners
                .iter()
                .any(|owner| self.belongs_to_package(requester, owner)),
            WorkspaceViewer::PackageSession => false,
        };
        is_member
            || self.exports_named(name).iter().any(|indexed| {
                owners.contains(&indexed.package) && indexed.export.name.name() == name
            })
    }

    /// Whether `viewer`'s own analysis answers for the file `uri`.
    fn answers_for_itself(viewer: WorkspaceViewer<'_>, uri: &Url) -> bool {
        matches!(viewer, WorkspaceViewer::Document(requester) if requester == uri)
    }

    /// The definitions of `name` that `viewer` sees and `include` accepts. A
    /// name a package exports as a synonym resolves to the definitions of
    /// the global it stands for. An export entry itself only references its
    /// name: `export {"concentration"}` neither declares nor defines it, so
    /// navigation reaches `concentration = method()` in whichever file of the
    /// package binds it.
    fn locations(
        &self,
        name: &str,
        viewer: WorkspaceViewer<'_>,
        include: impl Fn(&DefLocation) -> bool,
    ) -> Vec<Location> {
        let defined_in = |definition: &str, package: Option<&ObjectName>| {
            self.definitions_by_name
                .get(definition)
                .map(|locations| {
                    locations
                        .iter()
                        .filter(|location| !Self::answers_for_itself(viewer, &location.uri))
                        .filter(|location| include(location))
                        .filter(|location| match package {
                            Some(package) => {
                                self.package_at(&location.uri, location.range.start)
                                    .as_ref()
                                    == Some(package)
                            }
                            None => self.is_visible(viewer, name, &location.uri, location.range),
                        })
                        .map(|location| Location::new(location.uri.clone(), location.range))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        let mut locations = defined_in(name, None);
        for indexed in self.exports_named(name) {
            if indexed.export.definition.name() != name
                && self.is_visible(viewer, name, &indexed.file, indexed.export.range)
            {
                locations.extend(defined_in(
                    indexed.export.definition.name(),
                    Some(&indexed.package),
                ));
            }
        }
        locations
    }

    /// The definition `viewer` sees of the global `name`, or of the global
    /// a package exports `name` as a synonym of.
    fn visible_definition(&self, name: &str, viewer: WorkspaceViewer<'_>) -> Option<DefLocation> {
        let definition_of = |definition: &str| {
            self.definitions_by_name
                .get(definition)
                .and_then(|locations| {
                    locations
                        .iter()
                        .filter(|location| !Self::answers_for_itself(viewer, &location.uri))
                        .find(|location| {
                            self.is_visible(viewer, definition, &location.uri, location.range)
                        })
                        .cloned()
                })
        };
        definition_of(name).or_else(|| {
            self.exports_named(name)
                .iter()
                .find_map(|IndexedExport { export, .. }| {
                    (export.definition.name() != name)
                        .then(|| definition_of(export.definition.name()))
                        .flatten()
                })
        })
    }

    /// The token type of the global `name` as `viewer` sees it; an exported
    /// name defined nowhere is the symbol the export creates.
    fn semantic_token_for(
        &self,
        name: &str,
        viewer: WorkspaceViewer<'_>,
    ) -> Option<M2SemanticToken> {
        self.visible_definition(name, viewer)
            .map(|definition| definition.semantic_token)
            .or_else(|| {
                (self.exports_named(name).iter().any(|indexed| {
                    self.is_visible(viewer, name, &indexed.file, indexed.export.range)
                }))
                .then(|| M2SemanticToken::new(M2SemanticTokenType::Symbol))
            })
    }

    /// The package defining the global `name` that `viewer` sees, or exporting
    /// it.
    fn defining_package_for(&self, name: &str, viewer: WorkspaceViewer<'_>) -> Option<ObjectName> {
        self.visible_definition(name, viewer)
            .and_then(|definition| self.package_at(&definition.uri, definition.range.start))
            .or_else(|| {
                self.exports_named(name)
                    .into_iter()
                    .find(|indexed| {
                        self.is_visible(viewer, name, &indexed.file, indexed.export.range)
                    })
                    .map(|export| export.package.clone())
            })
    }

    /// Where `viewer` sees the global function `name` implemented as `kind`, in
    /// file then source order. An installation needing a method declaration
    /// counts only when another file declares one.
    fn implementations_for(
        &self,
        name: &str,
        kind: ImplementationKind,
        viewer: WorkspaceViewer<'_>,
    ) -> Vec<Location> {
        let method_declarations = self
            .method_declarations_by_name
            .get(name)
            .map(|declarations| declarations.clone())
            .unwrap_or_default();
        let mut locations =
            self.implementations_by_name
                .get(name)
                .map_or_else(Vec::new, |locations| {
                    locations
                        .iter()
                        .filter(|location| {
                            !Self::answers_for_itself(viewer, &location.uri)
                                && location.kind == kind
                                && self.is_visible(viewer, name, &location.uri, location.range)
                                && (!location.requires_declaration
                                    || method_declarations
                                        .iter()
                                        .any(|declaration| declaration.uri != location.uri))
                        })
                        .map(|location| Location {
                            uri: location.uri.clone(),
                            range: location.range,
                        })
                        .collect::<Vec<_>>()
                });
        locations.sort_by(|left, right| {
            left.uri
                .as_str()
                .cmp(right.uri.as_str())
                .then_with(|| left.range.start.cmp(&right.range.start))
        });
        locations
    }

    /// Whether a file `viewer` sees, other than its own, declares `name` a
    /// method.
    fn has_method_declaration_for(&self, name: &str, viewer: WorkspaceViewer<'_>) -> bool {
        self.method_declarations_by_name
            .get(name)
            .is_some_and(|declarations| {
                declarations.iter().any(|declaration| {
                    !Self::answers_for_itself(viewer, &declaration.uri)
                        && self.is_visible(viewer, name, &declaration.uri, declaration.range)
                })
            })
    }
}

impl WorkspaceDocumentationKnowledge for WorkspaceIndex {
    fn documentation(&self, name: &str) -> Option<String> {
        let pages = self.pages_by_name.get(name)?;
        pages
            .iter()
            .min_by(|left, right| {
                left.directness()
                    .cmp(&right.directness())
                    .then_with(|| left.file.as_str().cmp(right.file.as_str()))
            })
            .map(|page| page.markdown.clone())
    }

    fn declaration_code(&self, name: &str, exclude: &Url) -> Option<String> {
        self.visible_definition(name, WorkspaceViewer::Document(exclude))?
            .code
    }
    fn tag_locations(
        &self,
        tag: &DocumentTag,
        viewer: &Url,
        position: Position,
        roles: &[TagRole],
    ) -> Vec<Location> {
        let (qualifier, key) = tag.qualified();
        let package = qualifier.or_else(|| self.package_at(viewer, position));
        self.tag_locations_in(package.as_ref(), key, roles)
    }
}

impl WorkspaceDocumentationKnowledge for WorkspaceView<'_> {
    fn documentation(&self, name: &str) -> Option<String> {
        match self {
            Self::Document(index) | Self::PackageSession(index) => index.documentation(name),
        }
    }

    fn declaration_code(&self, name: &str, exclude: &Url) -> Option<String> {
        let (index, viewer) = self.viewer(exclude);
        index.visible_definition(name, viewer)?.code
    }
    fn tag_locations(
        &self,
        tag: &DocumentTag,
        viewer: &Url,
        position: Position,
        roles: &[TagRole],
    ) -> Vec<Location> {
        match self {
            Self::Document(index) | Self::PackageSession(index) => {
                index.tag_locations(tag, viewer, position, roles)
            }
        }
    }
}

impl WorkspaceSymbolKnowledge for WorkspaceIndex {
    fn matching_symbols(&self, query: &str) -> Vec<WorkspaceSourceSymbol> {
        let query = query.to_lowercase();
        let mut symbols = self
            .symbols_by_file
            .iter()
            .flat_map(|symbols| symbols.value().clone())
            .filter(|symbol| symbol.name.name().to_lowercase().contains(&query))
            .collect::<Vec<_>>();
        symbols.sort_by(|left, right| {
            left.name
                .cmp(&right.name)
                .then_with(|| left.location.uri.as_str().cmp(right.location.uri.as_str()))
                .then_with(|| left.location.range.start.cmp(&right.location.range.start))
        });
        symbols
    }
}

impl WorkspaceImplementationKnowledge for WorkspaceIndex {
    fn implementations(
        &self,
        name: &str,
        kind: ImplementationKind,
        exclude: &Url,
    ) -> Vec<Location> {
        self.implementations_for(name, kind, WorkspaceViewer::Document(exclude))
    }

    fn has_method_declaration(&self, name: &str, exclude: &Url) -> bool {
        self.has_method_declaration_for(name, WorkspaceViewer::Document(exclude))
    }
}

impl WorkspaceDefinitionKnowledge for WorkspaceIndex {
    fn declarations(&self, name: &str, exclude: &Url) -> Vec<Location> {
        self.locations(name, WorkspaceViewer::Document(exclude), |location| {
            location.is_declaration
        })
    }

    fn definitions(&self, name: &str, exclude: &Url) -> Vec<Location> {
        self.locations(name, WorkspaceViewer::Document(exclude), |_| true)
    }

    fn type_definitions(&self, name: &str, exclude: &Url) -> Vec<Location> {
        self.locations(name, WorkspaceViewer::Document(exclude), |location| {
            location.semantic_token.token_type == M2SemanticTokenType::Type
        })
    }

    fn is_defined(&self, name: &str, exclude: &Url) -> bool {
        !self.definitions(name, exclude).is_empty()
    }

    fn semantic_token(&self, name: &str, exclude: &Url) -> Option<M2SemanticToken> {
        self.semantic_token_for(name, WorkspaceViewer::Document(exclude))
    }

    fn is_protected_export(&self, name: &str) -> bool {
        self.exports_named(name)
            .iter()
            .any(|indexed| indexed.export.access == ExportAccess::Protected)
    }

    fn defining_package(&self, name: &str, exclude: &Url) -> Option<ObjectName> {
        self.defining_package_for(name, WorkspaceViewer::Document(exclude))
    }

    fn package_at(&self, uri: &Url, position: Position) -> Option<ObjectName> {
        WorkspaceIndex::package_at(self, uri, position)
    }
}

impl WorkspaceView<'_> {
    /// Who the view answers for, given the document `exclude` asking.
    fn viewer<'a>(&'a self, exclude: &'a Url) -> (&'a WorkspaceIndex, WorkspaceViewer<'a>) {
        match self {
            Self::Document(index) => (index, WorkspaceViewer::Document(exclude)),
            Self::PackageSession(index) => (index, WorkspaceViewer::PackageSession),
        }
    }
}

/// For package-session code, `exclude` is the document holding it, whose
/// analysis does not answer for the session; the code sees that document like
/// any other file of its package, through the exports.
impl WorkspaceDefinitionKnowledge for WorkspaceView<'_> {
    fn declarations(&self, name: &str, exclude: &Url) -> Vec<Location> {
        let (index, viewer) = self.viewer(exclude);
        index.locations(name, viewer, |location| location.is_declaration)
    }

    fn definitions(&self, name: &str, exclude: &Url) -> Vec<Location> {
        let (index, viewer) = self.viewer(exclude);
        index.locations(name, viewer, |_| true)
    }

    fn type_definitions(&self, name: &str, exclude: &Url) -> Vec<Location> {
        let (index, viewer) = self.viewer(exclude);
        index.locations(name, viewer, |location| {
            location.semantic_token.token_type == M2SemanticTokenType::Type
        })
    }

    fn is_defined(&self, name: &str, exclude: &Url) -> bool {
        !self.definitions(name, exclude).is_empty()
    }

    fn semantic_token(&self, name: &str, exclude: &Url) -> Option<M2SemanticToken> {
        let (index, viewer) = self.viewer(exclude);
        index.semantic_token_for(name, viewer)
    }

    fn is_protected_export(&self, name: &str) -> bool {
        match self {
            Self::Document(index) | Self::PackageSession(index) => index.is_protected_export(name),
        }
    }

    fn defining_package(&self, name: &str, exclude: &Url) -> Option<ObjectName> {
        let (index, viewer) = self.viewer(exclude);
        index.defining_package_for(name, viewer)
    }

    fn package_at(&self, uri: &Url, position: Position) -> Option<ObjectName> {
        match self {
            Self::Document(index) | Self::PackageSession(index) => index.package_at(uri, position),
        }
    }
}

impl WorkspaceImplementationKnowledge for WorkspaceView<'_> {
    fn implementations(
        &self,
        name: &str,
        kind: ImplementationKind,
        exclude: &Url,
    ) -> Vec<Location> {
        let (index, viewer) = self.viewer(exclude);
        index.implementations_for(name, kind, viewer)
    }

    fn has_method_declaration(&self, name: &str, exclude: &Url) -> bool {
        let (index, viewer) = self.viewer(exclude);
        index.has_method_declaration_for(name, viewer)
    }
}

impl WorkspaceIndex {
    /// Every indexed installation of a method named `name`, whether or not its
    /// own file declares the method: for the library sources, the corpus
    /// already knows the name is a method function.
    pub fn method_installations(&self, name: &str) -> Vec<Location> {
        self.implementations_by_name
            .get(name)
            .map(|locations| {
                locations
                    .iter()
                    .filter(|location| location.kind == ImplementationKind::Method)
                    .map(|location| Location {
                        uri: location.uri.clone(),
                        range: location.range,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// The directory holding the file `uri`.
fn file_directory(uri: &Url) -> Option<PathBuf> {
    uri.to_file_path()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
}

/// The main files of the user packages `snapshot` (the document `uri`)
/// imports: a package the corpus does not know, found as `P.m2` in the
/// directory of `uri`. Macaulay2 searches its `path`, which starts with the
/// session's current directory, and a document's own directory is where its
/// session runs. Without a catalog, installed packages are resolved through
/// `fallback_sources` and analyzed in the same index.
fn imported_user_package_files(
    uri: &Url,
    snapshot: &DocumentSnapshot,
    knowledge_provider: &ObjectRegistry,
    fallback_sources: Option<&SourceResolver>,
) -> Vec<Url> {
    let Some(directory) = file_directory(uri) else {
        return Vec::new();
    };
    snapshot
        .imported_packages()
        .iter()
        .filter(|import| {
            knowledge_provider
                .catalog_package_id(&import.package)
                .is_none()
        })
        .filter_map(|import| {
            let local = directory.join(format!("{}.m2", import.package));
            if local.is_file() {
                Some(local)
            } else {
                fallback_sources
                    .and_then(|sources| sources.resolve_package_file(import.package.name()))
            }
        })
        .filter_map(|path| Url::from_file_path(path).ok())
        .collect()
}

/// Parse `text` and return its global-scope definitions as `(name, range)`,
/// where `range` is the definition site — the same range go-to-definition
/// returns for an in-file symbol.
/// The documentation pages of `snapshot` (the document `uri`), each filed
/// under every name its keys document.
fn documentation_pages(uri: &Url, snapshot: &DocumentSnapshot) -> Vec<(ObjectName, IndexedPage)> {
    snapshot
        .package_documentation()
        .nodes()
        .iter()
        .flat_map(|node| {
            node.keys.iter().filter_map(|key| {
                let name = key.subject.documented_name()?.clone();
                Some((
                    name,
                    IndexedPage {
                        file: uri.clone(),
                        key: key.subject.clone(),
                        markdown: node.markdown.clone(),
                    },
                ))
            })
        })
        .collect()
}

/// The global definitions of `snapshot`, the document `uri`, by name.
fn top_level_definitions(uri: &Url, snapshot: &DocumentSnapshot) -> Vec<(ObjectName, DefLocation)> {
    let knowledge = snapshot.object_registry();
    let analysis = snapshot.analysis();
    analysis
        .binding_states()
        .filter(|binding| binding.state.scope_idx == 0)
        .map(|binding| {
            let token = local_symbol_semantic_token(&binding, &knowledge);
            let definition = DefLocation {
                uri: uri.clone(),
                range: binding.state.span,
                semantic_token: if binding.state.is_ring_generator {
                    token.with_modifier(M2SemanticTokenModifier::Algebraic)
                } else {
                    token
                },
                is_declaration: binding.state.span == binding.range,
                shared: !binding.is_local(),
                code: snapshot.declaration_code(binding).map(str::to_string),
            };
            (binding.name.clone(), definition)
        })
        .collect()
}

/// The functions bound at the top level of `snapshot` and the methods it
/// installs there, sorted by name and position: each with its name, range,
/// kind, and whether it needs a method declaration elsewhere.
fn top_level_implementations(
    snapshot: &DocumentSnapshot,
) -> Vec<(String, TextRange, ImplementationKind, bool)> {
    let analysis = snapshot.analysis();
    let lambda_ranges = snapshot.lambda_value_ranges();
    let mut implementations = analysis
        .binding_states()
        .filter(|binding| binding.state.scope_idx == 0)
        .filter(|binding| {
            binding
                .state
                .value_range
                .is_some_and(|range| lambda_ranges.contains(&range))
        })
        .map(|binding| {
            (
                binding.name.name().to_string(),
                binding.state.span,
                ImplementationKind::Lambda,
                false,
            )
        })
        .collect::<Vec<_>>();

    implementations.extend(analysis.assignment_facts().iter().filter_map(|assignment| {
        if assignment.scope_idx != 0 {
            return None;
        }
        let AssignmentFactKind::MethodInstallation(id) = assignment.kind else {
            return None;
        };
        let installation = analysis.method_installation(id)?;
        if !installation.is_workspace_candidate() {
            return None;
        }
        Some((
            installation.method.head.name().name().to_string(),
            assignment.target_span,
            ImplementationKind::Method,
            !installation.takes_effect(),
        ))
    }));
    implementations.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.start.cmp(&right.1.start))
    });
    implementations.dedup();
    implementations
}

/// The names `snapshot` declares methods at its top level, with where.
fn top_level_method_declarations(snapshot: &DocumentSnapshot) -> Vec<(String, TextRange)> {
    let analysis = snapshot.analysis();
    let mut declarations = analysis
        .binding_states()
        .filter(|binding| binding.state.scope_idx == 0)
        .filter(|binding| {
            analysis
                .function_for_binding(*binding)
                .is_some_and(|function| function.is_method_function())
        })
        .map(|binding| (binding.name.name().to_string(), binding.state.span))
        .collect::<Vec<_>>();
    declarations.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.start.cmp(&right.1.start))
    });
    declarations.dedup();
    declarations
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object_registry::ObjectRegistry;

    #[test]
    fn indexes_and_looks_up_cross_file_definitions() {
        let builtins = ObjectRegistry::default();
        let index = WorkspaceIndex::default();
        let defs = Url::parse("file:///defs.m2").expect("uri");
        let main = Url::parse("file:///main.m2").expect("uri");

        index.index_file(
            &defs,
            "myHelper = x -> x + 1\nmyHelper = x -> x + 2\nGreeting = new Type of HashTable\n",
            &builtins,
        );

        index.index_file(&main, "load \"defs.m2\"\n", &builtins);
        let found = index.definitions("myHelper", &main);
        assert_eq!(found.len(), 2, "every reassignment should be indexed");
        assert_eq!(found[0].uri, defs);
        assert_eq!(index.declarations("myHelper", &main).len(), 1);
        assert!(
            !index.definitions("Greeting", &main).is_empty(),
            "Greeting type should be indexed"
        );
        // The current document is excluded (its live analysis is authoritative).
        assert!(index.definitions("myHelper", &defs).is_empty());

        // Re-indexing replaces; removal clears.
        index.index_file(&defs, "renamed = 1\n", &builtins);
        assert!(index.definitions("myHelper", &main).is_empty());
        assert_eq!(index.definitions("renamed", &main).len(), 1);
        index.remove_file(&defs);
        assert!(index.definitions("renamed", &main).is_empty());
    }

    #[test]
    fn imported_package_knowledge_classifies_workspace_definitions() {
        let corpus = concat!(
            "{\"kind\":\"meta\",\"default_loaded\":[\"Core\"]}\n",
            "{\"kind\":\"type\",\"name\":\"Type\",",
            "\"package\":\"$Core$Core\",\"class\":\"$Core$Type\",",
            "\"parent\":\"$Core$Thing\",\"ancestors\":[\"$Core$Thing\"]}\n",
            "{\"kind\":\"type\",\"name\":\"MethodFunction\",",
            "\"package\":\"$Core$Core\",\"class\":\"$Core$Type\",",
            "\"parent\":\"$Core$Function\",\"ancestors\":[\"$Core$Function\",\"$Core$Thing\"]}\n",
            "{\"kind\":\"methodFunction\",\"name\":\"packageType\",",
            "\"package\":\"$Pkg$Pkg\",\"class\":\"$Core$MethodFunction\",",
            "\"methods\":[{\"domain\":[\"$Core$ZZ\"],\"typicalValue\":\"$Core$Type\"}]}\n",
        );
        let knowledge = ObjectRegistry::load(corpus);
        let index = WorkspaceIndex::default();
        let definitions = Url::parse("file:///definitions.m2").unwrap();
        let reference = Url::parse("file:///reference.m2").unwrap();

        index.index_file(
            &definitions,
            "needsPackage \"Pkg\"\nGreeting = packageType 1\n",
            &knowledge,
        );

        index.index_file(&reference, "load \"definitions.m2\"\n", &knowledge);
        assert_eq!(
            index
                .semantic_token("Greeting", &reference)
                .map(|token| token.token_type),
            Some(M2SemanticTokenType::Type)
        );
    }

    #[test]
    fn a_package_shows_only_its_exports_outside_itself() {
        let builtins = ObjectRegistry::default();
        let index = WorkspaceIndex::default();
        let package = Url::parse("file:///Pkg.m2").expect("uri");
        let script = Url::parse("file:///script.m2").expect("uri");
        index.index_file(
            &package,
            concat!(
                "newPackage \"Pkg\"\n",
                "export {\"pub\", \"Syn\" => \"pub\", \"Flag\"}\n",
                "pub = x -> x\n",
                "priv = x -> x\n",
                "endPackage \"Pkg\"\n",
                "after = 1\n",
            ),
            &builtins,
        );

        index.index_file(&script, "needsPackage \"Pkg\"\n", &builtins);
        assert_eq!(index.definitions("pub", &script).len(), 1);
        assert!(index.definitions("priv", &script).is_empty());
        assert!(!index.is_defined("priv", &script));
        assert_eq!(
            index.definitions("Syn", &script),
            index.definitions("pub", &script),
            "a synonym resolves to the global it stands for"
        );
        assert!(
            index.definitions("Flag", &script).is_empty(),
            "an export entry only references its name"
        );
        assert_eq!(
            index
                .semantic_token("Flag", &script)
                .map(|token| token.token_type),
            Some(M2SemanticTokenType::Symbol)
        );
        assert_eq!(index.definitions("after", &script).len(), 1);

        let test_view = WorkspaceView::PackageSession(&index);
        assert_eq!(test_view.definitions("pub", &package).len(), 1);
        assert!(test_view.definitions("priv", &package).is_empty());
    }
}
