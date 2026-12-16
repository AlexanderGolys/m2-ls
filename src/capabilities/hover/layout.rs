//! The layout every hover shares, after rust-analyzer's: the Macaulay2 code
//! the name stands for, a line of tags saying what it is, a list of what is
//! known about it, its signatures, and its documentation below a rule.
//!
//! ````markdown
//! ```macaulay2
//! isPrime(ZZ) -> Boolean
//! ```
//! method function · protected
//! - **class** `MethodFunctionWithOptions`
//! - **package** `Core`
//! - **options** `Strategy => Symbol`
//!
//! **Also possible for this call**
//! ```macaulay2
//! isPrime(RingElement) -> Boolean
//! ```
//!
//! ---
//!
//! The documentation, as Macaulay2 publishes it.
//! ````
//!
//! Code is fenced as Macaulay2, so editors highlight it as code.

use std::fmt::{self, Display, Formatter};

use tower_lsp::lsp_types::{Hover, HoverContents, MarkupContent, MarkupKind};

use crate::macaulay2::Macaulay2Conventions;

/// The most lines of declaration code a hover shows; longer code ends in a
/// comment saying it goes on.
const MAX_CODE_LINES: usize = 12;

/// The most entries a section or a listing field shows; the rest are counted.
const MAX_SECTION_ENTRIES: usize = 15;

/// The Markdown of one hover, assembled part by part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoverLayout {
    /// The code the hovered name stands for: its declaration, a signature,
    /// or the bare name.
    code: String,
    /// Short words saying what the object is: `ring · type · global`.
    tags: Vec<String>,
    /// What is known about the object, label by label.
    fields: Vec<HoverField>,
    /// Titled code blocks between the fields and the documentation.
    sections: Vec<HoverSection>,
    /// The documentation page, Markdown.
    documentation: Option<String>,
}

/// One labelled fact of a hover: `class` `ZZ`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HoverField {
    /// What the value is of.
    label: String,
    /// Markdown of the value.
    value: String,
}

/// A titled block of Macaulay2 code, such as signatures, one entry a line.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HoverSection {
    /// What the code lines are.
    title: String,
    /// The code lines, in presentation order.
    entries: Vec<String>,
}

impl HoverLayout {
    /// The hover of what `code` declares or names: a declaration, a
    /// signature, or the bare name.
    pub fn new(code: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            tags: Vec::new(),
            fields: Vec::new(),
            sections: Vec::new(),
            documentation: None,
        }
    }

    /// `text` as inline code.
    pub fn inline_code(text: impl Display) -> String {
        format!("`{text}`")
    }

    /// Add `tag` to the line under the code saying what the object is.
    pub fn with_tag(mut self, tag: impl Into<String>) -> Self {
        self.tags.push(tag.into());
        self
    }

    /// Add every one of `tags`.
    pub fn with_tags(self, tags: impl IntoIterator<Item = impl Into<String>>) -> Self {
        tags.into_iter().fold(self, Self::with_tag)
    }

    /// Add the fact `label` with the Markdown `value`; nothing when it is
    /// unknown.
    pub fn with_field(mut self, label: &str, value: Option<impl Into<String>>) -> Self {
        if let Some(value) = value {
            self.fields.push(HoverField {
                label: label.to_string(),
                value: value.into(),
            });
        }
        self
    }

    /// Add the fact `label` listing the Markdown `items`, comma-separated and
    /// cut after [`MAX_SECTION_ENTRIES`]; nothing when there are none.
    pub fn with_listing(self, label: &str, items: impl IntoIterator<Item = String>) -> Self {
        let items = items.into_iter().collect::<Vec<_>>();
        let hidden = items.len().saturating_sub(MAX_SECTION_ENTRIES);
        let mut listing = items[..items.len() - hidden].join(", ");
        if hidden > 0 {
            listing.push_str(&format!(", and {hidden} more"));
        }
        self.with_field(label, (!items.is_empty()).then_some(listing))
    }

    /// Add the fact `label` listing the `names` as inline code.
    pub fn with_names(self, label: &str, names: impl IntoIterator<Item = impl Display>) -> Self {
        self.with_listing(label, names.into_iter().map(Self::inline_code))
    }

    /// Add the fact `label` naming `names` in order as inline code joined by
    /// arrows, the chain `EngineRing` → `Ring` → `Thing` of a type's
    /// ancestors.
    pub fn with_chain(self, label: &str, names: impl IntoIterator<Item = impl Display>) -> Self {
        let chain = names.into_iter().map(Self::inline_code).collect::<Vec<_>>();
        self.with_field(label, (!chain.is_empty()).then(|| chain.join(" → ")))
    }

    /// Add the section `title` of code lines `entries`, cut after
    /// [`MAX_SECTION_ENTRIES`]. A section without entries is left out.
    pub fn with_section(
        mut self,
        title: impl Into<String>,
        entries: impl IntoIterator<Item = String>,
    ) -> Self {
        let entries = entries.into_iter().collect::<Vec<_>>();
        if !entries.is_empty() {
            self.sections.push(HoverSection {
                title: title.into(),
                entries,
            });
        }
        self
    }

    /// Show `documentation`, Markdown, below a rule.
    pub fn with_documentation(mut self, documentation: Option<String>) -> Self {
        self.documentation = documentation
            .map(|documentation| documentation.trim().to_string())
            .filter(|documentation| !documentation.is_empty());
        self
    }

    /// The hover as the Markdown the LSP sends.
    pub fn into_hover(self) -> Hover {
        Hover {
            contents: HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value: self.to_string(),
            }),
            range: None,
        }
    }

    /// `code` as a Markdown code block of Macaulay2.
    pub fn fenced_code(code: &str) -> String {
        format!(
            "```{}\n{}\n```",
            Macaulay2Conventions::MARKDOWN_CODE_LANGUAGE,
            code.trim_end()
        )
    }

    /// The code shown, cut after [`MAX_CODE_LINES`] lines.
    fn shown_code(&self) -> String {
        let lines = self.code.trim().lines().collect::<Vec<_>>();
        if lines.len() <= MAX_CODE_LINES {
            return lines.join("\n");
        }
        let hidden = lines.len() - MAX_CODE_LINES;
        format!(
            "{}\n-- … {hidden} more lines",
            lines[..MAX_CODE_LINES].join("\n")
        )
    }

    /// The tags and the fields, the block directly under the code.
    fn summary(&self) -> Option<String> {
        let lines = (!self.tags.is_empty())
            .then(|| self.tags.join(" · "))
            .into_iter()
            .chain(self.fields.iter().map(HoverField::to_string))
            .collect::<Vec<_>>();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }
}

impl Display for HoverField {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "- **{}** {}", self.label, self.value)
    }
}

impl Display for HoverSection {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        let hidden = self.entries.len().saturating_sub(MAX_SECTION_ENTRIES);
        let mut code = self.entries[..self.entries.len() - hidden].join("\n");
        if hidden > 0 {
            code.push_str(&format!("\n-- … {hidden} more"));
        }
        write!(
            formatter,
            "**{}**\n{}",
            self.title,
            HoverLayout::fenced_code(&code)
        )
    }
}

impl Display for HoverLayout {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        // The summary directly under the code block belongs to it.
        write!(formatter, "{}", Self::fenced_code(&self.shown_code()))?;
        if let Some(summary) = self.summary() {
            write!(formatter, "\n{summary}")?;
        }
        for section in &self.sections {
            write!(formatter, "\n\n{section}")?;
        }
        if let Some(documentation) = &self.documentation {
            write!(formatter, "\n\n---\n\n{documentation}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hover_lays_out_code_summary_sections_and_documentation() {
        let hover = HoverLayout::new("isPrime(ZZ) -> Boolean")
            .with_tag("method function")
            .with_field("package", Some("`Core`"))
            .with_names("option of", Vec::<String>::new())
            .with_section(
                "Also possible for this call",
                ["isPrime(Ideal) -> Boolean".to_string()],
            )
            .with_documentation(Some("Whether a number is prime.\n".to_string()));

        assert_eq!(
            hover.to_string(),
            concat!(
                "```macaulay2\nisPrime(ZZ) -> Boolean\n```\n",
                "method function\n- **package** `Core`\n\n",
                "**Also possible for this call**\n```macaulay2\nisPrime(Ideal) -> Boolean\n```\n\n",
                "---\n\n",
                "Whether a number is prime.",
            )
        );
    }

    #[test]
    fn long_code_and_listings_are_cut() {
        let code = (0..20)
            .map(|line| format!("x{line} = {line}"))
            .collect::<Vec<_>>();
        let names = (0..20).map(|index| format!("f{index}"));
        let hover = HoverLayout::new(code.join("\n"))
            .with_names("option of", names)
            .to_string();

        assert!(hover.contains("x11 = 11\n-- … 8 more lines\n```"));
        assert!(!hover.contains("x12 = 12"));
        assert!(hover.ends_with("`f14`, and 5 more"));
    }
}
