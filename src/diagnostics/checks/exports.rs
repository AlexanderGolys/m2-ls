//! The export occasion: diagnostics on the names a package's `export` and
//! `exportMutable` calls make public.
//!
//! `export "f"` makes a new symbol `f` of the package unless the package
//! already has one, and every session loading the package looks `f` up there
//! before the packages it loaded earlier. A name another package exports is
//! thus taken from it, and since forwarding another package's symbol is
//! `exportFrom`'s work, such an export is always a mistake.

use super::{DiagnosticSink, PackageContext};
use crate::diagnostics::{catalog, Finding};
use crate::macaulay2::Macaulay2Conventions;
use crate::object_registry::{ObjectName, ObjectRegistry};
use crate::source_package::PackageExport;

/// The names a package exports, checked against the names sessions give
/// their own variables and those of the packages most likely loaded with it.
pub(super) struct ExportedNames;

impl ExportedNames {
    /// Packages distributed with Macaulay2, none of them preloaded, that a
    /// session commonly loads: a curated list of the widely used ones, whose
    /// names a package should not take from its users.
    const POPULAR_PACKAGES: [&str; 26] = [
        "BernsteinSato",
        "Bertini",
        "BoijSoederberg",
        "CompleteIntersectionResolutions",
        "Cremona",
        "DGAlgebras",
        "EdgeIdeals",
        "FourTiTwo",
        "Graphs",
        "InvariantRing",
        "Matroids",
        "MonodromySolver",
        "MultiprojectiveVarieties",
        "NormalToricVarieties",
        "Normaliz",
        "NumericalAlgebraicGeometry",
        "PHCpack",
        "Posets",
        "RandomIdeals",
        "RationalMaps",
        "Schubert2",
        "SchurRings",
        "SimplicialComplexes",
        "SpectralSequences",
        "TestIdeals",
        "gfanInterface",
    ];

    /// Spawns the diagnostics on every export of the document, those of its
    /// package sections and those whose package a loader supplies.
    pub(super) fn spawn(context: &PackageContext, sink: &mut DiagnosticSink) {
        let packages = context.packages;
        let exports = packages
            .declarations()
            .iter()
            .flat_map(|declaration| {
                declaration
                    .exports
                    .iter()
                    .map(|export| (Some(&declaration.name), export))
            })
            .chain(
                packages
                    .fragment_exports()
                    .iter()
                    .map(|export| (None, export)),
            );
        for (owner, export) in exports {
            Self::single_letter(export, sink);
            Self::shadowing(context, owner, export, sink);
        }
    }

    /// Reports an export of a single letter; a lone operator symbol such as
    /// `∏` is no name a session gives its variables. `export` itself refuses
    /// an ASCII letter exported by its own name, matching it against
    /// `^[[:alpha:]]$`, but lets a synonym or another letter through.
    fn single_letter(export: &PackageExport, sink: &mut DiagnosticSink) {
        let name = export.name.name();
        let mut characters = name.chars();
        let Some(letter) = characters
            .next()
            .filter(|first| Macaulay2Conventions::starts_identifier(*first))
        else {
            return;
        };
        if characters.next().is_some() {
            return;
        }
        let (rule, consequence) = if letter.is_ascii_alphabetic() && !export.is_synonym() {
            (
                &catalog::SINGLE_LETTER_EXPORT_REFUSED,
                "Macaulay2 refuses to export a single letter by its own name, so loading the \
                 package stops here",
            )
        } else {
            (
                &catalog::SINGLE_LETTER_EXPORT,
                "exporting it takes it from every session loading the package",
            )
        };
        sink.spawn(
            rule,
            Finding::new(
                export.range,
                format!(
                    "`{name}` is a single letter, the kind of name sessions give their ring \
                     variables and locals; {consequence}. Use a descriptive name"
                ),
            ),
        );
    }

    /// Reports an export of a name a preloaded package or a popular one
    /// already exports.
    fn shadowing(
        context: &PackageContext,
        owner: Option<&ObjectName>,
        export: &PackageExport,
        sink: &mut DiagnosticSink,
    ) {
        let registry = context.knowledge;
        let name = export.name.name();
        let preloaded = registry.default_loaded().iter().map(String::as_str);
        let (rule, message) = if let Some(package) =
            Self::other_exporters(registry, owner, export, preloaded).next()
        {
            (
                &catalog::EXPORT_SHADOWS_PRELUDE,
                format!(
                    "`{name}` is already exported by `{package}`, which every session preloads; \
                     this export replaces `{package}`'s `{name}` in every session loading the \
                     package. Rename it, or install methods on `{package}`'s `{name}` without \
                     exporting it"
                ),
            )
        } else {
            let popular = Self::other_exporters(registry, owner, export, Self::POPULAR_PACKAGES)
                .collect::<Vec<_>>();
            let [first, ..] = popular.as_slice() else {
                return;
            };
            (
                &catalog::EXPORT_SHADOWS_PACKAGE,
                format!(
                    "`{name}` is already exported by `{}`; a session loading this package with \
                     one of those reaches only the `{name}` of the one it loaded last. Rename \
                     it, or forward theirs, as with `exportFrom_{first} {{\"{name}\"}}`",
                    popular.join("`, `")
                ),
            )
        };
        sink.spawn(rule, Finding::new(export.range, message));
    }

    /// Those of `packages` the catalog has exporting the name `export` makes
    /// public, other than `owner`, the exporting package itself, whose
    /// catalog entry the workspace may be the source of.
    fn other_exporters<'a>(
        registry: &'a ObjectRegistry,
        owner: Option<&'a ObjectName>,
        export: &'a PackageExport,
        packages: impl IntoIterator<Item = &'a str, IntoIter: 'a>,
    ) -> impl Iterator<Item = &'a str> + 'a {
        packages.into_iter().filter(move |package| {
            owner.is_none_or(|owner| owner.name() != *package)
                && registry.catalog_package_exports(&ObjectName::new(*package), &export.name)
        })
    }
}
