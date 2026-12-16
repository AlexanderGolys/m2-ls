//! Package-wide documentation coverage through the published LSP diagnostics.

use serde_json::json;

use crate::support::{
    document_position, position, response_array, response_locations, DocumentSession, LspProcess,
    TestWorkspace,
};

/// Public exports are checked before documentation begins, with one warning per
/// export string. Private assignments and ordinary scripts need no documentation.
#[tokio::test]
async fn exports_without_any_documentation_are_reported() {
    let source = "newPackage \"P\"\nexport {\"first\", \"second\"}\nexportMutable \"counter\"\nfirst = x -> x\nsecond = 1\ncounter = 0\nprivateHelper = x -> x\n";
    let mut session = DocumentSession::open(source).await;
    let diagnostics = session
        .diagnostics()
        .iter()
        .filter(|diagnostic| diagnostic["code"] == "D07")
        .collect::<Vec<_>>();
    assert_eq!(diagnostics.len(), 3, "{diagnostics:?}");
    for (diagnostic, name) in diagnostics.iter().zip(["first", "second", "counter"]) {
        assert_eq!(diagnostic["severity"], 2);
        assert!(diagnostic["message"].as_str().unwrap().contains(name));
    }
    session
        .replace("export \"standalone\"\nstandalone = 1\n")
        .await;
    assert!(!session.diagnostic_codes().contains(&"D07"));
    session.shutdown().await;
}

/// Documentation in another package cannot cover a same-named export. A method
/// key alone also leaves the public head undocumented.
#[tokio::test]
async fn export_coverage_is_scoped_to_direct_keys_in_the_owning_package() {
    let source = "newPackage \"P\"\nexport {\"shared\", \"methodOnly\", \"exempt\"}\nshared = method()\nmethodOnly = method()\nbeginDocumentation()\nundocumented {exempt}\ndocument {Key => (methodOnly, ZZ)}\nendPackage \"P\"\nnewPackage \"Q\"\nexport \"shared\"\nshared = method()\nbeginDocumentation()\ndocument {Key => shared}\nendPackage \"Q\"\n";
    let session = DocumentSession::open(source).await;
    let diagnostics = session
        .diagnostics()
        .iter()
        .filter(|diagnostic| diagnostic["code"] == "D07")
        .collect::<Vec<_>>();
    assert_eq!(diagnostics.len(), 2, "{diagnostics:?}");
    assert!(diagnostics
        .iter()
        .all(|diagnostic| diagnostic["range"]["start"]["line"] == 1));
    session.shutdown().await;
}

/// Loaded documentation and exemptions cover exports from both the entry point
/// and source fragments; unrelated repository pages do not count. An edit to
/// the documentation reaches the package file when it is saved.
#[tokio::test]
async fn loaded_documentation_covers_package_exports_across_files() {
    let main = "newPackage \"P\"\nexport {\"documented\", \"exempt\", \"missing\"}\nload \"implementation.m2\"\nbeginDocumentation()\nload \"documentation.m2\"\nendPackage \"P\"\n";
    let workspace = TestWorkspace::new(main);
    let fragment = "export {\"fragmentDocumented\", \"fragmentMissing\"}\ndocumented = x -> x\nexempt = 1\nmissing = 2\nfragmentDocumented = 3\nfragmentMissing = 4\n";
    let fragment_uri = workspace.write_file("implementation.m2", fragment);
    let docs = "document {Key => documented}\nundocumented {exempt}\ndoc ///\nKey\n  fragmentDocumented\nHeadline\n  a fragment item\n///\n";
    workspace.write_file("documentation.m2", docs);
    workspace.write_file("unrelated.m2", "document {Key => missing}\n");
    let mut server = LspProcess::spawn().await;
    server.initialize(&workspace.root_uri()).await;
    let opened = server.open_document(&workspace.uri, main).await;
    let findings = response_array(&opened["params"]["diagnostics"])
        .iter()
        .filter(|diagnostic| diagnostic["code"] == "D07")
        .collect::<Vec<_>>();
    assert_eq!(findings.len(), 1, "{opened}");
    assert!(findings[0]["message"]
        .as_str()
        .unwrap()
        .contains("`missing`"));
    let opened = server.open_document(&fragment_uri, fragment).await;
    let findings = response_array(&opened["params"]["diagnostics"])
        .iter()
        .filter(|diagnostic| diagnostic["code"] == "D07")
        .collect::<Vec<_>>();
    assert_eq!(findings.len(), 1, "{opened}");
    assert!(findings[0]["message"]
        .as_str()
        .unwrap()
        .contains("`fragmentMissing`"));

    // Editing an open documentation buffer updates the exporting buffer once
    // the edit is saved: while typing, only the edited buffer is analyzed.
    let docs_uri = workspace.write_file("documentation.m2", docs);
    server.open_document(&docs_uri, docs).await;
    // Opening links the buffer, republishing the exporting file.
    while server
        .wait_for_notification("textDocument/publishDiagnostics")
        .await["params"]["uri"]
        != workspace.uri
    {}
    let edited = format!("{docs}\ndocument {{Key => missing}}\n");
    server
        .notify(
            "textDocument/didChange",
            json!({
                "textDocument": {"uri": docs_uri, "version": 2},
                "contentChanges": [{"text": edited}]
            }),
        )
        .await;
    loop {
        let report = server
            .wait_for_notification("textDocument/publishDiagnostics")
            .await;
        assert_ne!(
            report["params"]["uri"], workspace.uri,
            "an unsaved edit must not republish other files"
        );
        if report["params"]["uri"] == docs_uri {
            break;
        }
    }
    workspace.write_file("documentation.m2", &edited);
    server
        .notify(
            "textDocument/didSave",
            json!({"textDocument": {"uri": docs_uri}}),
        )
        .await;
    loop {
        let report = server
            .wait_for_notification("textDocument/publishDiagnostics")
            .await;
        if report["params"]["uri"] == workspace.uri
            && !response_array(&report["params"]["diagnostics"])
                .iter()
                .any(|item| item["code"] == "D07")
        {
            break;
        }
    }
    server.shutdown().await;
}

/// A hypertext page `load`ed after `beginDocumentation()` sees the `Text`
/// markup its loader imported, and rewrites as the SimpleDoc page building
/// it, its comments kept after the code they follow.
#[tokio::test]
async fn loaded_hypertext_pages_see_their_markup_and_rewrite_as_simple_doc() {
    let main = "newPackage \"P\"\nexport {\"twice\", \"same\"}\ntwice = method(Options => {Limit => 1})\ntwice ZZ := o -> n -> 2 * n\nsame = n -> n\nbeginDocumentation()\nload \"pages.m2\"\nendPackage \"P\"\n";
    let workspace = TestWorkspace::new(main);
    let page = concat!(
        "document {\n",
        "    Key => {twice, (twice, ZZ)},\n",
        "    Headline => \"doubles\",\n",
        "    Usage => \"twice n\",\n",
        "    Inputs => {\"n\" => ZZ, Limit => ZZ => {\"a bound\"}},\n",
        "    Outputs => {\"r\" => ZZ => {\"its double, \", TT \"2n\"}},\n",
        "    \"Doubles \", TT \"n\", \", see \", TO same, \". \", -- keep this\n",
        "    \"Mail me@home.\",\n",
        "    UL {\n",
        "        TO same -- the other\n",
        "        },\n",
        "    PARA {\"A second paragraph.\"},\n",
        "    EXAMPLE {\"twice 3\", \"same 4\"},\n",
        "    SeeAlso => {same},\n",
        "    Subnodes => {\n",
        "        \"Related\",\n",
        "        TO same, -- TODO: more\n",
        "        -- TO \"other\",\n",
        "        TO (twice, ZZ)\n",
        "        }\n",
        "    }\n",
    );
    let page_uri = workspace.write_file("pages.m2", page);
    let mut server = LspProcess::spawn().await;
    server.initialize(&workspace.root_uri()).await;
    let opened = server.open_document(&page_uri, page).await;
    let unresolved = response_array(&opened["params"]["diagnostics"])
        .iter()
        .filter(|diagnostic| diagnostic["code"] == "E22")
        .collect::<Vec<_>>();
    assert!(unresolved.is_empty(), "{unresolved:?}");
    let actions = server
        .request(
            "textDocument/codeAction",
            json!({
                "textDocument": {"uri": page_uri},
                "range": {
                    "start": {"line": 6, "character": 20},
                    "end": {"line": 6, "character": 20}
                },
                "context": {"diagnostics": []}
            }),
        )
        .await;
    let rewrite = response_array(&actions)
        .iter()
        .find(|action| action["title"] == "Convert to SimpleDoc `doc`")
        .unwrap_or_else(|| panic!("no SimpleDoc rewrite: {actions}"));
    let edit = &rewrite["edit"]["changes"][&page_uri][0];
    assert_eq!(edit["range"]["start"], json!({"line": 0, "character": 0}));
    assert_eq!(edit["range"]["end"], json!({"line": 20, "character": 5}));
    assert_eq!(
        edit["newText"],
        concat!(
            "doc ///\n",
            "  Key\n",
            "    twice\n",
            "    (twice, ZZ)\n",
            "  Headline\n",
            "    doubles\n",
            "  Usage\n",
            "    twice n\n",
            "  Inputs\n",
            "    n:ZZ\n",
            "    Limit => ZZ\n",
            "      a bound\n",
            "  Outputs\n",
            "    r:ZZ\n",
            "      its double, @TT \"2n\"@\n",
            "  Description\n",
            "    Text\n",
            "      Doubles @TT \"n\"@, see @TO same@.\n",
            "      -- keep this\n",
            "      Mail me\\@home.\n",
            "\n",
            "      @UL { TO same }@\n",
            "      -- the other\n",
            "\n",
            "      A second paragraph.\n",
            "    Example\n",
            "      twice 3\n",
            "      same 4\n",
            "  SeeAlso\n",
            "    same\n",
            "  Subnodes\n",
            "    :Related\n",
            "    same\n",
            "    -- TODO: more\n",
            "    -- TO \"other\",\n",
            "    (twice, ZZ)\n",
            "///",
        ),
        "{}",
        edit["newText"].as_str().unwrap_or_default()
    );
    server.shutdown().await;
}

/// A link to a method or an optional argument, in SimpleDoc or hypertext,
/// navigates to the key of the page documenting it, and the key finds its
/// links; the names a tag holds still navigate to their code.
#[tokio::test]
async fn method_and_option_tags_navigate_between_keys_and_links() {
    let source = concat!(
        "newPackage \"P\"\nexport {\"area\", \"Scale\"}\n",
        "area = method(Options => {Scale => 1})\narea ZZ := o -> n -> n\n",
        "beginDocumentation()\n",
        "doc ///\nKey\n  (area, ZZ)\n  [area, Scale]\nDescription\n  Text\n    @TO (area, ZZ)@\n///\n",
        "document {Key => Scale, PARA {TO (area, ZZ), TO [area, Scale]}}\n",
    );
    let mut session = DocumentSession::open(source).await;
    let uri = session.uri().to_string();
    let definition = async |session: &mut DocumentSession, needle, occurrence| {
        let response = session
            .request(
                "textDocument/definition",
                document_position(&uri, position(source, needle, occurrence)),
            )
            .await;
        response_locations(&response)
            .iter()
            .map(|location| location["range"]["start"].clone())
            .collect::<Vec<_>>()
    };
    for (key, links) in [("(area, ZZ)", 2), ("[area, Scale]", 1)] {
        for link in 1..=links {
            assert_eq!(
                definition(&mut session, key, link).await,
                vec![position(source, key, 0)],
                "{key} #{link}"
            );
        }
        for (include, count) in [(false, links), (true, links + 1)] {
            let references = session
                .request(
                    "textDocument/references",
                    json!({
                        "textDocument": {"uri": uri},
                        "position": position(source, key, 0),
                        "context": {"includeDeclaration": include}
                    }),
                )
                .await;
            assert_eq!(response_array(&references).len(), count, "{references}");
        }
    }
    assert_eq!(
        definition(&mut session, "area, ZZ)@", 0).await,
        vec![position(source, "area = method", 0)]
    );
    session.shutdown().await;
}
