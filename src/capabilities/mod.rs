//! LSP feature handlers, grouped by protocol capability.

pub mod code_actions;
/// Cursor-pattern recognition and completion candidate selection.
pub mod completion;
pub mod document_highlight;
pub mod document_symbols;
pub mod file_operations;
pub mod formatting;
pub mod hover;
pub mod inlay_hints;
pub mod inline_values;
pub mod inlining;
pub mod navigation;
pub mod paste_commands;
pub mod runtime_commands;
pub mod semantic_tokens;
pub mod signature_help;
pub mod type_hierarchy;
