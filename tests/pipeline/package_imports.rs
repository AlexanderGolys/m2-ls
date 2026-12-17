//! Imports proposed for the names a type error finds unbound, through the
//! published LSP diagnostics and their quick fixes.

use serde_json::{json, Value};

use crate::support::{response_array, DocumentSession};

/// A call of an unbound name exported by catalog packages names the packages
/// and is fixed by importing one, the popular packages first: in a script by a
/// `needsPackage` line after its imports, in a package section through the
/// `PackageImports` of its `newPackage` call. Either import binds the name,
/// so the type error is gone.
#[tokio::test]
async fn type_errors_of_unbound_names_propose_importing_their_packages() {
    let script = "-- header\nneedsPackage \"Posets\"\nG = graph({{1, 2}})\n";
    let package_imports = "newPackage(\"P\", PackageImports => {\"Posets\"";
    let package = format!("{package_imports}}})\nG = graph({{{{1, 2}}}})\n");
    for (source, insertion, new_text) in [
        (
            script.to_string(),
            json!({"line": 2, "character": 0}),
            "needsPackage \"Graphs\"\n",
        ),
        (
            package,
            json!({"line": 0, "character": package_imports.len()}),
            ", \"Graphs\"",
        ),
    ] {
        let mut session = DocumentSession::open(&source).await;
        let finding = session
            .diagnostics()
            .iter()
            .find(|diagnostic| diagnostic["code"] == "T05")
            .cloned()
            .unwrap_or_else(|| panic!("a T05 in {source:?}"));
        assert!(finding["message"]
            .as_str()
            .unwrap()
            .ends_with("import it from `Graphs`, `EdgeIdeals` or `Cremona`"));
        let uri = session.uri().to_string();
        let actions = session
            .request(
                "textDocument/codeAction",
                json!({
                    "textDocument": {"uri": uri},
                    "range": finding["range"],
                    "context": {"diagnostics": [finding]}
                }),
            )
            .await;
        let titles = response_array(&actions)
            .iter()
            .filter_map(|action| action["title"].as_str())
            .filter(|title| title.starts_with("Import"))
            .collect::<Vec<_>>();
        assert_eq!(
            titles,
            ["Import `Graphs`", "Import `EdgeIdeals`", "Import `Cremona`"]
        );
        let edit: &Value = &response_array(&actions)
            .iter()
            .find(|action| action["title"] == "Import `Graphs`")
            .unwrap()["edit"]["changes"][&uri][0];
        assert_eq!(
            edit,
            &json!({
                "range": {"start": insertion, "end": insertion},
                "newText": new_text
            })
        );
        let mut fixed = source.clone();
        let line_start = fixed
            .split_inclusive('\n')
            .take(insertion["line"].as_u64().unwrap() as usize)
            .map(str::len)
            .sum::<usize>();
        fixed.insert_str(
            line_start + insertion["character"].as_u64().unwrap() as usize,
            new_text,
        );
        session.replace(&fixed).await;
        assert!(
            !session.diagnostic_codes().contains(&"T05"),
            "{fixed:?} imports Graphs"
        );
        session.shutdown().await;
    }
}
