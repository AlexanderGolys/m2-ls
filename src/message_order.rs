//! The order the client sent its messages in, which the server keeps.
//!
//! tower-lsp runs the handlers of several messages at once. Without an order,
//! a request could be answered before a notification the client sent ahead of
//! it took effect, so `workspace/symbol` sent after `didChangeWorkspaceFolders`
//! could still list the removed folder's files, and an edit could be applied
//! after the one following it. Here every notification takes effect in the
//! order it was sent, and every message waits for the notifications sent
//! before it, and only for those.
//!
//! The order also tells which edits are worth analyzing. While the user types,
//! `didChange` notifications arrive faster than an analysis takes; an edit the
//! client already followed with another one, and that no request sent in
//! between can read, has its text applied but is never analyzed.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};

use dashmap::DashMap;
use serde_json::Value;
use tokio::sync::watch;
use tower::Service;
use tower_lsp::jsonrpc::{Request, Response};
use tower_lsp::lsp_types::Url;

/// The messages the client sent so far, and how far the server has applied
/// its notifications.
#[derive(Debug)]
pub struct MessageOrder {
    /// The number of ordered notifications received.
    received: AtomicU64,
    /// The number of ordered notifications that took effect, which waiting
    /// messages watch.
    applied: watch::Sender<u64>,
    /// The edits of each open document received and not yet handled, oldest
    /// first.
    revisions: DashMap<Url, VecDeque<Revision>>,
}

/// One `didChange` of a document as the client sent it.
#[derive(Debug)]
struct Revision {
    /// The document version the edit produces.
    version: i32,
    /// Whether a request about the document arrived after the edit and before
    /// the next one, and so reads the text of this version.
    observed: bool,
}

/// The place of one message in the client's order: the notifications it
/// waits for, and whether it is itself one that later messages wait for.
#[derive(Debug, Clone, Copy)]
struct Turn {
    /// The number of ordered notifications received before the message.
    after: u64,
    /// Whether the message is an ordered notification.
    ordered: bool,
}

/// Counts an ordered notification as applied when its handler finishes,
/// returns early or panics alike, so no later message waits forever.
struct Applied(Arc<MessageOrder>);

impl Drop for Applied {
    fn drop(&mut self) {
        self.0.applied.send_modify(|applied| *applied += 1);
    }
}

impl Default for MessageOrder {
    fn default() -> Self {
        Self {
            received: AtomicU64::new(0),
            applied: watch::Sender::new(0),
            revisions: DashMap::new(),
        }
    }
}

impl MessageOrder {
    /// The notifications that run in no order: cancelling a request must reach
    /// it while it waits, and `exit` ends the session whatever is pending.
    const UNORDERED_NOTIFICATIONS: [&str; 2] = ["$/cancelRequest", "exit"];

    /// Whether the edit of `uri` producing `version` must be analyzed: it is
    /// the newest edit the client sent, or a request sent after it reads its
    /// text. Forgets the edits up to it, which are handled.
    pub fn needs_analysis(&self, uri: &Url, version: i32) -> bool {
        let Some(mut revisions) = self.revisions.get_mut(uri) else {
            return true;
        };
        let mut observed = false;
        while revisions
            .front()
            .is_some_and(|revision| revision.version <= version)
        {
            observed |= revisions
                .pop_front()
                .is_some_and(|revision| revision.version == version && revision.observed);
        }
        observed || revisions.is_empty()
    }

    /// Records the arrival of `request`, a request or notification, in the
    /// client's order.
    fn arrive(&self, request: &Request) -> Turn {
        let uri = request
            .params()
            .and_then(|params| params.pointer("/textDocument/uri"))
            .and_then(Value::as_str)
            .and_then(|uri| Url::parse(uri).ok());
        match (request.method(), uri) {
            ("textDocument/didChange", Some(uri)) => {
                let version = request
                    .params()
                    .and_then(|params| params.pointer("/textDocument/version"))
                    .and_then(Value::as_i64)
                    .and_then(|version| i32::try_from(version).ok());
                if let Some(version) = version {
                    self.revisions.entry(uri).or_default().push_back(Revision {
                        version,
                        observed: false,
                    });
                }
            }
            ("textDocument/didOpen" | "textDocument/didClose", Some(uri)) => {
                self.revisions.remove(&uri);
            }
            (_, Some(uri)) if request.id().is_some() => {
                if let Some(mut revisions) = self.revisions.get_mut(&uri) {
                    if let Some(latest) = revisions.back_mut() {
                        latest.observed = true;
                    }
                }
            }
            _ => {}
        }
        let ordered =
            request.id().is_none() && !Self::UNORDERED_NOTIFICATIONS.contains(&request.method());
        let after = if ordered {
            self.received.fetch_add(1, Ordering::AcqRel)
        } else {
            self.received.load(Ordering::Acquire)
        };
        Turn { after, ordered }
    }

    /// Resolves once the notifications received before the message of `turn`
    /// took effect.
    async fn wait_for(&self, turn: Turn) {
        self.applied
            .subscribe()
            .wait_for(|applied| *applied >= turn.after)
            .await
            .expect("the order outlives the messages it orders");
    }
}

/// Wraps the language service so that every message waits for the
/// notifications the client sent before it, as [`MessageOrder`] records.
pub struct OrderedService<Inner> {
    /// Wrapped service handling the messages in order.
    inner: Inner,
    /// The order shared with the language server's handlers.
    order: Arc<MessageOrder>,
}

impl<Inner> OrderedService<Inner> {
    /// Orders the messages `inner` handles by `order`.
    pub fn new(inner: Inner, order: Arc<MessageOrder>) -> Self {
        Self { inner, order }
    }
}

impl<Inner> Service<Request> for OrderedService<Inner>
where
    Inner: Service<Request, Response = Option<Response>>,
    Inner::Future: Send + 'static,
    Inner::Error: Send,
{
    type Response = Option<Response>;
    type Error = Inner::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: Request) -> Self::Future {
        let turn = self.order.arrive(&request);
        // Created now so that a cancellation reaches the request while it waits.
        let handled = self.inner.call(request);
        let order = Arc::clone(&self.order);
        Box::pin(async move {
            order.wait_for(turn).await;
            let _applied = turn.ordered.then(|| Applied(Arc::clone(&order)));
            handled.await
        })
    }
}
