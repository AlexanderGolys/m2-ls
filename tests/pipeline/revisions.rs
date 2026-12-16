//! Typing analyzes the edited statement and the statements after it, keeping
//! the analysis of the statements above, and saving analyzes the buffer whole.

use serde_json::{json, Value};

use crate::support::DocumentSession;

/// The statements the tests start from: a ring, a method with installations,
/// calls, and a function body reading a global assigned further down.
const SOURCE: &str = r#"R = QQ[x, y]
area = method()
area ZZ := n -> n * n
area QQ := q -> q
h = n -> later n
total = area 3 + area(1/2)
later = n -> x + n
"#;

/// The semantic tokens and inlay hints the session answers with.
async fn presentation(session: &mut DocumentSession) -> (Value, Value) {
    let document = json!({"uri": session.uri()});
    let tokens = session
        .request(
            "textDocument/semanticTokens/full",
            json!({"textDocument": document}),
        )
        .await;
    let hints = session
        .request(
            "textDocument/inlayHint",
            json!({
                "textDocument": document,
                "range": {
                    "start": {"line": 0, "character": 0},
                    "end": {"line": 100, "character": 0}
                }
            }),
        )
        .await;
    (tokens["data"].clone(), hints)
}

/// Edits throughout the buffer leave it presented exactly as the same text
/// opened anew: the statements kept from before the edit and those analyzed
/// again fit together.
#[tokio::test]
async fn edited_buffers_present_like_opened_ones() {
    let revisions = [
        SOURCE.replace("area 3", "area 33"),
        SOURCE.replace(
            "area QQ := q -> q\n",
            "area QQ := q -> q\narea RR := r -> r\n",
        ),
        SOURCE.replace(
            "later = n -> x + n\n",
            "later = n -> x + n\nS = R/(x^2)\nuse S\n",
        ),
        SOURCE.replace("R = QQ[x, y]", "R = QQ[x, y, z]"),
    ];
    for revision in revisions {
        let mut edited = DocumentSession::open(SOURCE).await;
        edited.replace(&revision).await;
        let mut opened = DocumentSession::open(&revision).await;
        assert_eq!(
            presentation(&mut edited).await,
            presentation(&mut opened).await,
            "the edited buffer should present like the opened one:\n{revision}"
        );
        edited.shutdown().await;
        opened.shutdown().await;
    }
}

/// A function body above an edit keeps its findings on the global it calls
/// until the buffer is saved, when it is analyzed whole again: `h` calls
/// `later` with one argument, which only becomes wrong once `later` takes two.
#[tokio::test]
async fn bodies_above_an_edit_catch_up_on_save() {
    let mut session = DocumentSession::open("h = n -> later n\nlater = n -> n\n").await;
    session
        .replace("h = n -> later n\nlater = (a, b) -> a + b\n")
        .await;
    assert!(
        session.diagnostic_lines("T07").is_empty(),
        "typing keeps the findings on the body of h"
    );
    session.save().await;
    assert_eq!(
        session.diagnostic_lines("T07"),
        vec![0],
        "saving checks the body of h again"
    );
    session.shutdown().await;
}
