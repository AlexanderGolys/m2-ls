//! Diagnostics: what m2-ls reports, how it finds it, and how it publishes it.
//!
//! Every diagnostic is one [`DiagnosticRule`] value in the [`catalog`]: the
//! code, name, severity, and tags it is published under. [`collect`] inspects a
//! completed analysis on three occasions — each syntax node, each method
//! installation, and the whole document — and the checks run on each occasion
//! spawn [`M2Diagnostic`]s: a rule together with a [`Finding`] the check worded.
//! Settings filter those by code and [`publish_diagnostics`] sends the rest to
//! the client. Code actions recognize a diagnostic the client sends back by its
//! [`DiagnosticCode`] alone.
//!
//! # Codes
//!
//! A code is a category letter followed by two digits:
//!
//! | Letter | Category |
//! | --- | --- |
//! | `X` | malformed syntax or assignment structure |
//! | `S` | style and simplification hints |
//! | `E` | code Macaulay2 rejects or silently ignores when it runs |
//! | `T` | type errors found by inference |
//! | `D` | package documentation Macaulay2 rejects or warns about |
//!
//! Users write codes and names in their settings, so neither ever changes, and
//! a removed diagnostic's code is never reused: `E07` belonged to the
//! `missing-output-cell` warning, removed in 1.1.0, and `E05` to the
//! `protect-assigned-symbol` hint, removed after 1.2.0 because protecting a
//! name's current value is often intended.

pub mod catalog;
mod checks;
pub mod rewrites;
pub mod suppression;

pub use checks::{collect, collect_located, DiagnosticInputs, LiveUpdate};

use std::fmt::Display;

use serde::{Deserialize, Deserializer};
use tower_lsp::lsp_types::{
    Diagnostic, DiagnosticRelatedInformation, DiagnosticSeverity, DiagnosticTag, Location,
    NumberOrString, Range as TextRange, Url,
};
use tower_lsp::Client;

use crate::analysis::{MethodDeclarationOption, MethodOptionSlot};
use crate::document::DocumentSnapshot;
use crate::object_registry::ObjectName;
use crate::package_index::{PackageImportSlot, SourceResolver};
use crate::settings::DiagnosticSettings;
use crate::source_package::PackageExport;
use crate::workspace_index::WorkspaceIndex;

/// The stable code a diagnostic is published under, such as `S02`. Only the
/// [`catalog`] creates codes, so every code names a registered diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DiagnosticCode(&'static str);

/// The stable kebab-case name of a diagnostic, such as `"unused-binding"`.
type DiagnosticName = &'static str;

/// One diagnostic m2-ls can report: the code, name, severity, and tags it is
/// published under. Every rule is a value in the [`catalog`].
#[derive(Debug)]
pub struct DiagnosticRule {
    /// The code this diagnostic is published under.
    pub code: DiagnosticCode,
    /// The name users may write instead of the code.
    name: DiagnosticName,
    /// How prominently clients display this diagnostic.
    severity: DiagnosticSeverity,
    /// How clients render the flagged source, such as fading unnecessary code.
    tags: &'static [DiagnosticTag],
}

impl DiagnosticCode {
    /// The diagnostic a user names in their settings, by code or by name.
    ///
    /// ```ignore
    /// assert_eq!(DiagnosticCode::from_selector("S02"), Some(UNUSED_BINDING.code));
    /// assert_eq!(DiagnosticCode::from_selector("unused-binding"), Some(UNUSED_BINDING.code));
    /// assert_eq!(DiagnosticCode::from_selector("E07"), None);
    /// ```
    pub fn from_selector(selector: &str) -> Option<Self> {
        catalog::RULES
            .iter()
            .find(|rule| selector == rule.code.0 || selector == rule.name)
            .map(|rule| rule.code)
    }
}

/// A settings entry naming a diagnostic, by code or by name.
impl<'de> Deserialize<'de> for DiagnosticCode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let selector = String::deserialize(deserializer)?;
        Self::from_selector(&selector)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown diagnostic `{selector}`")))
    }
}

impl DiagnosticCode {
    /// The code as written, such as `S02`.
    pub fn as_str(self) -> &'static str {
        self.0
    }

    /// The code of a diagnostic a client sends back with a code-action
    /// request; `None` for diagnostics another server published.
    pub fn from_lsp(diagnostic: &Diagnostic) -> Option<Self> {
        let NumberOrString::String(code) = diagnostic.code.as_ref()? else {
            return None;
        };
        Self::from_selector(code)
    }

    /// Whether the diagnostic says the grammar cannot parse the source, as
    /// opposed to what parsed source means.
    pub fn is_parse_failure(self) -> bool {
        self == catalog::SYNTAX_ERROR.code || self == catalog::MISSING_NODE.code
    }

    /// Every registered code, in registration order.
    #[cfg(test)]
    pub fn registered() -> impl Iterator<Item = Self> {
        catalog::RULES.iter().map(|rule| rule.code)
    }
}

/// A location elsewhere in the same document that explains a finding, such as
/// the definition the finding is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelatedNote {
    /// The span the note points at.
    pub range: TextRange,
    /// What that span contributes to the finding.
    pub message: String,
}

/// A source edit resolving a finding, offered as its quick fix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindingFix {
    /// What the edit does, shown as the quick fix's title.
    pub title: String,
    /// The span the edit replaces.
    pub range: TextRange,
    /// The text replacing the span.
    pub replacement: String,
}

impl FindingFix {
    /// The fix importing `package` at `slot`.
    pub fn import(slot: &PackageImportSlot, package: &str) -> Self {
        Self {
            title: format!("Import `{package}`"),
            range: slot.range,
            replacement: slot.written(package),
        }
    }
}

/// What a check reports: the span it flags, the explanation, the related
/// locations behind it, and the edits fixing it that the check knows, the
/// preferred one first. The check's diagnostic supplies everything else.
///
/// ```ignore
/// let finding = Finding::new(range, "`protect x` evaluates the current value of `x`")
///     .with_note(binding.range, "`x` is bound here");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// The source span the client underlines.
    pub range: TextRange,
    /// The explanation shown to the reader, ideally stating the fix.
    pub message: String,
    /// Locations that explain the finding.
    pub notes: Vec<RelatedNote>,
    /// The edits fixing the finding, each offered as a quick fix; the first
    /// is the preferred one, which "Fix all in file" applies.
    pub fixes: Vec<FindingFix>,
}

impl Finding {
    /// A finding covering `range`, worded by `message`, with no related notes.
    pub fn new(range: TextRange, message: impl Into<String>) -> Self {
        Self {
            range,
            message: message.into(),
            notes: Vec::new(),
            fixes: Vec::new(),
        }
    }

    /// The finding, also fixed by replacing `range` with `replacement`.
    pub fn with_fix(
        mut self,
        title: impl Into<String>,
        range: TextRange,
        replacement: impl Into<String>,
    ) -> Self {
        self.fixes.push(FindingFix {
            title: title.into(),
            range,
            replacement: replacement.into(),
        });
        self
    }

    /// The finding, also fixed by writing `option => value` into the
    /// `method(...)` call declaring `method`, when that call has a `slot`
    /// for it: `method()` does, the unbracketed `method List` does not.
    pub fn with_declared_option(
        self,
        method: impl Display,
        slot: Option<MethodOptionSlot>,
        option: MethodDeclarationOption,
        value: &ObjectName,
    ) -> Self {
        let Some(slot) = slot else {
            return self;
        };
        self.with_fix(
            format!("Declare `{} => {value}` on `{method}`", option.name()),
            slot.at,
            slot.written(option, value),
        )
    }

    /// The finding, also fixed by each of `fixes`, after the fixes it has.
    pub fn with_fixes(mut self, fixes: impl IntoIterator<Item = FindingFix>) -> Self {
        self.fixes.extend(fixes);
        self
    }

    /// The finding, additionally pointing at `range` for the reason `message`.
    pub fn with_note(mut self, range: TextRange, message: impl Into<String>) -> Self {
        self.notes.push(RelatedNote {
            range,
            message: message.into(),
        });
        self
    }
}

/// A finding spawned under a rule, ready to be filtered by settings and
/// published.
#[derive(Debug, Clone)]
pub struct M2Diagnostic {
    /// The rule this finding belongs to.
    pub rule: &'static DiagnosticRule,
    /// What the spawning check found.
    pub finding: Finding,
}

impl M2Diagnostic {
    /// Warns at the export string of a public symbol without a documentation key.
    pub fn undocumented_export(export: &PackageExport) -> Self {
        let name = export.name.name();
        Self {
            rule: &catalog::UNDOCUMENTED_EXPORT,
            finding: Finding::new(
                export.range,
                format!(
                    "`{name}` is exported but not documented; document it with `Key` `{name}`, \
                 or list it in `undocumented {{…}}`"
                ),
            ),
        }
    }

    /// The finding as published to clients for the document at `uri`, under
    /// its rule's code, name, severity, and tags.
    ///
    /// ```ignore
    /// let finding = Finding::new(range, "Unused variable total");
    /// let published = M2Diagnostic { rule: &UNUSED_BINDING, finding }.to_lsp(&uri);
    /// assert_eq!(published.code, Some(NumberOrString::String("S02".to_string())));
    /// assert_eq!(published.source.as_deref(), Some("unused-binding"));
    /// ```
    pub fn to_lsp(&self, uri: &Url) -> Diagnostic {
        let rule = self.rule;
        Diagnostic {
            range: self.finding.range,
            severity: Some(rule.severity),
            code: Some(NumberOrString::String(rule.code.0.to_string())),
            source: Some(rule.name.to_string()),
            message: self.finding.message.clone(),
            related_information: (!self.finding.notes.is_empty()).then(|| {
                self.finding
                    .notes
                    .iter()
                    .map(|note| DiagnosticRelatedInformation {
                        location: Location::new(uri.clone(), note.range),
                        message: note.message.clone(),
                    })
                    .collect()
            }),
            tags: (!rule.tags.is_empty()).then(|| rule.tags.to_vec()),
            ..Default::default()
        }
    }
}

/// The findings of the document at `uri` that the user's settings allow,
/// converted for publication, using package-wide export coverage when `workspace`
/// is available: its analysis findings, then those of its
/// location, with the files it names looked up in `sources`.
pub fn visible_diagnostics(
    document: &DocumentSnapshot,
    uri: &Url,
    settings: &DiagnosticSettings,
    sources: &SourceResolver,
    workspace: Option<&WorkspaceIndex>,
) -> Vec<Diagnostic> {
    let mut located = collect_located(document, uri, sources);
    if !document.properties().primary_code {
        if let Some(workspace) = workspace {
            located.extend(workspace.undocumented_exports(uri));
        }
    }
    document
        .diagnostics()
        .iter()
        .filter(|diagnostic| {
            workspace.is_none() || diagnostic.rule.code != catalog::UNDOCUMENTED_EXPORT.code
        })
        .chain(&located)
        .filter(|diagnostic| settings.publishes(diagnostic.rule.code))
        .filter(|diagnostic| !document.diagnostic_suppressions().suppresses(diagnostic))
        .map(|diagnostic| {
            let mut published = diagnostic.to_lsp(uri);
            published.severity = published
                .severity
                .map(|severity| settings.published_severity(diagnostic.rule.code, severity));
            published
        })
        .collect()
}

/// Publishes the document's visible findings to the client, replacing any it
/// published for `uri` before.
pub async fn publish_diagnostics(
    client: &Client,
    uri: Url,
    document: &DocumentSnapshot,
    settings: &DiagnosticSettings,
    sources: &SourceResolver,
    version: Option<i32>,
    workspace: &WorkspaceIndex,
) {
    let diagnostics = visible_diagnostics(document, &uri, settings, sources, Some(workspace));
    crate::usage_log::diagnostics(&uri, document.text(), &diagnostics);
    client.publish_diagnostics(uri, diagnostics, version).await;
}

#[cfg(test)]
mod tests {
    use super::catalog::{INSTALL_CODOMAIN_MISMATCH, INSTALL_NO_EFFECT, UNUSED_BINDING};
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn codes_follow_the_category_scheme_and_codes_and_names_are_unique() {
        let mut codes = HashSet::new();
        let mut names = HashSet::new();
        for rule in catalog::RULES {
            let code = rule.code.0;
            assert!(
                matches!(
                    code.as_bytes(),
                    [b'X' | b'S' | b'E' | b'T' | b'D', b'0'..=b'9', b'0'..=b'9']
                ),
                "invalid diagnostic code `{code}`"
            );
            assert!(codes.insert(code), "duplicate diagnostic code");
            assert!(names.insert(rule.name), "duplicate diagnostic name");
        }
    }

    #[test]
    fn selectors_accept_only_registered_codes_and_names() {
        assert_eq!(
            DiagnosticCode::from_selector("E01"),
            Some(INSTALL_NO_EFFECT.code)
        );
        assert_eq!(
            DiagnosticCode::from_selector("install-codomain-mismatch"),
            Some(INSTALL_CODOMAIN_MISMATCH.code)
        );
        assert_eq!(DiagnosticCode::from_selector("E00"), None);
        assert_eq!(DiagnosticCode::from_selector("E07"), None);
        assert_eq!(DiagnosticCode::from_selector("if-condition-type"), None);
    }

    #[test]
    fn publication_carries_the_rules_tags_and_the_findings_notes() {
        let uri = Url::parse("file:///notes.m2").unwrap();
        let range = TextRange::default();
        let published = M2Diagnostic {
            rule: &UNUSED_BINDING,
            finding: Finding::new(range, "Unused variable total").with_note(range, "bound here"),
        }
        .to_lsp(&uri);

        assert_eq!(published.tags, Some(vec![DiagnosticTag::UNNECESSARY]));
        let related = published
            .related_information
            .expect("the note is published");
        assert_eq!(related[0].location.uri, uri);
        assert_eq!(related[0].message, "bound here");
    }
}
