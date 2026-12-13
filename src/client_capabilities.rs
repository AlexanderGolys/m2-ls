use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::task;
use tower_lsp::lsp_types::{ClientCapabilities, ResourceOperationKind};
use tower_lsp::Client;

/// A negotiated client feature with its request or registration behavior.
pub trait ClientCapability {
    /// Whether the initialization capabilities advertise this client feature.
    fn supported_by(capabilities: &ClientCapabilities) -> bool;
}

/// Thread-safe support flag for one negotiated client capability.
#[derive(Debug)]
pub struct ClientSupport<C> {
    /// Whether the client advertised support for this capability.
    supported: AtomicBool,
    /// Type marker identifying the negotiated capability.
    capability: PhantomData<fn() -> C>,
}

impl<C> Default for ClientSupport<C> {
    fn default() -> Self {
        Self {
            supported: AtomicBool::new(false),
            capability: PhantomData,
        }
    }
}

impl<C: ClientCapability> ClientSupport<C> {
    /// Updates this support flag from the client's initialization capabilities.
    pub fn negotiate(&self, capabilities: &ClientCapabilities) {
        self.supported
            .store(C::supported_by(capabilities), Ordering::Relaxed);
    }

    /// Whether the client advertised this capability.
    pub fn is_supported(&self) -> bool {
        self.supported.load(Ordering::Relaxed)
    }
}

/// Asks the client to refresh a negotiated editor feature without waiting
/// for its answer. The server asks while holding its workspace update lock,
/// where awaiting the client deadlocks: once tower-lsp's queue of pending
/// messages is full it stops reading input, the client's answer included.
pub trait WorkspaceRefresh<C> {
    /// Sends the refresh request of the negotiated editor feature.
    fn refresh(&self);
}

/// Requests a refresh when the feature settings changed and the client supports it.
pub fn refresh_if_changed<C>(
    support: &ClientSupport<C>,
    client: &(impl WorkspaceRefresh<C> + ?Sized),
    changed: bool,
) where
    C: ClientCapability,
{
    if changed && support.is_supported() {
        client.refresh();
    }
}

/// Marker for the client's inlay-hint refresh support.
#[derive(Debug)]
pub struct InlayHintRefresh;

impl ClientCapability for InlayHintRefresh {
    fn supported_by(capabilities: &ClientCapabilities) -> bool {
        capabilities
            .workspace
            .as_ref()
            .and_then(|workspace| workspace.inlay_hint.as_ref())
            .and_then(|inlay_hint| inlay_hint.refresh_support)
            .unwrap_or(false)
    }
}

impl WorkspaceRefresh<InlayHintRefresh> for Client {
    fn refresh(&self) {
        let client = self.clone();
        task::spawn(async move { client.inlay_hint_refresh().await });
    }
}

/// Marker for clients applying workspace edits that rename files, such as
/// the one renaming a package together with its `P.m2`.
#[derive(Debug)]
pub struct WorkspaceEditFileRenames;

impl ClientCapability for WorkspaceEditFileRenames {
    fn supported_by(capabilities: &ClientCapabilities) -> bool {
        capabilities
            .workspace
            .as_ref()
            .and_then(|workspace| workspace.workspace_edit.as_ref())
            .is_some_and(|edit| {
                edit.document_changes == Some(true)
                    && edit.resource_operations.as_ref().is_some_and(|operations| {
                        operations.contains(&ResourceOperationKind::Rename)
                    })
            })
    }
}

/// Marker for the client's support of disabled code actions, shown with the
/// reason they do not apply: the inlines that would change the program.
#[derive(Debug)]
pub struct CodeActionDisabledSupport;

impl ClientCapability for CodeActionDisabledSupport {
    fn supported_by(capabilities: &ClientCapabilities) -> bool {
        capabilities
            .text_document
            .as_ref()
            .and_then(|text_document| text_document.code_action.as_ref())
            .and_then(|code_action| code_action.disabled_support)
            == Some(true)
    }
}

/// Marker for the client's semantic-token refresh support.
#[derive(Debug)]
pub struct SemanticTokensRefresh;

impl ClientCapability for SemanticTokensRefresh {
    fn supported_by(capabilities: &ClientCapabilities) -> bool {
        capabilities
            .workspace
            .as_ref()
            .and_then(|workspace| workspace.semantic_tokens.as_ref())
            .and_then(|semantic_tokens| semantic_tokens.refresh_support)
            .unwrap_or(false)
    }
}

impl WorkspaceRefresh<SemanticTokensRefresh> for Client {
    fn refresh(&self) {
        let client = self.clone();
        task::spawn(async move { client.semantic_tokens_refresh().await });
    }
}

/// Marker for clients that retain syntax highlighting beneath semantic tokens.
#[derive(Debug)]
pub struct SemanticTokensAugmentSyntax;

impl ClientCapability for SemanticTokensAugmentSyntax {
    fn supported_by(capabilities: &ClientCapabilities) -> bool {
        capabilities
            .text_document
            .as_ref()
            .and_then(|text_document| text_document.semantic_tokens.as_ref())
            .and_then(|semantic_tokens| semantic_tokens.augments_syntax_tokens)
            .unwrap_or(false)
    }
}

/// Marker for clients supporting dynamic type-hierarchy registration.
#[derive(Debug)]
pub struct TypeHierarchyDynamicRegistration;

impl ClientCapability for TypeHierarchyDynamicRegistration {
    fn supported_by(capabilities: &ClientCapabilities) -> bool {
        capabilities
            .text_document
            .as_ref()
            .and_then(|text_document| text_document.type_hierarchy)
            .and_then(|type_hierarchy| type_hierarchy.dynamic_registration)
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[derive(Default)]
    struct CountingRefresh {
        calls: AtomicUsize,
    }

    impl WorkspaceRefresh<InlayHintRefresh> for CountingRefresh {
        fn refresh(&self) {
            self.calls.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn refresh_requires_a_change_and_negotiated_support() {
        let support = ClientSupport::<InlayHintRefresh>::default();
        let client = CountingRefresh::default();

        refresh_if_changed(&support, &client, true);
        assert_eq!(client.calls.load(Ordering::Relaxed), 0);

        support.negotiate(
            &serde_json::from_value(serde_json::json!({
                "workspace": {
                    "inlayHint": {
                        "refreshSupport": true
                    }
                }
            }))
            .unwrap(),
        );
        refresh_if_changed(&support, &client, false);
        assert_eq!(client.calls.load(Ordering::Relaxed), 0);

        refresh_if_changed(&support, &client, true);
        assert_eq!(client.calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn capability_markers_read_their_protocol_paths() {
        let capabilities = serde_json::from_value(serde_json::json!({
            "workspace": {
                "inlayHint": {
                    "refreshSupport": true
                },
                "semanticTokens": {
                    "refreshSupport": true
                }
            },
            "textDocument": {
                "semanticTokens": {
                    "requests": {},
                    "tokenTypes": [],
                    "tokenModifiers": [],
                    "formats": ["relative"],
                    "augmentsSyntaxTokens": true
                },
                "typeHierarchy": {
                    "dynamicRegistration": true
                }
            }
        }))
        .unwrap();

        assert!(InlayHintRefresh::supported_by(&capabilities));
        assert!(SemanticTokensRefresh::supported_by(&capabilities));
        assert!(SemanticTokensAugmentSyntax::supported_by(&capabilities));
        assert!(TypeHierarchyDynamicRegistration::supported_by(
            &capabilities
        ));
    }
}
