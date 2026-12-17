//! The names packages export, checked through the published LSP diagnostics.

use crate::support::DocumentSession;

/// A name a preloaded package exports is an error, one a popular package
/// exports a warning; a letter exported by its own name is an error, as
/// Macaulay2 refuses it, and one exported as a synonym a warning, by `export`
/// and `exportMutable` alike. A package
/// does not shadow its own catalog entry: here the workspace is `Graphs`'s
/// source.
#[tokio::test]
async fn exports_taking_names_of_other_packages_or_sessions_are_reported() {
    let source = concat!(
        "newPackage \"P\"\n",
        "export {\"ideal\", \"graph\", \"x\", \"freshName\"}\n",
        "exportMutable {\"t\" => \"temperature\"}\n",
        "ideal = 5\ngraph = 6\nx = 7\nfreshName = 8\ntemperature = 9\n",
        "endPackage \"P\"\n",
        "newPackage \"Graphs\"\n",
        "export {\"digraph\"}\n",
        "digraph = 1\n",
        "endPackage \"Graphs\"\n",
    );
    let session = DocumentSession::open(source).await;
    let reported = session
        .diagnostics()
        .iter()
        .filter(|diagnostic| {
            ["E37", "E38", "E39", "S37"].contains(&diagnostic["code"].as_str().unwrap())
        })
        .map(|diagnostic| {
            (
                diagnostic["code"].as_str().unwrap().to_string(),
                diagnostic["severity"].as_u64().unwrap(),
                diagnostic["range"]["start"]["line"].as_u64().unwrap(),
                diagnostic["range"]["start"]["character"].as_u64().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    let expected = [
        ("E37", 1, 1, 8),
        ("E38", 2, 1, 17),
        ("E39", 1, 1, 26),
        ("S37", 2, 2, 15),
    ]
    .map(|(code, severity, line, character)| (code.to_string(), severity, line, character));
    assert_eq!(reported, expected);
    session.shutdown().await;
}
