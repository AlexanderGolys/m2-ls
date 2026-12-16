//! Conversion of indexed builtin records into LSP-facing hover and symbol data.

use std::collections::HashSet;

use m2_syn::Token;
use tower_lsp::lsp_types::Hover;

use crate::analysis::CallSignatureFacts;
use crate::analysis::MethodOptions;
use crate::builtin_index::{CallableKind, MethodSignature, OperatorInfo, Record};
use crate::capabilities::hover::layout::HoverLayout;
use crate::macaulay2::Macaulay2Conventions;
use crate::node_metadata::matches_token;
use crate::object_registry::{ObjectId, TypeId};
use crate::object_registry::{ObjectKnowledge, ObjectName, ObjectRegistry, ObjectRegistryView};
use crate::semantic_token::{semantic_token_from_knowledge, M2SemanticToken, M2SemanticTokenType};
use crate::typesystem::{InferredType, TypeKnowledge};

/// The most callables a hover names among those an option belongs to, or
/// whose option a value is.
const OPTION_ROLE_LIMIT: usize = 8;

/// The list items of a published documentation page stating facts a hover
/// shows above it.
const PUBLISHED_FACT_PREFIXES: [&str; 5] = [
    "- **Package:**",
    "- **Class:**",
    "- **Aliases:**",
    "- **Protected:**",
    "- **Result type:**",
];

/// The tag of a callable receiving its arguments as one sequence.
const RECEIVES_SEQUENCE_TAG: &str = "receives one sequence";

/// The languages a published documentation page tags Macaulay2 code with.
const PUBLISHED_CODE_LANGUAGES: [&str; 2] = ["macaulay2", "m2"];

/// One callable signature after indexed type and documentation facts are
/// prepared for LSP presentation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSignature {
    /// Input type names forming this displayed method signature.
    pub signature: Vec<ObjectName>,
    /// Known result types attached to the displayed signature.
    pub output_types: Vec<ObjectName>,
}

/// Indexed queries used by hover, completion, navigation, and signature help.
pub trait LspKnowledge: TypeKnowledge {
    /// Looks up a visible object together with its owning package name.
    fn get_record_with_package(&self, name: &ObjectName) -> Option<(String, &Record)>;

    /// Visible object names matching a prefix up to the requested result count.
    fn records_with_prefix(&self, prefix: &str, limit: usize) -> Vec<(String, &Record)>;

    /// Known package names matching a prefix up to the result limit.
    fn package_names_with_prefix(&self, prefix: &str, limit: usize) -> Vec<String>;

    /// Resolved method signatures supplied by the object's documentation.
    fn documented_signatures(&self, record: &Record) -> Vec<ResolvedSignature>;

    /// Installed signatures not already represented by documented methods.
    fn undocumented_installed_methods(&self, record: &Record) -> Vec<MethodSignature>;

    /// Callable names whose documentation mentions the specified option.
    fn option_usage_names(&self, option_name: &str, limit: usize) -> Vec<String>;

    /// Callable names documenting the specified option value.
    fn option_value_usage_names(&self, value_name: &str, limit: usize) -> Vec<String>;

    /// Rendered documentation for a visible object, when available.
    fn doc_markdown(&self, name: &ObjectName) -> Option<String>;

    /// Packages currently visible through this knowledge view.
    fn loaded_packages(&self) -> Vec<ObjectName>;
}

/// The installed signatures that apply at one call site: the one the
/// argument types pin, or those they leave possible. Those the argument types
/// rule out do not describe the call.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SignatureUsage {
    /// The single applicable signature, when selection is unambiguous.
    pub pinned: Option<ResolvedSignature>,
    /// Candidates remaining compatible with the available evidence.
    pub possible: Vec<ResolvedSignature>,
}

impl ObjectRegistry {
    /// Rendered documentation for a visible object, when available.
    pub fn doc_markdown(&self, name: &ObjectName) -> Option<&str> {
        self.get_record(name)?.markdown()
    }

    /// Callable names whose documentation mentions the specified option.
    pub fn option_usage_names(&self, option_name: &str, limit: usize) -> Vec<String> {
        option_usage_names(self, self.records_by_precedence(), option_name, limit)
    }

    /// Callable names documenting the specified option value.
    pub fn option_value_usage_names(&self, value_name: &str, limit: usize) -> Vec<String> {
        if limit == 0 {
            return Vec::new();
        }

        let value_name = self
            .get_record(&ObjectName::new(value_name))
            .map_or_else(|| ObjectName::new(value_name), |record| record.name.clone());
        self.option_facts()
            .option_value_usages
            .get(&value_name)
            .into_iter()
            .flat_map(|usages| usages.iter())
            .filter(|usage| self.get_record(&usage.callable).is_some())
            .map(|usage| format!("{}.{}", usage.callable, usage.option))
            .take(limit)
            .collect()
    }

    /// Resolved method signatures supplied by the object's documentation.
    pub fn documented_signatures(&self, record: &Record) -> Vec<ResolvedSignature> {
        documented_signatures(self, record)
    }

    /// Installed signatures not already represented by documented methods.
    pub fn undocumented_installed_methods(&self, record: &Record) -> Vec<MethodSignature> {
        undocumented_installed_methods(record)
    }
}

/// Usage from facts used to render the resolved callable signature.
pub fn signature_usage_from_facts(
    knowledge: &(impl TypeKnowledge + ?Sized),
    record: &Record,
    facts: &CallSignatureFacts,
) -> Option<SignatureUsage> {
    let callable = record.callable()?;
    let mut possible = facts
        .possible
        .iter()
        .filter_map(|method| resolved_method_signature(knowledge, record, callable, method))
        .collect::<Vec<_>>();
    dedup_resolved_signatures(&mut possible);
    let pinned = facts
        .pinned
        .as_ref()
        .and_then(|method| resolved_method_signature(knowledge, record, callable, method));

    (pinned.is_some() || !possible.is_empty()).then_some(SignatureUsage { pinned, possible })
}

/// Method signature after resolving the available source and catalog identities.
fn resolved_method_signature(
    knowledge: &(impl TypeKnowledge + ?Sized),
    record: &Record,
    callable: &crate::builtin_index::CallableInfo,
    method: &MethodSignature,
) -> Option<ResolvedSignature> {
    let mut signature = Vec::with_capacity(method.domain.len() + 1);
    signature.push(record.name.clone());
    signature.extend(
        method
            .domain
            .iter()
            .map(|object_id| {
                knowledge
                    .object(object_id)
                    .map(|record| record.name.clone())
            })
            .collect::<Option<Vec<_>>>()?,
    );
    let output_types = callable
        .effective_codomain(method)
        .and_then(|(codomain, _)| Some(vec![knowledge.type_name(codomain)?.clone()]))
        .unwrap_or_default();
    Some(ResolvedSignature {
        signature,
        output_types,
    })
}

/// Resolve a record's method signatures without consulting a name index.
fn documented_signatures(
    knowledge: &(impl TypeKnowledge + ?Sized),
    record: &Record,
) -> Vec<ResolvedSignature> {
    let Some(callable) = record.callable() else {
        return Vec::new();
    };
    let mut signatures = callable
        .methods
        .iter()
        .filter_map(|method| resolved_method_signature(knowledge, record, callable, method))
        .filter(|signature| !signature.output_types.is_empty())
        .collect::<Vec<_>>();

    if signatures.is_empty() {
        if let Some(codomain) = callable
            .typical_value
            .as_ref()
            .and_then(|type_id| knowledge.type_name(type_id))
        {
            signatures.push(ResolvedSignature {
                signature: vec![record.name.clone()],
                output_types: vec![codomain.clone()],
            });
        }
    }

    signatures
}

impl LspKnowledge for ObjectRegistry {
    fn get_record_with_package(&self, name: &ObjectName) -> Option<(String, &Record)> {
        let record = ObjectRegistry::get_record(self, name)?;
        let package = self.package_name(&record.package)?.to_string();
        Some((package, record))
    }

    fn records_with_prefix(&self, prefix: &str, limit: usize) -> Vec<(String, &Record)> {
        visible_records(self.records_by_precedence(), prefix, limit)
            .into_iter()
            .map(|record| {
                let package = self.package_name(&record.package).unwrap_or("Core");
                (package.to_string(), record)
            })
            .collect()
    }

    fn package_names_with_prefix(&self, prefix: &str, limit: usize) -> Vec<String> {
        ObjectRegistry::package_names_with_prefix(self, prefix, limit)
    }

    fn documented_signatures(&self, record: &Record) -> Vec<ResolvedSignature> {
        ObjectRegistry::documented_signatures(self, record)
    }

    fn undocumented_installed_methods(&self, record: &Record) -> Vec<MethodSignature> {
        ObjectRegistry::undocumented_installed_methods(self, record)
    }

    fn option_usage_names(&self, option_name: &str, limit: usize) -> Vec<String> {
        ObjectRegistry::option_usage_names(self, option_name, limit)
    }

    fn option_value_usage_names(&self, value_name: &str, limit: usize) -> Vec<String> {
        ObjectRegistry::option_value_usage_names(self, value_name, limit)
    }

    fn doc_markdown(&self, name: &ObjectName) -> Option<String> {
        ObjectRegistry::doc_markdown(self, name).map(str::to_string)
    }

    fn loaded_packages(&self) -> Vec<ObjectName> {
        self.loaded_packages_at(pos_max!())
    }
}

impl LspKnowledge for ObjectRegistryView<'_> {
    fn get_record_with_package(&self, name: &ObjectName) -> Option<(String, &Record)> {
        let record = self.get_record(name)?;
        let package = self.package_name(&record.package)?.to_string();
        Some((package, record))
    }

    fn records_with_prefix(&self, prefix: &str, limit: usize) -> Vec<(String, &Record)> {
        visible_records(self.records_by_precedence(), prefix, limit)
            .into_iter()
            .map(|record| {
                let package = self.package_name(&record.package).unwrap_or("Core");
                (package.to_string(), record)
            })
            .collect()
    }

    fn package_names_with_prefix(&self, prefix: &str, limit: usize) -> Vec<String> {
        ObjectRegistryView::package_names_with_prefix(self, prefix, limit)
    }

    fn documented_signatures(&self, record: &Record) -> Vec<ResolvedSignature> {
        documented_signatures(self, record)
    }

    fn undocumented_installed_methods(&self, record: &Record) -> Vec<MethodSignature> {
        undocumented_installed_methods(record)
    }

    fn option_usage_names(&self, option_name: &str, limit: usize) -> Vec<String> {
        option_usage_names(self, self.records_by_precedence(), option_name, limit)
    }

    fn option_value_usage_names(&self, value_name: &str, limit: usize) -> Vec<String> {
        let value = self
            .get_record(&ObjectName::new(value_name))
            .map_or_else(|| ObjectName::new(value_name), |record| record.name.clone());
        self.option_facts()
            .option_value_usages
            .get(&value)
            .into_iter()
            .flat_map(|usages| usages.iter())
            .filter(|usage| self.get_record(&usage.callable).is_some())
            .map(|usage| format!("{}.{}", usage.callable, usage.option))
            .take(limit)
            .collect()
    }

    fn doc_markdown(&self, name: &ObjectName) -> Option<String> {
        self.get_record(name)?.markdown().map(str::to_string)
    }

    fn loaded_packages(&self) -> Vec<ObjectName> {
        ObjectRegistryView::loaded_packages(self)
    }
}

/// Records available under the current source position and import context.
fn visible_records<'a>(
    records: impl Iterator<Item = &'a Record>,
    prefix: &str,
    limit: usize,
) -> Vec<&'a Record> {
    visible_records_matching(records, prefix, limit, true)
}

/// Records matching available under the current source position and import context.
fn visible_records_matching<'a>(
    records: impl Iterator<Item = &'a Record>,
    query: &str,
    limit: usize,
    prefix: bool,
) -> Vec<&'a Record> {
    if limit == 0 {
        return Vec::new();
    }
    let folded = query.to_lowercase();
    let mut seen = HashSet::new();
    records
        .filter(|record| {
            let name = record.name.name();
            if prefix {
                name.starts_with(query)
            } else {
                name.to_lowercase().contains(&folded)
            }
        })
        .filter(|record| seen.insert(record.name.name()))
        .take(limit)
        .collect()
}

/// Callable names whose documentation mentions the specified option.
fn option_usage_names<'a>(
    knowledge: &(impl TypeKnowledge + ?Sized),
    records: impl Iterator<Item = &'a Record>,
    option_name: &str,
    limit: usize,
) -> Vec<String> {
    if limit == 0 {
        return Vec::new();
    }
    let option_name = knowledge
        .get_record(&ObjectName::new(option_name))
        .map_or_else(
            || ObjectName::new(option_name),
            |record| record.name.clone(),
        );
    records
        .filter(|record| {
            record.callable().is_some_and(|callable| {
                callable
                    .options
                    .iter()
                    .any(|option| option.name == option_name)
            })
        })
        .map(|record| record.name.name().to_string())
        .take(limit)
        .collect()
}

/// Installed signatures not already represented by documented methods.
fn undocumented_installed_methods(record: &Record) -> Vec<MethodSignature> {
    let Some(callable) = record.callable() else {
        return Vec::new();
    };
    callable
        .methods
        .iter()
        .filter(|method| callable.effective_codomain(method).is_none())
        .cloned()
        .collect()
}

/// Removes duplicate resolved signatures while preserving presentation order.
fn dedup_resolved_signatures(signatures: &mut Vec<ResolvedSignature>) {
    let mut seen = HashSet::new();
    signatures.retain(|signature| {
        seen.insert((signature.signature.clone(), signature.output_types.clone()))
    });
}

/// The hover of `record`, an object of `package`: its signature at the
/// hovered call `usage` (or its name), what it is, everything the catalog
/// records of it — class, ancestors, package, aliases, source, typical value,
/// options, operator forms, the callables it is an option or option value
/// of — its signatures, those still possible for the call when there is one,
/// and its documentation as Macaulay2 publishes it.
pub fn record_hover_with_package_and_usage(
    record: &Record,
    package: Option<&str>,
    knowledge: &(impl LspKnowledge + ?Sized),
    usage: Option<&SignatureUsage>,
) -> Hover {
    let operator_info = record.operator_info();
    let callable = record.callable();
    let pinned = usage.and_then(|usage| usage.pinned.as_ref());
    let code = pinned.map_or_else(
        || record.name.name().to_string(),
        |signature| signature_code(signature, operator_info),
    );
    let mut token = semantic_token_from_knowledge(knowledge, record.name.name())
        .unwrap_or_else(|| M2SemanticToken::new(M2SemanticTokenType::Variable));
    if let Some(callable) = callable {
        token.token_type = match callable.kind {
            CallableKind::Function => M2SemanticTokenType::Function,
            CallableKind::MethodFunction => M2SemanticTokenType::Method,
            CallableKind::Operator(_) => M2SemanticTokenType::Operator,
        };
    }
    let signatures = match usage {
        Some(usage) => usage
            .possible
            .iter()
            .map(|signature| signature_code(signature, operator_info))
            .collect(),
        None => record_signature_codes(record, knowledge),
    };
    let signatures_title = match (usage, pinned) {
        (None, _) => "Methods",
        (Some(_), None) => "Possible for this call",
        (Some(_), Some(_)) => "Also possible for this call",
    };
    HoverLayout::new(code)
        .with_tags(token.descriptions())
        .with_tags(
            callable
                .filter(|callable| callable.receives_sequence)
                .map(|_| RECEIVES_SEQUENCE_TAG),
        )
        .with_field("class", Some(HoverLayout::inline_code(&record.class)))
        .with_chain(
            "parent",
            knowledge
                .type_id(&record.id)
                .map(|type_id| knowledge.ancestor_names(&type_id))
                .unwrap_or_default(),
        )
        .with_field("package", package.map(HoverLayout::inline_code))
        .with_names("aliases", alias_names(record, package))
        .with_names(
            "exports",
            record
                .package_exports
                .iter()
                .flatten()
                .map(ObjectName::name),
        )
        .with_field(
            "source",
            record.source_location().map(|location| {
                HoverLayout::inline_code(format!(
                    "{}:{}",
                    location.file.file_name().unwrap_or_default().display(),
                    location.range.start.line + 1
                ))
            }),
        )
        .with_field(
            "typical value",
            record_typical_value(record, knowledge)
                .filter(|_| pinned.is_none())
                .map(HoverLayout::inline_code),
        )
        .with_field(
            "option passing",
            callable
                .and_then(|callable| callable.option_passing)
                .and_then(|passing| MethodOptions::from(passing).description()),
        )
        .with_names("options", callable.into_iter().flat_map(|c| &c.options))
        .with_listing(
            "operator forms",
            operator_info.into_iter().flat_map(operator_form_entries),
        )
        .with_names(
            "option of",
            knowledge.option_usage_names(record.name.name(), OPTION_ROLE_LIMIT),
        )
        .with_names(
            "option value of",
            knowledge.option_value_usage_names(record.name.name(), OPTION_ROLE_LIMIT),
        )
        .with_section(signatures_title, signatures)
        .with_documentation(
            knowledge
                .doc_markdown(&record.name)
                .map(|markdown| published_documentation(&markdown)),
        )
        .into_hover()
}

/// The other names binding the object of `record`, an object of `package`:
/// `json` for `toJSON`, not the qualified spelling `JSON$json` of a name nor
/// the documentation key `toJSON(ZZ)` of one of its methods.
fn alias_names<'a>(record: &'a Record, package: Option<&'a str>) -> impl Iterator<Item = &'a str> {
    let qualifier = package.map(|package| format!("{package}$"));
    record
        .aliases()
        .iter()
        .map(String::as_str)
        .filter(move |alias| {
            Macaulay2Conventions::is_identifier(alias)
                && *alias != record.name.name()
                && qualifier
                    .as_deref()
                    .is_none_or(|qualifier| !alias.starts_with(qualifier))
        })
}

/// The forms of the operator `info`, each with the runtime attributes it has:
/// `Binary (Flexible)`, `Prefix`.
fn operator_form_entries(info: &OperatorInfo) -> Vec<String> {
    info.forms
        .iter()
        .map(|form| {
            match info
                .form_attributes
                .iter()
                .find(|(known, _)| known.to_string().eq_ignore_ascii_case(form))
            {
                Some((_, attributes)) => format!("{form} ({})", attributes.join(", ")),
                None => form.clone(),
            }
        })
        .collect()
}

/// Everything the index knows about `record`, as plain lines: its identity,
/// callable data, and every installed signature with where its codomain
/// comes from.
pub fn record_debug_lines(
    record: &Record,
    knowledge: &(impl LspKnowledge + ?Sized),
) -> Vec<String> {
    let type_name = |type_id: &TypeId| {
        knowledge
            .type_name(type_id)
            .map_or_else(|| format!("{type_id:?}"), |name| name.name().to_string())
    };
    let object_name = |object_id: &ObjectId| {
        knowledge.object(object_id).map_or_else(
            || format!("{object_id:?}"),
            |record| record.name.name().to_string(),
        )
    };
    let mut lines = vec![
        format!("name: {}", record.name.name()),
        format!("class: {}", record.class.name()),
        format!("package: {}", object_name(&record.package)),
        format!("protected: {}", record.protected),
        format!("operator: {:?}", record.operator_info()),
    ];
    let Some(callable) = record.callable() else {
        return lines;
    };
    lines.push(format!("kind: {:?}", callable.kind));
    lines.push(format!(
        "typical value: {}",
        callable
            .typical_value
            .as_ref()
            .map_or_else(|| "none".to_string(), type_name)
    ));
    lines.push(format!("option passing: {:?}", callable.option_passing));
    lines.push(format!("receives sequence: {}", callable.receives_sequence));
    lines.push(format!(
        "options: {}",
        callable
            .options
            .iter()
            .map(|option| option.name.name())
            .collect::<Vec<_>>()
            .join(", ")
    ));
    lines.push(format!("signatures ({}):", callable.methods.len()));
    for method in &callable.methods {
        let domain = method
            .domain
            .iter()
            .map(&object_name)
            .collect::<Vec<_>>()
            .join(", ");
        let codomain = match callable.effective_codomain(method) {
            Some((codomain, true)) => format!("{} (own)", type_name(codomain)),
            Some((codomain, false)) => format!("{} (typical value)", type_name(codomain)),
            None => "unknown".to_string(),
        };
        lines.push(format!("  ({domain}) -> {codomain}"));
    }
    lines
}

/// What the call-site analysis concluded about a call of `record`, as plain
/// lines: the operand types inferred and how the installed signatures were
/// sorted by them.
pub fn call_debug_lines(
    knowledge: &(impl LspKnowledge + ?Sized),
    argument_types: &[InferredType],
    facts: &CallSignatureFacts,
) -> Vec<String> {
    let domain = |method: &MethodSignature| {
        method
            .domain
            .iter()
            .map(|object_id| {
                knowledge.object(object_id).map_or_else(
                    || format!("{object_id:?}"),
                    |record| record.name.name().to_string(),
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut lines = vec![format!("{} argument types:", argument_types.len())];
    lines.extend(
        argument_types
            .iter()
            .map(|argument| format!("  {argument:?}")),
    );
    lines.push(format!(
        "pinned: {}",
        facts.pinned.as_ref().map_or_else(
            || "none".to_string(),
            |method| format!("({})", domain(method))
        )
    ));
    for (title, methods) in [("possible", &facts.possible), ("excluded", &facts.excluded)] {
        lines.push(format!("{title} ({}):", methods.len()));
        lines.extend(
            methods
                .iter()
                .map(|method| format!("  ({})", domain(method))),
        );
    }
    lines
}

/// Every signature of `record` as Macaulay2 code: the documented ones, with
/// their codomains, then the installed methods documentation does not cover.
fn record_signature_codes(
    record: &Record,
    knowledge: &(impl LspKnowledge + ?Sized),
) -> Vec<String> {
    if record.callable().is_none() {
        return Vec::new();
    }
    let mut codes = knowledge
        .documented_signatures(record)
        .iter()
        .map(|signature| signature_code(signature, record.operator_info()))
        .collect::<Vec<_>>();
    for method in knowledge.undocumented_installed_methods(record) {
        let mut signature = Vec::with_capacity(method.domain.len() + 1);
        signature.push(record.name.clone());
        signature.extend(method.domain.iter().filter_map(|object_id| {
            knowledge
                .object(object_id)
                .map(|record| record.name.clone())
        }));
        let code = signature_code(
            &ResolvedSignature {
                signature,
                output_types: Vec::new(),
            },
            record.operator_info(),
        );
        if !codes.contains(&code) {
            codes.push(code);
        }
    }
    codes
}

/// The documentation page `markdown` of an object as hover shows it: as
/// Macaulay2 publishes it, without the title and the facts the hover states
/// above it, and its code fenced as Macaulay2.
fn published_documentation(markdown: &str) -> String {
    let mut lines = Vec::new();
    for line in markdown.lines() {
        let trimmed = line.trim_start();
        if line.starts_with("# ")
            || line.contains("_undocumented_")
            || PUBLISHED_FACT_PREFIXES
                .iter()
                .any(|prefix| trimmed.starts_with(prefix))
        {
            continue;
        }
        match trimmed.strip_prefix("```") {
            Some(language)
                if PUBLISHED_CODE_LANGUAGES
                    .contains(&language.trim().to_ascii_lowercase().as_str()) =>
            {
                lines.push(format!(
                    "{}```{}",
                    &line[..line.len() - trimmed.len()],
                    Macaulay2Conventions::MARKDOWN_CODE_LANGUAGE
                ));
            }
            _ => lines.push(line.to_string()),
        }
    }
    lines.join("\n").trim().to_string()
}

/// Known result class attached to a callable catalog record.
fn record_typical_value(
    record: &Record,
    knowledge: &(impl TypeKnowledge + ?Sized),
) -> Option<String> {
    record
        .callable()
        .and_then(|info| info.typical_value.as_ref())
        .and_then(|type_id| knowledge.type_name(type_id))
        .map(ObjectName::name)
        .map(str::to_string)
}

/// `signature` as the Macaulay2 code of a call: `f(ZZ, QQ) -> ZZ`, or the
/// operator written between its operands, `String | String -> String`.
fn signature_code(signature: &ResolvedSignature, operator_info: Option<&OperatorInfo>) -> String {
    let label = signature_label(signature, operator_info);
    if label.starts_with('(') {
        format!("{}{label}", signature.signature[0].name())
    } else {
        label
    }
}

/// Human-readable call signature, accounting for operator presentation.
fn signature_label(signature: &ResolvedSignature, operator_info: Option<&OperatorInfo>) -> String {
    let domain_parts = signature
        .signature
        .iter()
        .skip(1)
        .map(|s| s.0.as_str())
        .collect::<Vec<_>>();
    let domain = operator_signature_domain_label(signature, operator_info, &domain_parts)
        .unwrap_or_else(|| format!("({})", domain_parts.join(", ")));
    let outputs = signature
        .output_types
        .iter()
        .map(|s| s.0.as_str())
        .collect::<Vec<_>>()
        .join(" | ");
    if outputs.is_empty() {
        domain
    } else {
        format!("{domain} -> {outputs}")
    }
}

/// Signature domain label derived from the operator spelling and its runtime form.
fn operator_signature_domain_label(
    signature: &ResolvedSignature,
    operator_info: Option<&OperatorInfo>,
    domain_parts: &[&str],
) -> Option<String> {
    let operator_info = operator_info?;
    let method_key = signature.signature.first()?.0.as_str();
    let (operator, is_assignment) = operator_method_key(method_key)?;
    if operator != operator_info.method_symbol.0 {
        return None;
    }

    match domain_parts {
        [left, right]
            if is_assignment && operator_info.forms.iter().any(|form| form == "Binary") =>
        {
            Some(format!("{left} {operator} {right} = ..."))
        }
        [operand] if is_assignment && operator_info.forms.iter().any(|form| form == "Prefix") => {
            Some(format!("{operator} {operand} = ..."))
        }
        [operand] if is_assignment && operator_info.forms.iter().any(|form| form == "Postfix") => {
            Some(format!("{operand}{operator} = ..."))
        }
        [left, right]
            if !is_assignment && operator_info.forms.iter().any(|form| form == "Binary") =>
        {
            Some(format!("{left} {operator} {right}"))
        }
        [operand] if !is_assignment && operator_info.forms.iter().any(|form| form == "Prefix") => {
            Some(format!("{operator} {operand}"))
        }
        [operand] if !is_assignment && operator_info.forms.iter().any(|form| form == "Postfix") => {
            Some(format!("{operand}{operator}"))
        }
        _ => None,
    }
}

/// Operator spelling and binary-form flag decoded from a method key.
fn operator_method_key(method_key: &str) -> Option<(&str, bool)> {
    if let Some(inner) = method_key
        .strip_prefix('(')
        .and_then(|key| key.strip_suffix(')'))
    {
        let (operator, suffix) = inner.split_once(',')?;
        return matches_token::<Token![=]>(suffix).then_some((operator, true));
    }

    Some((method_key, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_search_does_not_require_sorted_names() {
        let corpus = concat!(
            "{\"kind\":\"type\",\"name\":\"ZZ\"}\n",
            "{\"kind\":\"symbol\",\"name\":\"about\"}\n",
            "{\"kind\":\"type\",\"name\":\"Ring\"}\n",
            "{\"kind\":\"methodFunction\",\"name\":\"coefficient\"}\n",
        );
        let builtins = ObjectRegistry::load(corpus);
        let names = |prefix| {
            builtins
                .records_with_prefix(prefix, 8)
                .into_iter()
                .map(|(_, record)| record.name.name())
                .collect::<Vec<_>>()
        };

        assert_eq!(names("ab"), vec!["about"]);
        assert_eq!(names("co"), vec!["coefficient"]);
        assert_eq!(names("R"), vec!["Ring"]);
        assert_eq!(names("Z"), vec!["ZZ"]);
    }
    use crate::object_registry::ObjectName;
    use crate::object_registry::ObjectRegistry;
    use tower_lsp::lsp_types::HoverContents;

    fn hover_markdown(hover: Hover) -> String {
        let HoverContents::Markup(markup) = hover.contents else {
            panic!("record hover should use markdown");
        };
        markup.value
    }

    #[test]
    fn record_hover_shows_the_published_documentation_below_its_facts() {
        let corpus = concat!(
            "{\"kind\":\"methodFunction\",\"name\":\"scan\",",
            "\"package\":\"$Core$Core\",\"class\":\"$Core$CompiledFunction\",",
            "\"methods\":[",
            "{\"domain\":[\"ZZ\",\"Function\"],\"typicalValue\":\"Number\"}],",
            "\"markdown\":\"# scan\\nApply a function to each element\\n\\n",
            "- **Package:** [Core](Core.md)\\n- **Class:** `CompiledFunction`\\n",
            "- **Aliases:** `Core$scan`, `Core$|`\\n",
            "- **Returns:** _undocumented_\\n\\n## Description\\nUseful details.\\n\\n",
            "## Methods\\n- [`scan(ZZ,Function)`](#method)\\n\\n",
            "## Examples\\n```m2\\nscan(3, print)\\n```\\n\\n",
            "## See also\\n- `apply`\"}\n",
        );
        let knowledge = ObjectRegistry::load(corpus);
        let record = knowledge
            .get_record(&ObjectName::new("scan"))
            .expect("scan should deserialize");
        let markdown = hover_markdown(record_hover_with_package_and_usage(
            record,
            Some("Core"),
            &knowledge,
            None,
        ));

        assert!(
            markdown.starts_with(
                "```macaulay2\nscan\n```\nprotected · method function\n- **class** `CompiledFunction`\n- **package** `Core`\n\n**Methods**"
            ),
            "{markdown}"
        );
        assert!(markdown.contains("\n\n---\n\nApply"), "{markdown}");
        for hidden in [
            "# scan",
            "_undocumented_",
            "**Package:**",
            "**Class:**",
            "Aliases",
        ] {
            assert!(!markdown.contains(hidden), "{hidden} in {markdown}");
        }
        for shown in [
            "## Description\nUseful details.",
            "## Methods\n- [`scan(ZZ,Function)`]",
            "```macaulay2\nscan(3, print)\n```",
            "## See also\n- `apply`",
        ] {
            assert!(markdown.contains(shown), "{shown} in {markdown}");
        }
    }

    #[test]
    fn option_roles_name_the_callables_they_belong_to() {
        let corpus = concat!(
            "{\"kind\":\"function\",\"name\":\"compute\",\"options\":[",
            "{\"key\":\"Strategy\",\"possibleValues\":[\"Fast\"]}]}\n",
            "{\"kind\":\"symbol\",\"name\":\"Strategy\",\"class\":\"$Core$Symbol\"}\n",
            "{\"kind\":\"symbol\",\"name\":\"Fast\",\"class\":\"$Core$Symbol\"}\n",
        );
        let knowledge = ObjectRegistry::load(corpus);
        let hover_of = |name: &str| {
            let record = knowledge
                .get_record(&ObjectName::new(name))
                .expect("the symbol should load");
            hover_markdown(record_hover_with_package_and_usage(
                record, None, &knowledge, None,
            ))
        };

        assert!(hover_of("Strategy").contains("- **option of** `compute`"));
        assert!(hover_of("Fast").contains("- **option value of** `compute.Strategy`"));
    }

    #[test]
    fn a_pinned_call_heads_the_hover_with_its_signature_alone() {
        let knowledge = ObjectRegistry::load(concat!(
            "{\"kind\":\"methodFunction\",\"name\":\"f\",\"methods\":[",
            "{\"domain\":[\"$Core$String\"],\"typicalValue\":\"$Core$File\"},",
            "{\"domain\":[\"$Core$ZZ\"],\"typicalValue\":\"$Core$Ring\"}",
            "]}\n",
        ));
        let record = knowledge
            .get_record(&ObjectName::new("f"))
            .expect("f should have builtin metadata");
        let callable = record.callable().expect("f should be callable");
        let usage = signature_usage_from_facts(
            &knowledge,
            record,
            &CallSignatureFacts {
                pinned: callable.methods.first().cloned(),
                possible: Vec::new(),
                excluded: callable.methods.iter().skip(1).cloned().collect(),
            },
        )
        .expect("f String facts should render as signature usage");

        let markdown = hover_markdown(record_hover_with_package_and_usage(
            record,
            Some("Core"),
            &knowledge,
            Some(&usage),
        ));

        assert!(
            markdown.starts_with("```macaulay2\nf(String) -> File\n```"),
            "{markdown}"
        );
        assert!(!markdown.contains("f(ZZ)"), "{markdown}");
    }

    #[test]
    fn undocumented_records_list_their_signatures_as_code() {
        let knowledge = ObjectRegistry::load(concat!(
            "{\"kind\":\"methodFunction\",\"name\":\"kernel\",",
            "\"methods\":[{\"domain\":[\"RingMap\"],\"typicalValue\":\"Ideal\"}]}\n",
            "{\"kind\":\"operator\",\"name\":\"=>\",\"operator\":{\"forms\":[\"binary\"]},",
            "\"methods\":[{\"domain\":[\"Thing\",\"Thing\"],\"typicalValue\":\"Option\"}]}\n",
        ));
        let hover_of = |name: &str| {
            let record = knowledge
                .get_record(&ObjectName::new(name))
                .expect("the record should load");
            hover_markdown(record_hover_with_package_and_usage(
                record,
                Some("Core"),
                &knowledge,
                None,
            ))
        };

        assert!(
            hover_of("kernel").contains("**Methods**\n```macaulay2\nkernel(RingMap) -> Ideal\n```")
        );
        assert!(hover_of("=>").contains("Thing => Thing -> Option"));
    }

    #[test]
    fn record_hover_states_the_global_typical_value() {
        let knowledge = ObjectRegistry::load(
            "{\"kind\":\"methodFunction\",\"name\":\"method\",\"typical_value\":\"MethodFunction\"}\n",
        );
        let record = knowledge
            .get_record(&ObjectName::new("method"))
            .expect("method should deserialize");

        let markdown = hover_markdown(record_hover_with_package_and_usage(
            record,
            Some("Core"),
            &knowledge,
            None,
        ));

        assert!(
            markdown.contains("- **typical value** `MethodFunction`"),
            "{markdown}"
        );
    }

    #[test]
    fn option_value_usage_lookup_resolves_from_possible_values() {
        let corpus = concat!(
            "{\"kind\":\"symbol\",\"name\":\"LongPolynomial\",\"class\":\"Symbol\"}\n",
            "{\"kind\":\"methodFunction\",\"name\":\"gb\",\"options\":[{\"key\":\"Strategy\",\"possibleValues\":[\"LongPolynomial\"]}]}\n",
        );
        let knowledge = ObjectRegistry::load(corpus);

        assert_eq!(
            knowledge.option_value_usage_names("LongPolynomial", 8),
            vec!["gb.Strategy"],
        );
    }
}
