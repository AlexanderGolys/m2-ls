//! End-to-end analysis behavior observed through standard LSP capabilities.

use std::collections::BTreeSet;

use serde_json::{json, Value};

use crate::support::{
    document_position, position, response_array, response_locations, DocumentSession,
};

async fn replace_and_assert_diagnostic(
    session: &mut DocumentSession,
    source: &str,
    code: &str,
    expected: bool,
) {
    session.replace(source).await;
    assert_eq!(
        session.diagnostic_codes().contains(&code),
        expected,
        "unexpected {code} diagnostic state for:\n{source}\nall diagnostics: {:?}",
        session.diagnostics()
    );
}

async fn hover_type_at(session: &mut DocumentSession, line: u64, character: u64) -> String {
    let hover = session
        .request(
            "textDocument/hover",
            json!({
                "textDocument": {"uri": session.uri()},
                "position": {
                    "line": line,
                    "character": character
                }
            }),
        )
        .await;
    let markdown = hover["contents"]["value"]
        .as_str()
        .unwrap_or_else(|| panic!("expected a markdown hover at {line}:{character}, got {hover}"));
    // The classes of the `class` field of the hover, without their subclass
    // markers and in order, and `Thing` when the hover knows no class.
    let class = markdown
        .lines()
        .find_map(|line| line.strip_prefix("- **class** `")?.strip_suffix('`'))
        .unwrap_or("Thing")
        .replace('↑', "");
    let mut members = class.split(" | ").collect::<Vec<_>>();
    members.sort_unstable();
    members.join(" | ")
}

async fn inlay_labels(session: &mut DocumentSession) -> Vec<String> {
    let hints = session
        .request(
            "textDocument/inlayHint",
            json!({
                "textDocument": {"uri": session.uri()},
                "range": {
                    "start": {"line": 0, "character": 0},
                    "end": {"line": 100, "character": 0}
                }
            }),
        )
        .await;
    hints
        .as_array()
        .unwrap_or_else(|| panic!("expected inlay hints, got {hints}"))
        .iter()
        .filter_map(|hint| hint["label"].as_str().map(str::to_string))
        .collect()
}

async fn inlay_labels_by_line(session: &mut DocumentSession) -> Vec<(u64, String)> {
    let hints = session
        .request(
            "textDocument/inlayHint",
            json!({
                "textDocument": {"uri": session.uri()},
                "range": {
                    "start": {"line": 0, "character": 0},
                    "end": {"line": 100, "character": 0}
                }
            }),
        )
        .await;
    hints
        .as_array()
        .unwrap_or_else(|| panic!("expected inlay hints, got {hints}"))
        .iter()
        .filter_map(|hint| {
            Some((
                hint["position"]["line"].as_u64()?,
                hint["label"].as_str()?.to_string(),
            ))
        })
        .collect()
}

async fn inlay_hints(session: &mut DocumentSession) -> Vec<Value> {
    session
        .request(
            "textDocument/inlayHint",
            json!({
                "textDocument": {"uri": session.uri()},
                "range": {
                    "start": {"line": 0, "character": 0},
                    "end": {"line": 100, "character": 0}
                }
            }),
        )
        .await
        .as_array()
        .cloned()
        .expect("expected inlay hints")
}

/// The inline values of the whole document, each with the line it starts on.
async fn inline_values(session: &mut DocumentSession) -> Vec<(u64, String)> {
    let whole = json!({"start": {"line": 0, "character": 0}, "end": {"line": 100, "character": 0}});
    let response = session
        .request(
            "textDocument/inlineValue",
            json!({
                "textDocument": {"uri": session.uri()},
                "range": whole,
                "context": {"frameId": 0, "stoppedLocation": {
                    "start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}
                }}
            }),
        )
        .await;
    response_array(&response)
        .iter()
        .map(|value| {
            (
                value["range"]["start"]["line"].as_u64().unwrap_or_default(),
                value["text"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

/// The texts of the inline values of the whole document.
async fn inline_value_texts(session: &mut DocumentSession) -> Vec<String> {
    inline_values(session)
        .await
        .into_iter()
        .map(|(_, text)| text)
        .collect()
}

/// Decodes a complete semantic-token response into absolute positions and classifications.
async fn semantic_tokens(session: &mut DocumentSession) -> Vec<(u64, u64, u64, u64)> {
    let response = session
        .request(
            "textDocument/semanticTokens/full",
            json!({"textDocument": {"uri": session.uri()}}),
        )
        .await;
    let encoded = response_array(&response["data"]);
    let mut line = 0;
    let mut character = 0;
    encoded
        .as_chunks::<5>()
        .0
        .iter()
        .map(|token| {
            let delta_line = token[0]
                .as_u64()
                .expect("token line delta should be numeric");
            let delta_character = token[1]
                .as_u64()
                .expect("token character delta should be numeric");
            if delta_line == 0 {
                character += delta_character;
            } else {
                line += delta_line;
                character = delta_character;
            }
            (
                line,
                character,
                token[3].as_u64().expect("token type should be numeric"),
                token[4]
                    .as_u64()
                    .expect("token modifiers should be numeric"),
            )
        })
        .collect()
}

/// Shortening, emptying, and restoring Unicode documents must leave full-token requests usable.
#[tokio::test]
async fn semantic_tokens_survive_document_replacements() {
    let original = "longName = \"é😀\"\nsecondName = longName\nsecondName\n";
    let mut session = DocumentSession::open(original).await;
    let expected = semantic_tokens(&mut session).await;
    assert!(!expected.is_empty());
    for replacement in ["x\n", "", "\"é😀\"\n", "x = (\n", original] {
        session.replace(replacement).await;
        let tokens = semantic_tokens(&mut session).await;
        if replacement.is_empty() {
            assert!(tokens.is_empty());
        } else {
            assert!(!tokens.is_empty(), "{replacement:?}");
        }
        if replacement == original {
            assert_eq!(tokens, expected);
        }
    }
    session.shutdown().await;
}

fn token_at(
    tokens: &[(u64, u64, u64, u64)],
    source: &str,
    needle: &str,
    occurrence: usize,
) -> (u64, u64) {
    let position = position(source, needle, occurrence);
    let line = position["line"]
        .as_u64()
        .expect("fixture line should be numeric");
    let character = position["character"]
        .as_u64()
        .expect("fixture character should be numeric");
    tokens
        .iter()
        .find_map(|(token_line, token_character, token_type, modifiers)| {
            (*token_line == line && *token_character == character)
                .then_some((*token_type, *modifiers))
        })
        .unwrap_or_else(|| panic!("missing semantic token for {needle:?} occurrence {occurrence}"))
}

#[tokio::test]
async fn unassigned_symbols_use_plain_variable_tokens_until_their_binding() {
    let source = "a = b\nZZ[a, b, c]\nb = c\n";
    let mut session = DocumentSession::open(source).await;
    let tokens = semantic_tokens(&mut session).await;
    let variable = session.semantic_token_type("variable");
    let unassigned = (variable, 0);
    let algebraic = session.semantic_token_modifier("algebraic");
    let generator = (variable, algebraic);
    let declared_generator = (
        variable,
        algebraic | session.semantic_token_modifier("declaration"),
    );

    for occurrence in [0, 1] {
        assert_eq!(token_at(&tokens, source, "a", occurrence).0, variable);
    }
    // A bare constructor binds its generators, as Macaulay2 assigns them
    // when the constructor runs; before it they are unbound.
    assert_eq!(token_at(&tokens, source, "b", 0), unassigned);
    assert_eq!(token_at(&tokens, source, "b", 1), declared_generator);
    assert_eq!(token_at(&tokens, source, "b", 2).0, variable);
    assert_eq!(token_at(&tokens, source, "c", 0), declared_generator);
    assert_eq!(token_at(&tokens, source, "c", 1), generator);

    session.shutdown().await;
}

/// Every constructor form Macaulay2 binds generators through, verified
/// against M2 v1.26.05: `class` of each generator is its ring.
#[tokio::test]
async fn every_ring_constructor_form_binds_algebraic_generators() {
    let source = concat!(
        "RR[x, y_1, z_0 .. z_2]\n",
        "x + y_1 + z_0 + z_1 + z_2\n",
        "D = QQ[eps]/ideal(eps^2)\n",
        "G = QQ[hor] ** QQ[ver]\n",
        "F = GF(8, Variable => gen)\n",
        "A = QQ[symbol pp, local qq]\n",
        "B = QQ[getSymbol \"mm\"]\n",
        "J = QQ[symbol w_0 .. symbol w_2]\n",
        "eps + hor + ver + gen + pp + qq + mm + w_1\n",
    );
    let mut session = DocumentSession::open(source).await;
    let tokens = semantic_tokens(&mut session).await;
    let variable = session.semantic_token_type("variable");
    let algebraic = session.semantic_token_modifier("algebraic");
    let generator = (variable, algebraic);
    let declared_generator = (
        variable,
        algebraic | session.semantic_token_modifier("declaration"),
    );

    for (name, occurrence) in [
        ("x", 0),
        ("y_1", 0),
        ("z_0", 0),
        ("z_2", 0),
        ("eps", 0),
        ("hor", 0),
        ("ver", 0),
        ("gen", 0),
        ("pp", 0),
        ("qq", 0),
        ("w_0", 0),
        ("w_2", 0),
    ] {
        assert_eq!(
            token_at(&tokens, source, name, occurrence),
            declared_generator,
            "{name} is declared where the constructor names it"
        );
    }
    for (name, occurrence) in [
        ("x", 1),
        ("y_1", 1),
        ("z_0", 1),
        ("z_1", 0),
        ("z_2", 1),
        ("eps", 1),
        ("eps", 2),
        ("hor", 1),
        ("ver", 1),
        ("gen", 1),
        ("pp", 1),
        ("qq", 1),
        ("mm", 1),
        ("w_1", 0),
    ] {
        assert_eq!(
            token_at(&tokens, source, name, occurrence),
            generator,
            "{name} occurrence {occurrence} refers to a generator"
        );
    }

    session.shutdown().await;
}

/// `z_1` of `z_0 .. z_2` is a variable of its own: its references are the
/// range declaring it and the accesses to that index, not the other `z_i`.
#[tokio::test]
async fn indexed_generators_are_referenced_one_index_at_a_time() {
    let source = "R = RR[x, y_1, z_0 .. z_2]\nf = z_0 + z_1 + z_2 + z_1\n";
    let mut session = DocumentSession::open(source).await;
    let uri = session.uri().to_string();
    let references_at = |needle: &'static str, occurrence| {
        json!({
            "textDocument": {"uri": uri},
            "position": position(source, needle, occurrence),
            "context": {"includeDeclaration": true}
        })
    };
    let starts = |result: &Value| {
        response_array(result)
            .iter()
            .map(|location| {
                let start = &location["range"]["start"];
                (
                    start["line"].as_u64().unwrap(),
                    start["character"].as_u64().unwrap(),
                )
            })
            .collect::<Vec<_>>()
    };

    let middle = references_at("z_1", 0);
    let middle = session.request("textDocument/references", middle).await;
    assert_eq!(
        starts(&middle),
        [(0, 15), (1, 10), (1, 22)],
        "the range declares z_1: {middle}"
    );
    let endpoint = references_at("z_0", 1);
    let endpoint = session.request("textDocument/references", endpoint).await;
    assert_eq!(starts(&endpoint), [(0, 15), (1, 4)], "{endpoint}");

    session.shutdown().await;
}

#[tokio::test]
async fn loop_parameters_are_scoped_bindings_across_lsp_capabilities() {
    let source = concat!(
        "for loopVar in outer do (for loopVar in inner do use loopVar; use loopVar)\n",
        "use loopVar\n",
        "unknownName 1\n",
        "unknownName 2\n",
    );
    let mut session = DocumentSession::open(source).await;
    let tokens = semantic_tokens(&mut session).await;
    let parameter = session.semantic_token_type("parameter");

    for occurrence in 0..=3 {
        assert_eq!(
            token_at(&tokens, source, "loopVar", occurrence).0,
            parameter,
            "loop declaration and uses should be parameter tokens"
        );
    }
    assert_ne!(
        token_at(&tokens, source, "loopVar", 4).0,
        parameter,
        "the same spelling after the loop is outside its binding"
    );

    let inner_references = session
        .request(
            "textDocument/references",
            json!({
                "textDocument": {"uri": session.uri()},
                "position": position(source, "loopVar", 2),
                "context": {"includeDeclaration": true}
            }),
        )
        .await;
    assert_eq!(
        response_array(&inner_references).len(),
        2,
        "{inner_references}"
    );

    let outer_references = session
        .request(
            "textDocument/references",
            json!({
                "textDocument": {"uri": session.uri()},
                "position": position(source, "loopVar", 3),
                "context": {"includeDeclaration": true}
            }),
        )
        .await;
    assert_eq!(
        response_array(&outer_references).len(),
        2,
        "{outer_references}"
    );

    let highlights = session
        .request(
            "textDocument/documentHighlight",
            json!({
                "textDocument": {"uri": session.uri()},
                "position": position(source, "loopVar", 2)
            }),
        )
        .await;
    assert_eq!(response_array(&highlights).len(), 2, "{highlights}");

    let unassigned_references = session
        .request(
            "textDocument/references",
            json!({
                "textDocument": {"uri": session.uri()},
                "position": position(source, "unknownName", 0),
                "context": {"includeDeclaration": true}
            }),
        )
        .await;
    assert_eq!(
        response_array(&unassigned_references).len(),
        2,
        "{unassigned_references}"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn control_markers_and_prefixed_symbols_are_symmetric_over_lsp() {
    let source = concat!(
        "value = 1\n",
        "#value\n",
        "value\n",
        "f := x -> if x then return x else return 0\n",
        "for item to 3 do if item then break else continue\n",
    );
    let mut session = DocumentSession::open(source).await;

    let prefixed_references = session
        .request(
            "textDocument/references",
            json!({
                "textDocument": {"uri": session.uri()},
                "position": position(source, "value", 1),
                "context": {"includeDeclaration": true}
            }),
        )
        .await;
    assert_eq!(
        response_array(&prefixed_references).len(),
        3,
        "{prefixed_references}"
    );

    let arrow_highlights = session
        .request(
            "textDocument/documentHighlight",
            json!({
                "textDocument": {"uri": session.uri()},
                "position": position(source, "->", 0)
            }),
        )
        .await;
    assert_eq!(
        response_array(&arrow_highlights).len(),
        3,
        "{arrow_highlights}"
    );

    for keyword in ["for", "to 3", "do if"] {
        let loop_highlights = session
            .request(
                "textDocument/documentHighlight",
                json!({
                    "textDocument": {"uri": session.uri()},
                    "position": position(source, keyword, 0)
                }),
            )
            .await;
        assert_eq!(
            response_array(&loop_highlights).len(),
            5,
            "cursor on {keyword:?}: {loop_highlights}"
        );
    }

    session.shutdown().await;
}

#[tokio::test]
async fn diverging_error_branches_do_not_widen_inferred_types() {
    let source = concat!(
        "value := if condition then error \"bad\" else 1\n",
        "value\n",
        "f := x -> if condition then error \"bad\" else 2\n",
    );
    let mut session = DocumentSession::open(source).await;

    assert_eq!(hover_type_at(&mut session, 1, 0).await, "ZZ");
    let labels = inlay_labels(&mut session).await;
    assert!(
        labels.iter().filter(|label| label.as_str() == "ZZ").count() >= 2,
        "the assignment and lambda result should both remain ZZ: {labels:?}"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn method_codomains_are_annotations_and_all_known_types_are_configurable() {
    let source = concat!(
        "p = method(TypicalValue => List)\n",
        "p(ZZ) := Array => x -> [x]\n",
        "literalSequence = (1, \"a\", {2, 3})\n",
    );
    let mut session = DocumentSession::open(source).await;
    let tokens = semantic_tokens(&mut session).await;
    assert_eq!(
        token_at(&tokens, source, "Array", 0).0,
        session.semantic_token_type("decorator")
    );

    session.show_default_inlay_hint_anchors().await;
    let calm = inlay_labels_by_line(&mut session).await;
    assert!(
        calm.iter().all(|(line, _)| *line != 2),
        "literal sequences should be trivial by default: {calm:?}"
    );

    session.show_every_known_inlay_hint_type().await;
    let complete = inlay_labels_by_line(&mut session).await;
    assert!(
        complete
            .iter()
            .any(|(line, label)| *line == 2 && label == "Sequence"),
        "showLiteral should expose the literal sequence type: {complete:?}"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn control_flow_conditions_require_booleans_without_function_coloring() {
    let source = concat!(
        "load \"related.m2\"\n",
        "while i do 2;\n",
        "while i == 0 do 2;\n",
        "while i(0) do 2;\n",
        "while true do 2;\n",
        "condition := true\n",
        "while condition do 2;\n",
        "while 1 do 2;\n",
        "if j then 2 else 3\n",
        "if false then 2 else 3\n",
        "if condition then 2 else 3\n",
        "if 1 then 2 else 3\n",
        "callable = value -> value\n",
        "if callable then 2 else 3\n",
        "if #(callable \\ {1}) > 0 then 2 else 3\n",
    );
    let mut session =
        DocumentSession::open_with_related(source, "i = value -> value\nj = value -> value\n")
            .await;
    let tokens = semantic_tokens(&mut session).await;
    let unassigned = (session.semantic_token_type("variable"), 0);

    assert_eq!(token_at(&tokens, source, "i", 1), unassigned);
    assert_eq!(token_at(&tokens, source, "i == 0", 0), unassigned);
    assert_eq!(
        token_at(&tokens, source, "i(0)", 0).0,
        session.semantic_token_type("function")
    );
    assert_eq!(token_at(&tokens, source, "j", 0), unassigned);
    assert_eq!(
        token_at(&tokens, source, "callable", 1).0,
        session.semantic_token_type("variable")
    );
    assert_eq!(
        token_at(&tokens, source, "callable", 2).0,
        session.semantic_token_type("function")
    );
    assert_eq!(session.diagnostic_lines("T02"), vec![1, 7, 8, 11, 13]);

    session.shutdown().await;
}

#[tokio::test]
async fn comparison_conditions_default_to_boolean_unless_a_codomain_is_recorded() {
    let source = concat!(
        "if left == right then 1\n",
        "if left === right then 1\n",
        "if left != right then 1\n",
        "if left =!= right then 1\n",
        "if left < right then 1\n",
        "if left <= right then 1\n",
        "if left > right then 1\n",
        "if left >= right then 1\n",
        "ZZ == ZZ := Function => (left, right) -> (value -> value)\n",
        "if 1 == 2 then 1\n",
    );
    let session = DocumentSession::open(source).await;

    assert_eq!(session.diagnostic_lines("T02"), vec![9]);

    session.shutdown().await;
}

#[tokio::test]
async fn unknown_condition_types_remain_possible_booleans() {
    let source = concat!(
        "predicate = method()\n",
        "if predicate() then 1\n",
        "callable = value -> value\n",
        "if callable then 1\n",
    );
    let session = DocumentSession::open(source).await;

    assert_eq!(session.diagnostic_lines("T02"), vec![3]);

    session.shutdown().await;
}

#[tokio::test]
async fn protected_assignments_follow_symbol_protection_and_local_scope() {
    let source = concat!(
        "allowableThreads = 7\n",
        "ZZ = 7\n",
        "(allowableThreads, (ZZ, QQ)) = (7, (8, 9))\n",
        "f = ZZ -> (ZZ = 7)\n",
        "g = () -> (ZZ := 1; ZZ = 7)\n",
        "h = () -> (ZZ = 7)\n",
        "alias = ZZ\n",
        "alias = 7\n",
        "ZZ#cache = 7\n",
        "dim ZZ := x -> 0\n",
        "ZZ := 1\n",
        "ZZ = 7\n",
    );
    let mut session = DocumentSession::open(source).await;
    assert_eq!(session.diagnostic_lines("E13"), vec![1, 2, 2, 5]);
    for diagnostic in session.diagnostics().iter().filter(|d| d["code"] == "E13") {
        assert_eq!(diagnostic["severity"], 1);
        assert_eq!(diagnostic["source"], "protected-assignment");
    }

    let tokens = semantic_tokens(&mut session).await;
    let readonly = session.semantic_token_modifier("readonly");
    assert_eq!(
        token_at(&tokens, source, "allowableThreads", 0).1 & readonly,
        0
    );
    assert_ne!(token_at(&tokens, source, "ZZ", 0).1 & readonly, 0);
    assert_eq!(token_at(&tokens, source, "alias", 0).1 & readonly, 0);
    assert_eq!(token_at(&tokens, source, "ZZ", 11).1 & readonly, 0);

    replace_and_assert_diagnostic(&mut session, "ZZ = 7\n", "E13", true).await;
    replace_and_assert_diagnostic(&mut session, "ZZ += 1\n", "E13", true).await;
    replace_and_assert_diagnostic(&mut session, "allowableThreads = 7\n", "E13", false).await;
    replace_and_assert_diagnostic(&mut session, "allowableThreads += 1\n", "E13", false).await;
    replace_and_assert_diagnostic(&mut session, "f = ZZ -> (ZZ += 1)\n", "E13", false).await;
    session.shutdown().await;
}

/// Macaulay2 accepts rebinding a package name, which loses the package; only
/// a local shadow or an unloaded package's spelling is free.
#[tokio::test]
async fn package_rebinding_is_an_error() {
    let source = concat!(
        "Core = 3\n",
        "(x, Core) = (1, 2)\n",
        "f = () -> (Core := 1; Core = 7)\n",
        "Graphics = 1\n",
        "Core#\"key\" = 7\n",
    );
    let session = DocumentSession::open(source).await;
    assert_eq!(session.diagnostic_lines("E25"), vec![0, 1]);
    assert!(session.diagnostic_lines("E13").is_empty());
    session.shutdown().await;
}

/// A rebindable library setting keeps its recorded class and accepted range;
/// globals recorded only as `null` or their own symbol take anything.
#[tokio::test]
async fn library_global_values_keep_class_and_range() {
    let source = concat!(
        "allowableThreads = matrix {{1}}\n",
        "allowableThreads = 0\n",
        "allowableThreads = 2 - 3\n",
        "allowableThreads = 4\n",
        "errorDepth = 256\n",
        "debugLevel = -1\n",
        "path = \"dir\"\n",
        "path = {\"dir\"}\n",
        "allowableThreads = f 1\n",
        "lastMatch = 3\n",
        "oo = 3\n",
        "allowableThreads += 1\n",
        "g = () -> (allowableThreads := \"x\")\n",
    );
    let session = DocumentSession::open(source).await;
    assert_eq!(session.diagnostic_lines("E26"), vec![0, 1, 2, 4, 6]);
    session.shutdown().await;
}

#[tokio::test]
async fn primary_code_analyzes_definitions_with_only_core_loaded() {
    let mut session = DocumentSession::open("ZZ = 7\n").await;
    assert_eq!(session.diagnostic_lines("E13"), vec![0]);

    let source = "ZZ = 7\n-- m2-ls: primaryCode\nallowable\n";
    session.replace(source).await;
    assert!(session.diagnostic_lines("E13").is_empty());
    let tokens = semantic_tokens(&mut session).await;
    let readonly = session.semantic_token_modifier("readonly");
    assert_eq!(token_at(&tokens, source, "ZZ", 0).1 & readonly, 0);
    assert_eq!(hover_type_at(&mut session, 0, 0).await, "Ring");

    session.replace("ZZ = 7\n").await;
    assert_eq!(session.diagnostic_lines("E13"), vec![0]);
    session
        .replace("-- m2-ls: primaryCode\nneedsPackage \"Core\"\nZZ = 7\n")
        .await;
    assert!(session.diagnostic_lines("E13").is_empty());
    session.shutdown().await;
}

#[tokio::test]
async fn primary_code_keeps_the_catalog_authoritative_and_unlinted() {
    let source =
        "-- m2-ls: primaryCode\nBinaryOperation = new HeaderType of Expression\nZZ = 7\nf=1\nBinaryOperation.synonym = \"x\"\n";
    let mut session = DocumentSession::open(source).await;
    assert!(
        session.diagnostics().is_empty(),
        "{:?}",
        session.diagnostics()
    );
    let hover = session
        .request(
            "textDocument/hover",
            json!({"textDocument": {"uri": session.uri()}, "position": {"line": 1, "character": 3}}),
        )
        .await;
    let markdown = hover["contents"]["value"].as_str().expect("a hover");
    assert!(markdown.contains("- **package**"), "{markdown}");
    let highlights = session
        .request(
            "textDocument/documentHighlight",
            json!({"textDocument": {"uri": session.uri()}, "position": {"line": 1, "character": 3}}),
        )
        .await;
    assert_eq!(highlights.as_array().map(Vec::len), Some(2), "{highlights}");
    let actions = session
        .request(
            "textDocument/codeAction",
            json!({
                "textDocument": {"uri": session.uri()},
                "range": {"start": {"line": 3, "character": 0}, "end": {"line": 3, "character": 1}},
                "context": {"diagnostics": []}
            }),
        )
        .await;
    assert!(actions.as_array().is_none_or(Vec::is_empty), "{actions}");
    let edits = session
        .request(
            "textDocument/formatting",
            json!({"textDocument": {"uri": session.uri()}, "options": {"tabSize": 4, "insertSpaces": true}}),
        )
        .await;
    assert!(edits.as_array().is_none_or(Vec::is_empty), "{edits}");
    session.shutdown().await;
}

#[tokio::test]
async fn primary_code_resolves_core_names_it_does_not_define() {
    let session = DocumentSession::open(
        "-- m2-ls: primaryCode\nneeds \"code.m2\"\nf = method()\nf Thing := x -> x\n",
    )
    .await;
    assert!(session.diagnostic_lines("E22").is_empty());
    session.shutdown().await;
}

/// Library export modifiers follow indexed binding protection and exclude local
/// aliases and selected keys; a package name is a namespace, never a
/// configuration parameter, even quoted.
#[tokio::test]
async fn indexed_library_modifiers_follow_binding_protection() {
    let source = "ZZ\nallowableThreads\nalias = ZZ\nalias\nf = ZZ -> ZZ\nCore\nloadedPackages\nsymbol Core\nalias.allowableThreads\n";
    let mut session = DocumentSession::open(source).await;
    let tokens = semantic_tokens(&mut session).await;
    let constant = session.semantic_token_modifier("libraryConst");
    let config = session.semantic_token_modifier("libraryConfigParam");
    let library = constant | config;
    assert_eq!(token_at(&tokens, source, "ZZ", 0).1 & library, constant);
    assert_eq!(
        token_at(&tokens, source, "allowableThreads", 0).1 & library,
        config
    );
    assert_eq!(token_at(&tokens, source, "ZZ", 1).1 & library, constant);
    for occurrence in 0..2 {
        assert_eq!(
            token_at(&tokens, source, "alias", occurrence).1 & library,
            0
        );
    }
    for occurrence in 2..4 {
        assert_eq!(token_at(&tokens, source, "ZZ", occurrence).1 & library, 0);
    }
    for occurrence in 0..2 {
        assert_eq!(token_at(&tokens, source, "Core", occurrence).1 & library, 0);
    }
    assert_eq!(
        token_at(&tokens, source, "allowableThreads", 1).1 & library,
        0
    );
    assert_eq!(
        token_at(&tokens, source, "loadedPackages", 0),
        (session.semantic_token_type("variable"), config)
    );
    session.shutdown().await;
}

#[tokio::test]
async fn compiled_function_aliases_keep_compiled_but_not_binding_protection() {
    let source = "f = scan\nf\nscan\nscan = f\nscan\n";
    let mut session = DocumentSession::open(source).await;
    let tokens = semantic_tokens(&mut session).await;
    let function = session.semantic_token_type("function");
    let default_library = session.semantic_token_modifier("defaultLibrary");
    let readonly = session.semantic_token_modifier("readonly");

    for occurrence in [0, 1] {
        let (token_type, modifiers) = token_at(&tokens, source, "scan", occurrence);
        assert_eq!(token_type, function);
        assert_ne!(modifiers & default_library, 0);
    }
    for occurrence in [2, 3] {
        let (token_type, modifiers) = token_at(&tokens, source, "scan", occurrence);
        assert_eq!(token_type, function);
        assert_ne!(modifiers & default_library, 0);
    }
    for occurrence in 0..=2 {
        let (token_type, modifiers) = token_at(&tokens, source, "f", occurrence);
        assert_eq!(token_type, function);
        assert_ne!(modifiers & default_library, 0);
        assert_eq!(modifiers & readonly, 0, "a local alias is assignable");
    }

    session.shutdown().await;
}

#[tokio::test]
async fn default_library_policies_refresh_without_reopening_the_document() {
    let source = concat!(
        "needsPackage \"UserPkg\"\n",
        "needsPackage \"Graphs\"\n",
        "needsPackage \"UserPkg\"\n",
        "alias = scan\n",
        "alias\nscan\ndet\ndoc\ngcd\nZZ\nDigraph\nhelper\n",
        "newPackage \"LocalPkg\"\n",
        "ownFn = value -> value\nownFn\n",
        "endPackage \"LocalPkg\"\n",
    );
    let related = concat!(
        "newPackage \"UserPkg\"\n",
        "export {\"helper\"}\n",
        "helper = value -> value\n",
        "endPackage \"UserPkg\"\n",
    );
    let mut session = DocumentSession::open_with_related(source, related).await;
    let modifier = session.semantic_token_modifier("defaultLibrary");
    let names = [
        ("alias", 1),
        ("scan", 1),
        ("det", 0),
        ("doc", 0),
        ("gcd", 0),
        ("ZZ", 0),
        ("Digraph", 0),
        ("helper", 0),
        ("ownFn", 1),
    ];
    let default_tokens = semantic_tokens(&mut session).await;
    let selected = |tokens: &[(u64, u64, u64, u64)]| {
        names.map(|(name, occurrence)| token_at(tokens, source, name, occurrence).1 & modifier != 0)
    };
    assert_eq!(
        selected(&default_tokens),
        [true, true, false, false, false, false, false, false, false]
    );
    for (policy, expected) in [
        (
            json!("Compiled"),
            [true, true, false, true, false, false, false, false, false],
        ),
        (
            json!("Core"),
            [false, true, true, false, true, true, false, false, false],
        ),
        (
            json!("Prelude"),
            [false, true, true, true, true, true, false, false, false],
        ),
        (
            json!(["SimpleDoc", "Graphs", "UserPkg", "LocalPkg"]),
            [false, false, false, true, false, false, true, true, true],
        ),
        (
            json!("AllPackages"),
            [false, true, true, true, true, true, true, true, true],
        ),
        (json!("None"), [false; 9]),
        (json!([]), [false; 9]),
        (
            json!("CompiledFunction"),
            [true, true, false, false, false, false, false, false, false],
        ),
    ] {
        session
            .set_semantic_token_settings(json!({"defaultLibrary": policy}))
            .await;
        let tokens = semantic_tokens(&mut session).await;
        assert_eq!(selected(&tokens), expected, "policy {policy}");
    }
    session.shutdown().await;
}

#[tokio::test]
async fn registered_source_roles_drive_semantic_tokens_through_the_server() {
    let source = concat!(
        "p = method(TypicalValue => List)\n",
        "p(ZZ) := Array => x -> [x]\n",
        "f = method(Options => true)\n",
        "f(Strategy => LongPolynomial)\n",
        "R.name\n",
        "h#\"key\"\n",
        "match \"pattern\"\n",
        "needsPackage \"JSON\"\n",
    );
    let mut session = DocumentSession::open(source).await;
    let tokens = semantic_tokens(&mut session).await;

    for (needle, expected_role, description) in [
        ("ZZ", "typeParameter", "method domain"),
        ("Array", "decorator", "method codomain"),
        ("Strategy", "property", "option key"),
        ("name", "property", "quoted member key"),
        ("\"key\"", "property", "lookup key"),
        ("\"JSON\"", "namespace", "package argument"),
    ] {
        assert_eq!(
            token_at(&tokens, source, needle, 0).0,
            session.semantic_token_type(expected_role),
            "unexpected semantic role for {description}"
        );
    }

    session.shutdown().await;
}

#[tokio::test]
async fn output_references_preserve_the_referenced_cells_package_environment() {
    let source = "toJSON 1\nneedsPackage \"JSON\"\nooo\n";
    let mut session = DocumentSession::open(source).await;
    let hints = inlay_labels_by_line(&mut session).await;
    let first_cell = hints
        .iter()
        .filter(|(line, _)| *line == 0)
        .map(|(_, label)| label.as_str())
        .collect::<Vec<_>>();

    assert!(
        first_cell.iter().any(|label| label.contains("Thing")),
        "the call before needsPackage should remain unresolved: {hints:?}"
    );
    assert!(
        first_cell
            .iter()
            .all(|label| !label.contains("String") && !label.contains("MethodFunctionSingle")),
        "the later package environment leaked into the referenced cell: {hints:?}"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn source_type_descendants_are_classified_through_the_typechecker() {
    let source = "TT = new Type of Type\nTTT = new TT of HashTable\nTTT\n";
    let mut session = DocumentSession::open(source).await;
    let tokens = semantic_tokens(&mut session).await;
    let type_token = session.semantic_token_type("type");

    for line in 0..=2 {
        assert_eq!(
            tokens
                .iter()
                .find_map(|(token_line, character, token_type, _)| {
                    (*token_line == line && *character == 0).then_some(*token_type)
                }),
            Some(type_token),
            "line {} should classify its binding as a type",
            line + 1
        );
    }

    session.shutdown().await;
}

#[tokio::test]
async fn output_references_follow_prior_cell_types_without_semantic_tokens() {
    let source = concat!(
        "1\n",
        "a = oo\n",
        "\"hello\"\n",
        "b = ooo\n",
        "c = o3\n",
        "d = oooo\n",
    );
    let mut session = DocumentSession::open(source).await;

    for (line, expected) in [(1, "ZZ"), (3, "ZZ"), (4, "String"), (5, "String")] {
        assert_eq!(hover_type_at(&mut session, line, 0).await, expected);
    }

    let tokens = semantic_tokens(&mut session).await;
    for line in [1, 3, 4, 5] {
        assert!(
            tokens
                .iter()
                .all(|(token_line, character, _, _)| *token_line != line || *character != 4),
            "output reference on line {} should not have a semantic token",
            line + 1
        );
    }

    // A muted input is still output: `;` only stops the printing.
    session.replace("1\n\"hidden\";\na = oo\n").await;
    assert_eq!(hover_type_at(&mut session, 2, 0).await, "String");

    // A null output shifts `ooo` and `oooo` but leaves `oo`, and binds no `oN`.
    session
        .replace("1\n\"a\"\nnull\nb = oo\nc = o3\nd = o1\n")
        .await;
    for (line, expected) in [(3, "String"), (4, "Symbol"), (5, "ZZ")] {
        assert_eq!(hover_type_at(&mut session, line, 0).await, expected);
    }
    session
        .replace("1\n\"a\";\nnull\nc = oooo\nd = o3\ne = o2\n")
        .await;
    for (line, expected) in [(3, "ZZ"), (4, "Symbol"), (5, "String")] {
        assert_eq!(hover_type_at(&mut session, line, 0).await, expected);
    }

    // Each `;`-ended statement is its own input and takes its own number.
    session.replace("1; \"a\"\nb = o2\nc = ooo\n").await;
    assert_eq!(hover_type_at(&mut session, 1, 0).await, "String");
    assert_eq!(hover_type_at(&mut session, 2, 0).await, "String");

    // A function body reads `oo` when called, after any output.
    session.replace("1\nf = () -> (y := oo; y)\n").await;
    assert_eq!(hover_type_at(&mut session, 1, 11).await, "Thing");

    session.replace("o100 := \"hello\"\nx = o100\n").await;
    assert_eq!(hover_type_at(&mut session, 1, 0).await, "String");
    let tokens = semantic_tokens(&mut session).await;
    assert!(
        tokens
            .iter()
            .any(|(line, character, _, _)| *line == 1 && *character == 4),
        "a resolved user binding named like an output reference must retain its semantic token"
    );

    session
        .replace("x = oo\ny = o0\nz = o9\nw = oooo\nsymbol oo\n")
        .await;
    for line in 0..=3 {
        assert_eq!(hover_type_at(&mut session, line, 0).await, "Symbol");
    }

    session.replace("ooo =!= null\n").await;
    assert!(
        session.diagnostics().is_empty(),
        "an unavailable output reference is a valid unassigned Symbol: {:?}",
        session.diagnostics()
    );

    session.shutdown().await;
}

#[tokio::test]
async fn installation_and_syntax_diagnostics_run_through_the_server_pipeline() {
    let mut session = DocumentSession::open("ZZ > ZZ := (a, b) -> a\n").await;
    assert!(session.diagnostic_codes().contains(&"E02"));

    for (source, code, expected) in [
        ("ZZ * ZZ := (a, b) -> a\n", "E02", false),
        ("ZZ * ZZ := (a) -> a\n", "E03", true),
        ("ZZ * ZZ := a -> a\n", "E03", false),
        ("ZZ * ZZ = (a, b, c) -> c\n", "E03", false),
        ("ZZ * ZZ = (a, b) -> a\n", "E03", true),
        ("f = x -> x\nf ZZ := y -> y\n", "E01", true),
        ("f = method()\nf ZZ := y -> y\n", "E01", false),
        ("f = first {ideal}\nf ZZ := y -> y\n", "E01", false),
        ("X ?? Y := (x, y) -> x\n", "E01", true),
        ("?? X := x -> x\n", "E01", false),
        ("f = method()\nf ZZ = x -> x\n", "E04", true),
        ("f = x -> x\nf ZZ = y -> y\n", "E04", true),
        ("f = 1\nf ZZ = y -> y\n", "E04", false),
        ("f = method()\nf ZZ := x -> x\n", "E04", false),
        ("ZZ * ZZ = (a, b, c) -> c\n", "E04", false),
        ("if x then y\n    else z", "X01", true),
        (
            "apply(-3..3, i -> try 1/i then 1 / i except err do err)",
            "X01",
            false,
        ),
        ("if x then y else z", "X01", false),
        ("if x then y", "X01", false),
        ("f = method(Options => {strategy => 4})\n", "S01", true),
        ("f = method(Options => {Strategy => 4})\n", "S01", false),
        ("g = {limit => 10} >> o -> x -> x\n", "S01", true),
        ("g = {badName => GoodValue} >> o -> x -> x\n", "S01", true),
        ("g = {GoodName => badValue} >> o -> x -> x\n", "S01", true),
        ("g = {GoodName => GoodValue} >> o -> x -> x\n", "S01", false),
        ("Limit = 3\ng = {Limit => 10} >> o -> x -> x\n", "S09", true),
        ("defaultLimit = 3\ng = {Limit => defaultLimit} >> o -> x -> x\n", "S09", false),
        ("g = {Limit => 10} >> o -> x -> x\n", "S09", false),
        ("h = hashTable {1.5 => 7}\n", "E21", true),
        ("h#1.5\n", "E21", true),
        ("h#?1.5\n", "E21", true),
        ("k = 1.5\nh#k\n", "E21", true),
        ("h = hashTable {Key => 1.5}\n", "E21", false),
        ("h#1\n", "E21", false),
        ("BadName = x -> x\n", "S08", false),
        ("goodName = x -> x\n", "S08", false),
        ("f = BadName -> BadName\n", "S08", false),
        ("f = goodName -> goodName\n", "S08", false),
        ("f = T -> T\n", "S08", false),
        ("f = (T, U) -> (T, U)\n", "S08", false),
        ("f = method()\nf Type := T -> T\n", "S08", false),
        ("f = T -> (T = true; T)\n", "S08", false),
        ("f = T -> (Local := T; Local)\n", "S08", false),
        ("D = 3\n", "S08", false),
        ("f = method(Options => {badOption => 1})\n", "S08", false),
        ("f = method(Options => {badOption => 1})\n", "S01", true),
        ("f = method(Options => {GoodOption => 1, Other => 2})\n", "S08", false),
        ("f = {badOption => 1} >> o -> x -> x\n", "S08", false),
        ("f = {GoodOption => 1} >> o -> x -> x\n", "S08", false),
        ("f = x -> {badKey => 1}\n", "S08", false),
        ("badType = new Type of HashTable\n", "S08", true),
        ("GoodType = new Type of HashTable\n", "S08", false),
        ("GOODTYPE = new Type of HashTable\n", "S08", false),
        ("Widget = new Type of HashTable\ntoWidget = method()\ntoWidget ZZ := n -> new Widget\n", "S10", true),
        ("Widget = new Type of HashTable\ntoWidget = method(TypicalValue => Widget)\ntoWidget ZZ := n -> new Widget\n", "S10", false),
        ("isGood = method(TypicalValue => Boolean)\nisGood ZZ := n -> n > 0\n", "S22", false),
        ("isGood = method(TypicalValue => Boolean)\nisGood ZZ := ZZ => n -> n\n", "S22", true),
        ("isGood = method(TypicalValue => Boolean)\nisGood ZZ := Boolean => n -> n > 0\n", "S22", false),
        ("Widget = new Type of HashTable\ntoWidget = method()\ntoWidget ZZ := Widget => n -> new Widget\n", "S10", true),
        ("Widget = new Type of HashTable\ntoWidget = method(TypicalValue => Thing)\ntoWidget ZZ := n -> new Widget\n", "S10", true),
        ("Widget = new Type of HashTable\ntoWidget = method()\ntoWidget ZZ := String => n -> \"w\"\n", "S10", true),
        ("frobnicate = method()\nfrobnicate ZZ := n -> n\n", "S10", false),
        ("HashTable = new Type of Thing\nhashTable = method()\nhashTable ZZ := n -> n\n", "S10", true),
        ("MyType = new Type of HashTable\nmytype = method()\nmytype ZZ := n -> n\n", "S10", false),
        ("gb(I, strategy => 4)\n", "S01", true),
        ("hashTable {a => 1, b => 2}\n", "S01", false),
        ("new OptionTable from {a => 1}\n", "S01", false),
        (
            "apply(pairs pages, (page, tag) -> page => render(tag, () -> tag))\n",
            "S01",
            false,
        ),
        (
            "f = method(Options => {Binary => {a => 1}})\n",
            "S01",
            false,
        ),
        ("x.3\n", "X03", true),
        ("x .3\n", "X03", false),
    ] {
        replace_and_assert_diagnostic(&mut session, source, code, expected).await;
    }

    session.replace("X ?? Y := (x, y) -> x\n").await;
    let diagnostic = session
        .diagnostics()
        .iter()
        .find(|diagnostic| diagnostic["code"] == "E01")
        .expect("binary null-coalescing installation should be diagnosed");
    assert_eq!(diagnostic["severity"], 2);
    assert!(diagnostic["message"]
        .as_str()
        .is_some_and(|message| message.contains("never dispatches")));

    session.shutdown().await;
}

#[tokio::test]
async fn install_method_calls_contribute_explicit_installations() {
    let source = concat!(
        "f = method(TypicalValue => List)\n",
        "installMethod(f, ZZ, x -> [x])\n",
        "result = f 1\n",
        "result\n",
        "Accumulator = new Type\n",
        "installMethod(symbol +=, Accumulator, (left, right) -> left)\n",
        "installMethod(symbol <-, String, peek)\n",
    );
    let mut session = DocumentSession::open(source).await;

    assert_eq!(hover_type_at(&mut session, 3, 0).await, "List");
    assert!(
        !session.diagnostic_codes().contains(&"E02"),
        "explicit operator installation must not require Flexible: {:?}",
        session.diagnostics()
    );
    assert!(
        !session.diagnostic_codes().contains(&"E03"),
        "explicit installation arity should follow the installed callable form: {:?}",
        session.diagnostics()
    );
    assert!(!session.diagnostic_codes().contains(&"E09"));

    let tokens = semantic_tokens(&mut session).await;
    let type_parameter = session.semantic_token_type("typeParameter");
    for line in [1, 5, 6] {
        assert!(
            tokens
                .iter()
                .any(|(token_line, _, token_type, _)| *token_line == line
                    && *token_type == type_parameter),
            "missing explicit installation type role on line {}: {tokens:?}",
            line + 1
        );
    }

    for source in [
        "String <- Thing := (left, right) -> left\n",
        "(String <- Thing) := (left, right) -> left\n",
    ] {
        session.replace(source).await;
        assert_eq!(session.diagnostic_lines("E09"), vec![0]);
    }

    session.shutdown().await;
}

#[tokio::test]
async fn new_expressions_are_method_installation_heads() {
    let source = concat!(
        "M = new Type of BasicList\n",
        "new Type of BasicList from Function := (target, parent, convert) -> hashTable {}\n",
        "new M from (ZZ, ZZ) := (target, left, right) -> {left, right}\n",
        "new M := target -> {}\n",
    );
    let mut session = DocumentSession::open(source).await;
    assert!(
        !session.diagnostic_codes().contains(&"E03"),
        "valid new installations should have their complete runtime arity: {:?}",
        session.diagnostics()
    );

    session
        .replace("M = new Type\nnew M from ZZ := (value) -> value\n")
        .await;
    assert_eq!(session.diagnostic_lines("E03"), vec![1]);
    session.shutdown().await;
}

#[tokio::test]
async fn lexical_types_and_operator_methods_respect_scope_and_source_order() {
    let source = concat!(
        "f := () -> (T := new Type of HashTable; T)\n",
        "T ZZ = (a, b, c, d) -> a\n",
        "if 1 + 2 then 3\n",
        "ZZ + ZZ := Boolean => (a, b) -> true\n",
    );
    let session = DocumentSession::open(source).await;

    assert_eq!(session.diagnostic_lines("E03"), Vec::<u64>::new());
    assert_eq!(session.diagnostic_lines("T02"), vec![2]);

    session.shutdown().await;
}

#[tokio::test]
async fn unresolved_package_types_do_not_leak_into_core_completion() {
    let mut session = DocumentSession::open("Simplicial\n").await;
    let labels = session.completion_labels("Simplicial", 0).await;

    assert!(!labels
        .iter()
        .any(|label| { matches!(label.as_str(), "SimplicialComplex" | "SimplicialMap") }));

    session.shutdown().await;
}

#[tokio::test]
async fn ring_constructor_aliases_resolve_in_their_lexical_scope() {
    let source = "f := () -> (P := QQ; R := P[x]; x)\n";
    let mut session = DocumentSession::open(source).await;

    assert_eq!(hover_type_at(&mut session, 0, 32).await, "R");

    session.shutdown().await;
}

#[tokio::test]
async fn inlay_hint_ranges_are_end_exclusive() {
    let source = "x = 1\ny = 2\n";
    let mut session = DocumentSession::open(source).await;
    let hints = session
        .request(
            "textDocument/inlayHint",
            json!({
                "textDocument": {"uri": session.uri()},
                "range": {
                    "start": {"line": 0, "character": 0},
                    "end": {"line": 1, "character": 1}
                }
            }),
        )
        .await;

    assert!(response_array(&hints)
        .iter()
        .all(|hint| { hint["position"] != json!({"line": 1, "character": 1}) }));

    session.shutdown().await;
}

#[tokio::test]
async fn method_codomain_diagnostics_offer_annotation_quick_fixes() {
    let mut session = DocumentSession::open("f ZZ := x -> [x]\n").await;
    let missing = session
        .diagnostics()
        .iter()
        .find(|diagnostic| diagnostic["code"] == "T03")
        .expect("a directly deduced missing codomain should produce a hint")
        .clone();
    assert_eq!(missing["severity"], 4);
    assert!(missing["message"]
        .as_str()
        .is_some_and(|message| message.contains("`Array`")));
    assert_eq!(
        missing["range"],
        json!({
            "start": {"line": 0, "character": 0},
            "end": {"line": 0, "character": 4}
        })
    );

    let uri = session.uri().to_string();
    let actions = session
        .request(
            "textDocument/codeAction",
            json!({
                "textDocument": {"uri": uri},
                "range": missing["range"],
                "context": {"diagnostics": [missing]}
            }),
        )
        .await;
    let add = response_array(&actions)
        .iter()
        .find(|action| action["title"] == "Add codomain annotation")
        .expect("the missing-codomain hint should carry a quick fix");
    assert_eq!(add["kind"], "quickfix");
    assert_eq!(add["edit"]["changes"][&uri][0]["newText"], "Array => ");
    assert_eq!(
        add["edit"]["changes"][&uri][0]["range"],
        json!({
            "start": {"line": 0, "character": 8},
            "end": {"line": 0, "character": 8}
        })
    );

    session.replace("f ZZ := List => x -> [x]\n").await;
    let mismatch = session
        .diagnostics()
        .iter()
        .find(|diagnostic| diagnostic["code"] == "T04")
        .expect("an incompatible explicit codomain should produce a warning")
        .clone();
    assert_eq!(mismatch["severity"], 2);

    let actions = session
        .request(
            "textDocument/codeAction",
            json!({
                "textDocument": {"uri": uri},
                "range": mismatch["range"],
                "context": {"diagnostics": [mismatch]}
            }),
        )
        .await;
    // No quick fix repairs the mismatch; documentation is an independent refactor.
    let offered = response_array(&actions)
        .iter()
        .filter(|action| action["kind"] == "quickfix")
        .map(|action| {
            (
                action["title"].as_str().unwrap_or_default().to_string(),
                action["edit"]["changes"][&uri][0]["newText"].clone(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        offered,
        vec![
            (
                "Disable T04 on this line".to_string(),
                json!("-- m2-ls: disable-next-line T04\n")
            ),
            (
                "Disable T04 in this file".to_string(),
                json!("-- m2-ls: disable T04\n")
            ),
        ]
    );
    session
        .replace("-- m2-ls: disable-next-line T04\nf ZZ := List => x -> [x]\n")
        .await;
    assert!(!session.diagnostic_codes().contains(&"T04"));

    for source in [
        "f ZZ := Array => x -> [x]\n",
        "f ZZ := VisibleList => x -> [x]\n",
        "f ZZ := x -> x\n",
    ] {
        session.replace(source).await;
        assert!(
            !session.diagnostic_codes().contains(&"T04"),
            "a correct or compatible codomain must not warn: {:?}",
            session.diagnostics()
        );
    }
    assert!(session.diagnostic_codes().contains(&"T03"));
    assert!(session
        .diagnostics()
        .iter()
        .any(|diagnostic| diagnostic["code"] == "T03"
            && diagnostic["message"]
                .as_str()
                .is_some_and(|message| message.contains("`ZZ`"))));

    session.replace("f ZZ := x -> mystery x\n").await;
    assert!(!session.diagnostic_codes().contains(&"T03"));

    session.replace("f ZZ :=\nf QQ := List => x -> {x}\n").await;
    assert!(
        session.diagnostic_lines("T03").is_empty(),
        "every link of a chain shares its last link's annotation"
    );
    session.replace("f ZZ :=\nf QQ := x -> {x}\n").await;
    assert_eq!(
        session.diagnostic_lines("T03"),
        [1],
        "a chain's shared lambda is annotated once, on its last link"
    );

    session
        .replace("g = method(Dispatch => Thing, TypicalValue => List)\ng ZZ := x -> {x}\n")
        .await;
    assert!(
        !session.diagnostic_codes().contains(&"T03"),
        "a codomain equal to the inherited TypicalValue must not be suggested: {:?}",
        session.diagnostics()
    );

    session
        .replace("g = method(Dispatch => Thing, TypicalValue => List)\ng ZZ := x -> [x]\n")
        .await;
    assert!(
        session.diagnostic_codes().contains(&"T03"),
        "a codomain overriding the inherited TypicalValue is still worth suggesting"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn shared_method_codomain_is_declared_once_as_the_typical_value() {
    // The declaration follows another statement: its cell starts mid-file.
    let source = "n = 1\nf = method(Dispatch => {Type})\nf ZZ := T -> true\nf QQ := T -> false\n";
    let mut session = DocumentSession::open(source).await;
    let uri = session.uri().to_string();
    let hints = session
        .diagnostics()
        .iter()
        .filter(|diagnostic| diagnostic["code"] == "T03")
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(hints.len(), 2, "both installations deduce Boolean");

    let actions = session
        .request(
            "textDocument/codeAction",
            json!({
                "textDocument": {"uri": uri},
                "range": hints[0]["range"],
                "context": {"diagnostics": [hints[0]]}
            }),
        )
        .await;
    let actions = response_array(&actions);
    let declare = &actions[0];
    assert_eq!(declare["title"], "Declare `TypicalValue => Boolean` on `f`");
    assert_eq!(declare["isPreferred"], true);
    let insertion = json!({"line": 1, "character": 29});
    assert_eq!(
        declare["edit"]["changes"][&uri][0],
        json!({
            "range": {"start": insertion, "end": insertion},
            "newText": ", TypicalValue => Boolean"
        })
    );
    assert!(
        actions
            .iter()
            .any(|action| action["title"] == "Add codomain annotation"),
        "annotating the one installation stays available"
    );

    let fix_all = actions
        .iter()
        .find(|action| action["title"] == "Fix all in file")
        .expect("the hints feed the file-wide fix");
    assert_eq!(
        fix_all["edit"]["changes"][&uri],
        json!([{
            "range": {"start": insertion, "end": insertion},
            "newText": ", TypicalValue => Boolean"
        }]),
        "the shared declaration is inserted once, not per installation"
    );

    session
        .replace("n = 1\nf = method(Dispatch => {Type}, TypicalValue => Boolean)\nf ZZ := T -> true\nf QQ := T -> false\n")
        .await;
    assert!(!session.diagnostic_codes().contains(&"T03"));

    session.shutdown().await;
}

#[tokio::test]
async fn methods_with_options_install_functions_of_the_option_table() {
    let mut session = DocumentSession::open("f = method()\nf\n").await;
    for (declaration, class) in [
        ("method()", "MethodFunction"),
        ("method(Options => {Y => 1})", "MethodFunctionWithOptions"),
        ("method(Options => {})", "MethodFunctionWithOptions"),
        ("method(Options => false)", "MethodFunctionWithOptions"),
        ("method(Options => null)", "MethodFunction"),
        (
            "method(Options => {Binary => true})",
            "MethodFunctionWithOptions",
        ),
        ("method(Dispatch => Thing)", "MethodFunctionSingle"),
        (
            "method(Options => {}, Dispatch => Type)",
            "MethodFunctionSingle",
        ),
        (
            "method(Binary => true, Options => true)",
            "MethodFunctionBinary",
        ),
    ] {
        session.replace(&format!("f = {declaration}\nf\n")).await;
        assert_eq!(
            hover_type_at(&mut session, 1, 0).await,
            class,
            "{declaration}"
        );
    }

    // With options, the domain types the arguments of the returned function;
    // without them, the installed function's only parameter.
    session
        .replace(concat!(
            "foo = method(Options => {Y => 1})\n",
            "foo ZZ := opt -> x -> x + opt.Y\n",
            "bar = method()\n",
            "bar ZZ := opt -> x -> x + 1\n",
            "baz = method(Options => {Y => 1})\n",
            "baz ZZ := ZZ => opt -> x -> x + opt.Y\n",
            "y := baz 1\n",
            "y\n",
            "qux = method(Options => true)\n",
            "qux ZZ := ZZ => {Y => 1} >> o -> x -> x + o.Y\n",
            "z := qux 1\n",
            "z\n",
        ))
        .await;
    assert_eq!(hover_type_at(&mut session, 9, 38).await, "ZZ");
    assert_eq!(hover_type_at(&mut session, 11, 0).await, "ZZ");
    assert_eq!(hover_type_at(&mut session, 1, 22).await, "ZZ");
    assert_eq!(hover_type_at(&mut session, 3, 10).await, "ZZ");
    let option_table = session
        .request(
            "textDocument/hover",
            json!({
                "textDocument": {"uri": session.uri()},
                "position": {"line": 1, "character": 10}
            }),
        )
        .await;
    assert!(
        !option_table["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("- **class** `ZZ`"),
        "the option table is not the domain argument: {option_table}"
    );
    assert_eq!(hover_type_at(&mut session, 7, 0).await, "ZZ");

    session
        .replace(concat!(
            "f = method(Options => {})\n",
            "f(ZZ,ZZ) := (x,y) -> x + y\n",
            "f(QQ,QQ) := o -> (x,y) -> x + y\n",
            "f(RR,RR) := o -> (x,y,z) -> x\n",
            "g = method()\n",
            "g(ZZ,ZZ) := (x,y) -> x + y\n",
            "gb String := o -> x -> x\n",
            "intersect(String,String) := o -> (x,y) -> x\n",
        ))
        .await;
    assert_eq!(session.diagnostic_lines("E03"), vec![1, 3]);
    let option_table_arity = session
        .diagnostics()
        .iter()
        .find(|diagnostic| diagnostic["range"]["start"]["line"] == 1)
        .and_then(|diagnostic| diagnostic["message"].as_str())
        .unwrap()
        .to_string();
    assert!(
        option_table_arity.contains("`f` takes options")
            && option_table_arity.contains("opts -> (x1, x2) -> …"),
        "{option_table_arity}"
    );

    // Each way of passing options admits one installed form: an option table
    // takes `o -> x -> …`, forwarded options `{…} >> o -> x -> …`, and no
    // options `x -> …` (a lambda returning a lambda is then a functional value).
    session
        .replace(concat!(
            "foo = method(Options => {Foo => 1, Bar => true})\n",
            "bar = method(Options => true)\n",
            "m = method()\n",
            "foo ZZ := o -> x -> f(o, x)\n",
            "foo QQ := print\n",
            "foo RR := {} >> o -> print\n",
            "bar ZZ := {} >> o -> print\n",
            "bar QQ := o -> x -> f(o, x)\n",
            "bar RR := print\n",
            "m ZZ := o -> x -> f(o, x)\n",
            "m QQ := print\n",
            "m RR := {} >> o -> print\n",
            "codim String := {} >> o -> x -> x\n",
            "gb String := o -> x -> x\n",
            "local := o -> x -> x\n",
            "foo String := local\n",
        ))
        .await;
    assert_eq!(session.diagnostic_lines("E11"), vec![4, 5, 7, 8]);
    assert_eq!(session.diagnostic_lines("E12"), vec![11]);
    assert!(!session.diagnostic_codes().contains(&"E03"));

    // The codomain is the value of the function receiving the arguments, and
    // its annotation precedes the installed function.
    for (source, codomain) in [
        (
            "foo = method(Options => {Y => 1})\nfoo ZZ := opt -> x -> [x]\n",
            "Array",
        ),
        (
            "bar = method()\nbar ZZ := opt -> x -> [x]\n",
            "FunctionClosure",
        ),
        (
            "qux = method(Options => true)\nqux ZZ := {} >> o -> x -> [x]\n",
            "Array",
        ),
    ] {
        session.replace(source).await;
        let missing = session
            .diagnostics()
            .iter()
            .find(|diagnostic| diagnostic["code"] == "T03")
            .unwrap_or_else(|| panic!("expected a codomain hint for {source}"))
            .clone();
        let uri = session.uri().to_string();
        let actions = session
            .request(
                "textDocument/codeAction",
                json!({
                    "textDocument": {"uri": uri},
                    "range": missing["range"],
                    "context": {"diagnostics": [missing]}
                }),
            )
            .await;
        let edit = &response_array(&actions)
            .iter()
            .find(|action| action["title"] == "Add codomain annotation")
            .unwrap_or_else(|| panic!("expected a codomain quick fix for {source}"))["edit"]
            ["changes"][&uri][0];
        assert_eq!(edit["newText"], format!("{codomain} => "), "{source}");
        assert_eq!(edit["range"]["start"]["character"], 10, "{source}");
    }

    session.shutdown().await;
}

#[tokio::test]
async fn nonexact_call_arguments_join_every_possible_dispatch_codomain() {
    let source = concat!(
        "children CstNode := List => node -> apply(childRawIndices node, rawIndex ->\n",
        "    cstNodeAt(node.CstOwner, append(node.CstPath, rawIndex)))\n",
    );
    let mut session = DocumentSession::open(source).await;

    assert!(
        !session.diagnostic_codes().contains(&"T04"),
        "an argument inferred only as Thing must not select the exact Thing overload: {:?}",
        session.diagnostics()
    );

    let hover = session.request_at("textDocument/hover", "apply", 0).await;
    let markdown = hover["contents"]["value"]
        .as_str()
        .unwrap_or_else(|| panic!("expected apply hover markdown, got {hover}"));
    assert!(
        !markdown.starts_with("```macaulay2\napply(Thing, Function) -> Iterator"),
        "a nonexact Thing range must not pin the Thing overload: {markdown}"
    );
    for signature in [
        "apply(BasicList, Function) -> BasicList",
        "apply(ZZ, Function) -> List",
        "apply(String, Function) -> Sequence",
        "apply(Thing, Function) -> Iterator",
    ] {
        assert!(
            markdown.contains(signature),
            "the possible dispatch range should contain {signature}: {markdown}"
        );
    }

    session
        .replace(concat!(
            "rangeResult = apply(mystery value, identity)\n",
            "integerResult = apply(3, identity)\n",
            "stringResult = apply(\"x\", identity)\n",
            "rangeResult\n",
            "integerResult\n",
            "stringResult\n",
        ))
        .await;
    assert_eq!(
        hover_type_at(&mut session, 3, 0).await,
        "BasicList | Iterator"
    );
    assert_eq!(hover_type_at(&mut session, 4, 0).await, "List");
    assert_eq!(hover_type_at(&mut session, 5, 0).await, "Sequence");

    session.shutdown().await;
}

#[tokio::test]
async fn declarative_diagnostics_expose_their_coupled_quick_fixes() {
    let cases = [
        ("x#0 := 1\n", "X05", "Use `=` for part assignment", "="),
        (
            "f = method()\nf ZZ = x -> x\n",
            "E04",
            "Use `:=` for method installation",
            ":=",
        ),
        (
            "f = method(Options => {strategy => 4})\n",
            "S01",
            "Capitalize option key",
            "Strategy",
        ),
        (
            "value = if value === null then fallback else value\n",
            "S04",
            "Use `??=` coalescing assignment",
            "value ??= fallback",
        ),
        (
            "if candidate =!= null then candidate else fallback\n",
            "S04",
            "Use `??` coalescence",
            "candidate ?? fallback",
        ),
        (
            "f = method(Options => {Verbose => false})\nf ZZ := o -> n -> n\nf(1, Verbos => true)\n",
            "E16",
            "Replace with `Verbose`",
            "Verbose",
        ),
    ];
    let mut session = DocumentSession::open(cases[0].0).await;

    for (source, code, title, replacement) in cases {
        session.replace(source).await;
        let diagnostic = session
            .diagnostics()
            .iter()
            .find(|diagnostic| diagnostic["code"] == code)
            .unwrap_or_else(|| panic!("expected {code} for `{source}`"))
            .clone();
        let uri = session.uri().to_string();
        let response = session
            .request(
                "textDocument/codeAction",
                json!({
                    "textDocument": {"uri": uri.clone()},
                    "range": diagnostic["range"],
                    "context": {"diagnostics": [diagnostic]}
                }),
            )
            .await;
        assert!(
            !response.is_null(),
            "expected `{title}` action for `{source}`"
        );
        let action = response_array(&response)
            .iter()
            .find(|action| action["title"] == title)
            .unwrap_or_else(|| panic!("expected `{title}` action for `{source}`"));
        assert_eq!(action["edit"]["changes"][&uri][0]["newText"], replacement);
    }

    session.shutdown().await;
}

/// Early-return null guards share the simplification hint and preferred quick fix.
/// The edit keeps the statement terminator and is withheld when a result is
/// consumed, an else branch exists, or evaluating the subject may fail.
#[tokio::test]
async fn null_return_guards_offer_simplification_hints_and_quick_fixes() {
    let mut session = DocumentSession::open("").await;
    for (guard, replacement) in [
        ("if x === null then\n        return y", "x ?? return y"),
        ("if null === x then return y", "x ?? return y"),
        ("if x === null then (return y)", "x ?? return y"),
        ("if x === null then return", "x ?? return"),
        (
            "if (try lookup x) === null then return y",
            "lookup x ?? return y",
        ),
    ] {
        session
            .replace(&format!("f = x -> (\n    {guard};\n    x\n)\n"))
            .await;
        let diagnostic = session
            .diagnostics()
            .iter()
            .find(|diagnostic| diagnostic["code"] == "S11")
            .unwrap_or_else(|| panic!("expected simplification hint for `{guard}`"))
            .clone();
        assert_eq!(diagnostic["severity"], 4);
        assert_eq!(
            diagnostic["message"],
            format!("This expression can be simplified to `{replacement}`")
        );
        let uri = session.uri().to_string();
        let response = session
            .request(
                "textDocument/codeAction",
                json!({
                    "textDocument": {"uri": uri},
                    "range": diagnostic["range"],
                    "context": {"diagnostics": [diagnostic]}
                }),
            )
            .await;
        let action = response_array(&response)
            .iter()
            .find(|action| action["title"] == "Remove redundant `null` from return statement")
            .expect("simplification quick fix");
        assert_eq!(action["kind"], "quickfix");
        assert_eq!(action["isPreferred"], true);
        let edit = &action["edit"]["changes"][&uri][0];
        assert_eq!(edit["newText"], replacement);
        assert_eq!(edit["range"]["start"], json!({"line": 1, "character": 4}));
        assert_eq!(
            edit["range"]["end"]["character"],
            guard.lines().last().expect("guard line").len()
                + if guard.contains('\n') { 0 } else { 4 }
        );
    }
    for source in [
        "f = x -> if x === null then return y\n",
        "f = x -> (result := if x === null then return y; result)\n",
        "f = x -> (if x === null then return y else z; x)\n",
        "f = x -> (if x =!= null then return y; x)\n",
        "f = x -> (if lookup x === null then return y; x)\n",
    ] {
        session.replace(source).await;
        assert!(
            session
                .diagnostics()
                .iter()
                .all(|diagnostic| diagnostic["code"] != "S11"),
            "unexpected simplification for `{source}`"
        );
    }
    session.shutdown().await;
}

/// Mapping a unary call chain offers operator composition with the same order.
/// Both quick fixes and suppressed-hint refactors preserve expression grouping;
/// shadowed `apply`, computed heads, and callback-dependent heads stay unchanged.
#[tokio::test]
async fn mapped_compositions_offer_simplification_hints_and_grouped_edits() {
    let definitions = "f = n -> n + 10\ng = n -> 2 * n\n";
    let mut session = DocumentSession::open("").await;
    for (expression, replacement) in [
        ("apply(rows, x -> f(g(x)))", "rows / f @@ g"),
        ("apply(rows, x -> f(g x))", "rows / f @@ g"),
        ("apply(rows, x -> f (g x))", "rows / f @@ g"),
        (
            "apply(rows, r -> blocksOf(contents r))",
            "rows / blocksOf @@ contents",
        ),
        (
            "apply(left | right, x -> f(g(x)))",
            "(left | right) / f @@ g",
        ),
        ("2 * apply(rows, x -> f(g(x)))", "(rows / f @@ g)"),
        ("h apply(rows, x -> f(g(x)))", "(rows / f @@ g)"),
    ] {
        for suppressed in [false, true] {
            let directive = if suppressed {
                "-- m2-ls: disable S12\n"
            } else {
                ""
            };
            let source = format!("{directive}{definitions}result = {expression}\n");
            session.replace(&source).await;
            let diagnostics = session.diagnostics().to_vec();
            let hints = diagnostics
                .iter()
                .filter(|diagnostic| diagnostic["code"] == "S12")
                .collect::<Vec<_>>();
            assert_eq!(hints.len(), usize::from(!suppressed), "{source}");
            if !suppressed {
                assert_eq!(hints[0]["severity"], 4);
            }
            let uri = session.uri().to_string();
            let line = if suppressed { 3 } else { 2 };
            let character = source
                .lines()
                .nth(line)
                .expect("mapping line")
                .find("apply")
                .expect("mapping call");
            let position = json!({"line": line, "character": character});
            let response = session
                .request(
                    "textDocument/codeAction",
                    json!({
                        "textDocument": {"uri": uri},
                        "range": {"start": position, "end": position},
                        "context": {"diagnostics": diagnostics}
                    }),
                )
                .await;
            let action = response_array(&response)
                .iter()
                .find(|action| action["title"] == "Simplify mapped composition")
                .unwrap_or_else(|| panic!("expected composition for `{source}`"));
            assert_eq!(
                action["kind"],
                if suppressed {
                    "refactor.rewrite"
                } else {
                    "quickfix"
                }
            );
            assert_eq!(action["edit"]["changes"][&uri][0]["newText"], replacement);
        }
    }
    for expression in [
        "apply(rows, x -> f(g(x), x))",
        "apply(rows, x -> f(g(x, x)))",
        "apply(rows, x -> f(g(other)))",
        "apply(rows, x -> x(g(x)))",
        "apply(rows, x -> f(x(x)))",
        "apply(rows, (x, y) -> f(g(x)))",
        "apply(rows, x -> (makeFunction x)(g(x)))",
        "apply(rows, x -> f(g(x)), extra)",
        "apply(rows, x -> (print x; f(g(x))))",
        "apply(rows, x -> f(g(print x; x)))",
        "apply(3, x -> f(g(x)))",
        "apply(rows, x -> Constructor(g(x)))",
        "apply(rows, x -> f(Constructor(x)))",
    ] {
        session
            .replace(&format!("{definitions}{expression}\n"))
            .await;
        assert!(
            session
                .diagnostics()
                .iter()
                .all(|diagnostic| diagnostic["code"] != "S12"),
            "unexpected composition for `{expression}`"
        );
    }
    for source in [
        "apply = (a, b) -> a\nf = n -> n\ng = n -> n\napply(rows, x -> f(g(x)))\n",
        "Constructor = new SelfInitializingType of List\ng = n -> n\napply({}, x -> Constructor(g(x)))\n",
    ] {
        session.replace(source).await;
        assert!(
            session
                .diagnostics()
                .iter()
                .all(|diagnostic| diagnostic["code"] != "S12"),
            "unexpected composition for `{source}`"
        );
    }
    for source in [
        "mapRows = method()\nmapRows Thing := f -> apply(rows, x -> f(g(x)))\n",
        "mapRows = method()\nmapRows Thing := g -> apply(rows, x -> f(g(x)))\n",
    ] {
        session.replace(source).await;
        assert!(
            session
                .diagnostics()
                .iter()
                .any(|diagnostic| diagnostic["code"] == "S12"),
            "a Thing parameter must not suppress composition: `{source}`"
        );
    }
    session.shutdown().await;
}

/// Strict comparisons with Boolean literals reduce to a Boolean subject or its
/// negation, including within `and`/`or`. Hints and suppressed-hint refactors
/// share the edit; non-Boolean and unknown subjects keep their explicit test.
#[tokio::test]
async fn boolean_comparisons_offer_simplification_hints_and_quick_fixes() {
    let definitions = "linked = true\nready = false\n";
    let mut session = DocumentSession::open("").await;
    for (expression, replacement) in [
        ("linked === true or ready", "linked"),
        ("linked === false or ready", "not linked"),
        ("linked =!= true and ready", "not linked"),
        ("linked =!= false and ready", "linked"),
        ("true === linked", "linked"),
        ("false === linked", "not linked"),
        ("true =!= linked", "not linked"),
        ("false =!= linked", "linked"),
        ("linked === (true)", "linked"),
        ("(linked or ready) === true", "(linked or ready)"),
        ("(linked or ready) === false", "not (linked or ready)"),
        ("(not linked) === false", "linked"),
        ("(left === right) === false", "left =!= right"),
        ("not (linked === false)", "not linked"),
    ] {
        for suppressed in [false, true] {
            let directive = if suppressed {
                "-- m2-ls: disable S13\n"
            } else {
                ""
            };
            let source = format!("{directive}{definitions}result = {expression}\n");
            session.replace(&source).await;
            let diagnostics = session.diagnostics().to_vec();
            let hints = diagnostics
                .iter()
                .filter(|diagnostic| diagnostic["code"] == "S13")
                .collect::<Vec<_>>();
            assert_eq!(hints.len(), usize::from(!suppressed), "{source}");
            if !suppressed {
                assert_eq!(hints[0]["severity"], 4);
                assert_eq!(
                    hints[0]["message"],
                    format!("This expression can be simplified to `{replacement}`")
                );
            }
            let uri = session.uri().to_string();
            let line = if suppressed { 3 } else { 2 };
            let character = source
                .lines()
                .nth(line)
                .expect("comparison line")
                .find("===")
                .or_else(|| {
                    source
                        .lines()
                        .nth(line)
                        .expect("comparison line")
                        .find("=!=")
                })
                .expect("strict comparison");
            let position = json!({"line": line, "character": character});
            let response = session
                .request(
                    "textDocument/codeAction",
                    json!({
                        "textDocument": {"uri": uri},
                        "range": {"start": position, "end": position},
                        "context": {"diagnostics": diagnostics}
                    }),
                )
                .await;
            let action = response_array(&response)
                .iter()
                .find(|action| action["title"] == "Simplify Boolean comparison")
                .unwrap_or_else(|| panic!("expected Boolean comparison rewrite for `{source}`"));
            assert_eq!(
                action["kind"],
                if suppressed {
                    "refactor.rewrite"
                } else {
                    "quickfix"
                }
            );
            assert_eq!(action["edit"]["changes"][&uri][0]["newText"], replacement);
        }
    }
    for source in [
        "linked = null\nlinked === true or false\n",
        "linked = 1\nlinked === false\n",
        "linked = \"true\"\ntrue === linked\n",
        "linked === true or false\n",
        "linked = true\nlinked === other\n",
        "linked = true\nlinked == true\n",
        "linked = true\nlinked != false\n",
        "true === false\n",
        "false =!= true\n",
        "f = true -> linked -> linked === true\n",
    ] {
        session.replace(source).await;
        assert!(
            session
                .diagnostics()
                .iter()
                .all(|diagnostic| diagnostic["code"] != "S13"),
            "unexpected Boolean rewrite for `{source}`"
        );
    }
    session.shutdown().await;
}

/// Composition and fixed-first-argument callbacks have separate diagnostics
/// and edits, including parenthesized calls. Statements and parameter-dependent
/// callees or fixed arguments keep their callback wrappers; a bare forward
/// `c -> inlineOf c` has its own rule, S38.
#[tokio::test]
async fn forwarding_callbacks_have_separate_rules_and_quick_fixes() {
    let cases = [
        (
            "y -> f(x, y)",
            "S18",
            "Replace lambda with partial application",
            "f_x",
        ),
        (
            "y -> f(x, (y))",
            "S18",
            "Replace lambda with partial application",
            "f_x",
        ),
        (
            "y -> (f((x), y))",
            "S18",
            "Replace lambda with partial application",
            "f_x",
        ),
        (
            "x -> foo bar x",
            "S28",
            "Replace redundant closure with composition",
            "foo @@ bar",
        ),
        (
            "x -> foo(bar(x))",
            "S28",
            "Replace redundant closure with composition",
            "foo @@ bar",
        ),
        (
            "x -> ((foo (bar((x)))))",
            "S28",
            "Replace redundant closure with composition",
            "foo @@ bar",
        ),
        (
            "accept (x -> foo bar x)",
            "S28",
            "Replace redundant closure with composition",
            "foo @@ bar",
        ),
    ];
    let mut session = DocumentSession::open("").await;
    for (expression, code, title, replacement) in cases {
        for suppressed in [false, true] {
            let directive = if suppressed {
                format!("-- m2-ls: disable {code}\n")
            } else {
                String::new()
            };
            let source = format!("{directive}result = {expression}\n");
            session.replace(&source).await;
            let diagnostics = session.diagnostics().to_vec();
            let hints = diagnostics
                .iter()
                .filter(|diagnostic| diagnostic["code"] == code)
                .collect::<Vec<_>>();
            assert_eq!(hints.len(), usize::from(!suppressed), "{source}");
            if !suppressed {
                assert_eq!(hints[0]["severity"], 4);
                assert_eq!(
                    hints[0]["message"],
                    format!("This expression can be simplified to `{replacement}`")
                );
            }
            let uri = session.uri().to_string();
            let line = usize::from(suppressed);
            let character = source.lines().nth(line).unwrap().find("->").unwrap();
            let position = json!({"line": line, "character": character});
            let response = session
                .request(
                    "textDocument/codeAction",
                    json!({
                        "textDocument": {"uri": uri},
                        "range": {"start": position, "end": position},
                        "context": {"diagnostics": diagnostics}
                    }),
                )
                .await;
            let action = response_array(&response)
                .iter()
                .find(|action| action["title"] == title)
                .unwrap_or_else(|| panic!("expected {title} for `{source}`"));
            assert_eq!(
                action["kind"],
                if suppressed {
                    "refactor.rewrite"
                } else {
                    "quickfix"
                }
            );
            assert_eq!(action["edit"]["changes"][&uri][0]["newText"], replacement);
        }
    }
    for expression in [
        "x -> foo bar other",
        "x -> x bar x",
        "x -> foo x x",
        "x -> foo(bar(x, x))",
        "x -> foo(bar x, x)",
        "x -> (getFunction x)(bar x)",
        "x -> Constructor bar x",
        "x -> foo Constructor x",
        "(x) -> foo bar x",
        "(x, y) -> foo bar x",
        "x -> (print x; foo bar x)",
        "x -> foo(bar(print x; x))",
        "x -> (foo -- keep this comment\n bar x)",
        "c -> inlineOf c",
        "run -> inlineRun(run)",
        "c -> inlineOf other",
        "c -> c c",
        "c -> (print c; inlineOf c)",
        "c -> inlineOf(print c; c)",
        "c -> (inlineOf c;)",
        "c -> (getFunction c) c",
        "c -> Constructor c",
        "(c) -> inlineOf c",
        "(c, d) -> inlineOf c",
        "y -> f(y, x)",
        "y -> f(y, y)",
        "y -> y(x, y)",
        "y -> f(x, y, extra)",
        "y -> f(compute x, y)",
        "y -> (print y; f(x, y))",
        "y -> f(x, (print y; y))",
        "y -> Constructor(x, y)",
    ] {
        session.replace(&format!("result = {expression}\n")).await;
        assert!(
            session
                .diagnostics()
                .iter()
                .all(|diagnostic| diagnostic["code"] != "S18" && diagnostic["code"] != "S28"),
            "unexpected forwarding rewrite for `{expression}`"
        );
    }
    session.shutdown().await;
}

/// A lambda forwarding to one function is simplified to the function, when it
/// is already bound where the lambda is written.
#[tokio::test]
async fn forwarding_lambda_simplifies_to_a_bound_function() {
    let mut session = DocumentSession::open("").await;
    for (source, flagged) in [
        ("toString List := rod' -> net rod'\n", true),
        (
            "render = x -> x\ntoString List := rod' -> render rod'\n",
            true,
        ),
        (
            "toString List := rod' -> later rod'\nlater = x -> x\n",
            false,
        ),
        ("toString List := rod' -> Wrap rod'\n", false),
        ("result = rod' -> net rod'\n", true),
    ] {
        session.replace(source).await;
        let hints = session
            .diagnostics()
            .iter()
            .filter(|diagnostic| diagnostic["code"] == "S38")
            .count();
        assert_eq!(hints, usize::from(flagged), "{source}");
    }
    session.shutdown().await;
}

/// Style simplifications are hints naming the shorter form, and their rewrite
/// is the hint's preferred quick fix. Where the hint is turned off, the
/// rewrite stays available as a refactor.
/// An `and` or `or` with an operand the program decides, by a value or by a
/// type, shortens to the other operand or to a truth value; an operand whose
/// evaluation has an effect is never dropped.
#[tokio::test]
async fn decided_boolean_operands_shorten_with_quick_fixes() {
    let typed = "leadsWithNumber = method()\nleadsWithNumber Thing := x -> (\n    \
                 e := expression x;\n    {}\n    )\n";
    let cases = [
        (
            typed.replace("{}", "instance(e, Expression) and leadsWithNumber e"),
            3,
            Some("leadsWithNumber e"),
        ),
        (
            typed.replace("{}", "instance(e, String) or leadsWithNumber e"),
            3,
            Some("leadsWithNumber e"),
        ),
        (
            typed.replace("{}", "instance(e, String) and leadsWithNumber e"),
            3,
            Some("false"),
        ),
        (
            typed.replace("{}", "leadsWithNumber e and 2 > 1"),
            3,
            Some("leadsWithNumber e"),
        ),
        // The call would no longer run.
        (typed.replace("{}", "leadsWithNumber e and false"), 3, None),
        (
            typed.replace("{}", "(print e; true) and leadsWithNumber e"),
            3,
            None,
        ),
        // Nothing is known of an untyped parameter.
        ("f = (x, y) -> instance(x, ZZ) and y\n".to_string(), 0, None),
    ];
    let mut session = DocumentSession::open(&cases[0].0).await;

    for (source, line, shortened) in cases {
        session.replace(&source).await;
        let hints = session
            .diagnostics()
            .iter()
            .filter(|diagnostic| diagnostic["code"] == "S34")
            .cloned()
            .collect::<Vec<_>>();
        let Some(shortened) = shortened else {
            assert!(hints.is_empty(), "`{source}` keeps its operands: {hints:?}");
            continue;
        };
        assert_eq!(hints.len(), 1, "`{source}` should have one S34 hint");
        assert_eq!(hints[0]["severity"], 4, "S34 is a hint");
        assert_eq!(
            hints[0]["message"],
            format!("An operand here always has one value, so this is `{shortened}`")
        );

        let uri = session.uri().to_string();
        let start = json!({"line": line, "character": 4});
        let diagnostics = session.diagnostics().to_vec();
        let response = session
            .request(
                "textDocument/codeAction",
                json!({
                    "textDocument": {"uri": uri},
                    "range": {"start": start, "end": start},
                    "context": {"diagnostics": diagnostics}
                }),
            )
            .await;
        let action = response_array(&response)
            .iter()
            .find(|action| action["title"] == "Remove decided operand")
            .unwrap_or_else(|| panic!("expected the quick fix for `{source}`"))
            .clone();
        assert_eq!(action["kind"], "quickfix", "`{source}`");
        assert!(
            action["edit"].to_string().contains(shortened),
            "`{source}` should become `{shortened}`: {}",
            action["edit"]
        );
    }
}

#[tokio::test]
async fn expression_simplifications_are_hints_with_quick_fixes() {
    let cases = [
        (
            "if (condition) then x else y\n",
            "S03",
            "Remove redundant parentheses",
        ),
        (
            "if val === null then null else (key, val)\n",
            "S05",
            "Simplify unnecessary null branch",
        ),
        (
            "if not (left == right) then value\n",
            "S16",
            "Simplify condition",
        ),
        (
            "if outer then one else (if inner then two else three)\n",
            "S17",
            "Flatten nested if into else-if chain",
        ),
        (
            "try value then value\n",
            "S15",
            "Simplify redundant branches in `try` expression",
        ),
        (
            "(try f x) ?? 0\n",
            "S33",
            "Remove duplicated `try` clause applied by `??` operator",
        ),
    ];
    let mut session = DocumentSession::open(cases[0].0).await;

    for (source, code, title) in cases {
        session.replace(source).await;
        let hints = session
            .diagnostics()
            .iter()
            .filter(|diagnostic| diagnostic["code"] == code)
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(hints.len(), 1, "`{source}` should have one {code} hint");
        assert_eq!(hints[0]["severity"], 4, "{code} is a hint");

        let suppressed = format!("-- m2-ls: disable-next-line {code}\n{source}");
        for (text, line, kind) in [
            (source.to_owned(), 0, "quickfix"),
            (suppressed, 1, "refactor.rewrite"),
        ] {
            session.replace(&text).await;
            let uri = session.uri().to_string();
            let start = json!({"line": line, "character": 0});
            let diagnostics = session.diagnostics().to_vec();
            let response = session
                .request(
                    "textDocument/codeAction",
                    json!({
                        "textDocument": {"uri": uri},
                        "range": {"start": start, "end": start},
                        "context": {"diagnostics": diagnostics}
                    }),
                )
                .await;
            let action = response_array(&response)
                .iter()
                .find(|action| action["title"] == title)
                .unwrap_or_else(|| panic!("expected `{title}` for `{text}`"))
                .clone();
            assert_eq!(action["kind"], kind, "`{title}` for `{text}`");
        }
    }

    session
        .replace("if val === null then null else (key, val)\n")
        .await;
    let message = session
        .diagnostics()
        .iter()
        .find(|diagnostic| diagnostic["code"] == "S05")
        .map(|diagnostic| diagnostic["message"].clone())
        .expect("null-branch hint");
    assert_eq!(
        message,
        "This expression can be simplified to `if val =!= null then (key, val)`"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn control_transfers_require_their_runtime_body() {
    let mut session = DocumentSession::open("f := x -> return x\n").await;

    for (source, expected) in [
        ("f := x -> return x\n", false),
        ("return x\n", true),
        ("f := x -> while c do (if x then return null)\n", false),
        ("f := L -> for x in L do if x > 1 then return x\n", false),
        ("f := L -> for x in L list (while c do return x)\n", false),
        ("while c do return c\n", true),
        (
            "f := L -> (while c do (for x in L do (if x > 0 then (try (while c do (for y in L do (if y > 1 then return y)))))); null)\n",
            false,
        ),
        (
            "f := L -> for x in L list (try (if x then (while c list return x)))\n",
            false,
        ),
        (
            "f := () -> (while c do (k := () -> return 1; return 2 + k()))\n",
            false,
        ),
        (
            "while c do (for x in L do (if x > 0 then (try (while c do (for y in L do (if y > 1 then return y))))))\n",
            true,
        ),
        ("if c then break\n", true),
        ("for i from (break i) to 3 list i\n", true),
        ("for i to 3 list if i > 1 then break i\n", false),
        ("for i to 3 do if i > 1 then break i\n", false),
        ("while c do break c\n", false),
        ("for i to 3 list continue i\n", false),
        ("for i to 3 do continue\n", false),
        ("for i to 3 do continue i\n", true),
        ("while c list continue c\n", false),
        ("while c do continue c\n", true),
        ("apply(0..3, i -> continue i)\n", true),
        ("apply({1}, {2}, (i, j) -> continue(i + j))\n", true),
        ("scan(0..3, i -> continue)\n", true),
        ("scan(0..3, i -> continue i)\n", true),
        ("apply(0..3, i -> break i)\n", false),
        ("scan(0..3, i -> break i)\n", false),
        ("f := i -> break i\n", true),
        ("for i to 3 do (f := x -> break; f i)\n", true),
        ("for i to 3 list (for j to 3 do continue i)\n", true),
        ("apply(i -> break i, {1})\n", true),
        ("f := apply -> apply({1}, i -> break i)\n", true),
    ] {
        replace_and_assert_diagnostic(&mut session, source, "E08", expected).await;
        assert!(
            !session.diagnostic_codes().contains(&"X01"),
            "control-transfer fixture should parse:\n{source}\nall diagnostics: {:?}",
            session.diagnostics()
        );
    }

    session.replace("scan(0..3, i -> continue i)\n").await;
    let diagnostic = session
        .diagnostics()
        .iter()
        .find(|diagnostic| diagnostic["code"] == "E08")
        .expect("value-bearing continue in scan should be rejected");
    assert_eq!(diagnostic["severity"], 1);
    assert!(diagnostic["message"]
        .as_str()
        .is_some_and(|message| message.contains("requires a `list` clause")));

    session.shutdown().await;
}

#[tokio::test]
async fn divergence_reports_what_never_runs() {
    let mut session = DocumentSession::open("f := x -> x\n").await;

    for (source, expected) in [
        ("f := n -> (return n; print n)\n", Some("E34")),
        ("f := n -> (error \"no\"; print n)\n", Some("E34")),
        (
            "f := c -> (if c then return 1 else throw 2; 3)\n",
            Some("E34"),
        ),
        ("f := () -> (while true do print 1; 2)\n", Some("E34")),
        ("f := () -> (for i do print i; 2)\n", Some("E34")),
        ("f := L -> for x in L list (continue; x)\n", Some("E34")),
        ("f := n -> (total := return n)\n", Some("E35")),
        ("f := n -> 1 + error \"no\"\n", Some("E35")),
        ("f := n -> {return n, 2}\n", Some("E35")),
        ("f := L -> for x in L do return x\n", Some("E36")),
        ("f := c -> (while c() do break; 2)\n", Some("E36")),
        ("f := c -> (if c then return 1; 2)\n", None),
        ("f := c -> (try return 1 else 2; 3)\n", None),
        ("f := c -> (try error \"no\"; 3)\n", None),
        ("f := c -> (c or error \"no\"; 3)\n", None),
        ("f := c -> (catch throw 1; 3)\n", None),
        ("f := c -> (while true do (if c() then break); 2)\n", None),
        ("f := () -> (for i to 3 do print i; 2)\n", None),
        (
            "f := L -> for x in L do (if x > 1 then continue; return x)\n",
            None,
        ),
        ("f := () -> (error := x -> x; error 1; 2)\n", None),
    ] {
        for code in ["E34", "E35", "E36"] {
            replace_and_assert_diagnostic(&mut session, source, code, expected == Some(code)).await;
        }
    }

    session.shutdown().await;
}

#[tokio::test]
async fn assignment_and_protection_diagnostics_preserve_source_sensitive_analysis() {
    let source = concat!(
        "[x, y] = [a, b, c]\n",
        "[p, q] = {r}\n",
        "[m, n] = (s)\n",
        "[u, v] = [g, h]\n",
        "[i, [j, k]] = [1, {2, 3, 4}]\n",
        "[c, d] = ()\n",
        "[e, f] = (a, b)\n",
    );
    let mut session = DocumentSession::open(source).await;
    assert_eq!(session.diagnostic_lines("X06"), vec![0, 1, 4, 5]);

    session
        .replace("(x, (y, z, z), w) = (1, [2, \"3\"], 3)\n")
        .await;
    let diagnostic = session
        .diagnostics()
        .iter()
        .find(|diagnostic| diagnostic["code"] == "X06")
        .expect("nested assignment shape mismatch should be diagnosed");
    assert_eq!(
        diagnostic["range"],
        json!({
            "start": {"line": 0, "character": 4},
            "end": {"line": 0, "character": 13}
        })
    );

    session
        .replace("[x, y] = [ignored; 2, 3]\n[x, y, z] = [, 1,]\n[x, y] = [, 1,]\n")
        .await;
    assert_eq!(session.diagnostic_lines("X06"), vec![2]);

    session
        .replace(
            "(x, y) = 1\n[x, y] := \"aa\"\nz = \"a\"; {x, x} = z\n[a, b] = true\n[x] = \"a\"\nf = z -> ((x, y) := z)\n(x, y) := unknownValue\nvalues = {1, 2}; [x, y] = values\nvalues = (1, 2); [x, y] = values\n[a, [b, c]] = [1, 2]\n",
        )
        .await;
    assert_eq!(session.diagnostic_lines("T01"), vec![0, 1, 2, 3, 9]);

    session
        .replace(
            "x#i := e\n(x+1,y) = (1,2)\n(x+1,y) := (1,2)\n(f()) <- (1)\nsource(String,Number) := peek\np(ZZ, ZZ) := (i, j) -> {i, j}\n",
        )
        .await;
    assert_eq!(session.diagnostic_lines("X05"), vec![0]);
    // Under `:=` the `x+1` target would have to be an installation, and the
    // literal operand rules that out. Under `=` it is an ordinary assignment to
    // the expression `x+1`, which is valid M2, so line 1 is never reported.
    assert_eq!(session.diagnostic_lines("X04"), vec![2]);

    session
        .replace(
            "x = y\nprotect symbol x\nprotect (if c then symbol x else symbol y)\nprotect (if c then 1 else symbol y)\nprotect (1 + 2)\n",
        )
        .await;
    assert_eq!(session.diagnostic_lines("E06"), vec![2, 3]);

    session.replace("f := x -> x\nx = 1\n").await;
    assert!(!session.diagnostic_codes().contains(&"S02"));

    session
        .replace(
            "if condition then (\n  conditionalExport = true;\n);\nif conditionalExport == true then null\ng = () -> if condition then (\n  branchLocal := 1;\n)\n",
        )
        .await;
    session.save().await;
    // `:=` declares in the enclosing function, not the branch, so the unread
    // local is reported there.
    assert_eq!(session.diagnostic_lines("S02"), vec![5]);

    session.shutdown().await;
}

#[tokio::test]
async fn callback_equal_assignments_are_not_unused_variables() {
    let source = concat!(
        "A = apply(A, e -> e_(T | toList(n..(n + d - 1))));\n",
        "-- successive projections eliminate the variables 'T'.\n",
        "if A =!= {} then\n",
        "    scan(T, t -> (\n",
        "        D := fourierMotzkin'(A, V, t);\n",
        "        A = D#0;\n",
        "        V = D#1;\n",
        "    )\n",
        "    );\n",
        "-- output formatting\n",
        "A = apply(A, e -> primitive e);\n",
    );
    let mut session = DocumentSession::open(source).await;
    assert!(
        !session.diagnostic_codes().contains(&"S02"),
        "escaping callback assignments must not be reported as unused: {:?}",
        session.diagnostics()
    );

    session.replace("f = x -> (unused := x; x)\n").await;
    session.save().await;
    let diagnostic = session
        .diagnostics()
        .iter()
        .find(|diagnostic| diagnostic["code"] == "S02")
        .expect("an unused lambda-local variable should still be reported");
    assert_eq!(diagnostic["message"], "Unused variable unused");

    session.shutdown().await;
}

#[tokio::test]
async fn inferred_binding_types_flow_to_hover_across_language_constructs() {
    let mut session = DocumentSession::open("value := 1\nvalue\n").await;
    assert_eq!(hover_type_at(&mut session, 1, 0).await, "ZZ");

    for (source, probes) in [
        (
            "clearAll = new Command from { () -> () }\nclearAll\n",
            vec![(1, 0, "Command")],
        ),
        (
            "I := new Ideal from {}\nR := ring I\nS := ring unknownName\nR\nS\n",
            vec![(3, 0, "Ring"), (4, 0, "Ring")],
        ),
        (
            "x := 1\ny := 2\nz := x + y\nz\n",
            vec![(3, 0, "ZZ")],
        ),
        (
            "listed := for i to 3 list i\ndone := for j to 3 do j\nlooped := while condition do 1\nlisted\ndone\nlooped\n",
            vec![(3, 0, "List"), (4, 0, "Nothing"), (5, 0, "Nothing")],
        ),
        (
            "p = method(Binary => true, TypicalValue => List)\np(ZZ,ZZ) := p(List,ZZ) := (i,j) -> {i,j}\nx := p(1, 2)\nx\n",
            vec![(3, 0, "List")],
        ),
        (
            "f = method()\nf ZZ := x -> -x\ny := f 1\ny\n",
            vec![(3, 0, "Thing")],
        ),
        (
            "f = method(TypicalValue => List)\nf ZZ := Ring => x -> x\ny := f 1\ny\n",
            vec![(3, 0, "Ring")],
        ),
        (
            "f = method()\nf ZZ := String => x -> \"\"\nf RR := Boolean => x -> true\nargument := if condition then 1 else 2.0\nresult := f argument\nresult\n",
            vec![(5, 0, "Boolean | String")],
        ),
        (
            "argument := if condition then 1 else 2.0\nresult := argument + argument\nresult\n",
            vec![(2, 0, "RR | ZZ")],
        ),
        (
            "x = 1\nx = x + 1\nx\n",
            vec![(2, 0, "ZZ")],
        ),
        (
            "a := new CCi\nb := a + a\nb\n",
            vec![(2, 0, "CCi")],
        ),
        ("y := unindexedName\ny\n", vec![(1, 0, "Symbol")]),
        (
            "l := {1,2}\na := [1,2]\nb := <|1,2|>\ne := ()\nf := (1)\ng := (1,2)\nl\na\nb\ne\nf\ng\n",
            vec![
                (6, 0, "List"),
                (7, 0, "Array"),
                (8, 0, "AngleBarList"),
                (9, 0, "Sequence"),
                (10, 0, "ZZ"),
                (11, 0, "Sequence"),
            ],
        ),
    ] {
        session.replace(source).await;
        for (line, character, expected) in probes {
            assert_eq!(
                hover_type_at(&mut session, line, character).await,
                expected,
                "unexpected inferred type at {line}:{character} for:\n{source}"
            );
        }
    }

    session.replace("I = ideal(12,18)\nI\n").await;
    let ideal_signature = session
        .request(
            "textDocument/signatureHelp",
            json!({
                "textDocument": {"uri": session.uri()},
                "position": {"line": 0, "character": 11}
            }),
        )
        .await;
    assert_eq!(
        hover_type_at(&mut session, 1, 0).await,
        "Ideal",
        "ideal call signature: {ideal_signature}"
    );

    for (source, expected) in [
        (
            "joined := if condition then 1 else 2.0\njoined\n",
            "RR | ZZ",
        ),
        ("joined := if condition then 1\njoined\n", "ZZ?"),
        ("joined := if condition then null else 1\njoined\n", "ZZ?"),
        (
            "joined := try unknownName then 1 else 2.0\njoined\n",
            "RR | ZZ",
        ),
        (
            "joined := if condition then 1 else if other then 2.0\njoined\n",
            "Nothing | RR | ZZ",
        ),
        ("fallback := try 1\nfallback\n", "ZZ?"),
    ] {
        session.replace(source).await;
        let labels = inlay_labels(&mut session).await;
        assert!(
            labels.iter().any(|label| label == expected),
            "expected {expected:?} in inlay labels for:\n{source}\ngot {labels:?}"
        );
    }

    session.shutdown().await;
}

#[tokio::test]
async fn callable_aliases_reinstall_methods_and_reassignments_remain_source_ordered() {
    let source = concat!(
        "f = method()\n",
        "f Thing := x -> x\n",
        "g = f\n",
        "f ZZ := QQ => x -> x / 2\n",
        "x = g 1\n",
        "y = f 1\n",
        "g ZZ := ZZ => x -> x * 2\n",
        "z = g 1\n",
        "w = f 1\n",
        "f ZZ := Array => x -> [x]\n",
        "x = f 1\n",
        "y = g 1\n",
        "u = x\n",
        "v = y\n",
    );
    let mut session = DocumentSession::open(source).await;

    for (line, expected) in [
        (4, "QQ"),
        (5, "QQ"),
        (7, "ZZ"),
        (8, "ZZ"),
        (10, "Array"),
        (11, "Array"),
        (12, "Array"),
        (13, "Array"),
    ] {
        assert_eq!(
            hover_type_at(&mut session, line, 0).await,
            expected,
            "unexpected binding type on line {}",
            line + 1
        );
    }

    let hints = inlay_labels_by_line(&mut session).await;
    for line in [10, 11] {
        assert!(
            hints
                .iter()
                .any(|(hint_line, label)| *hint_line == line && label == "Array"),
            "reassignment on line {} should have an Array hint: {hints:?}",
            line + 1
        );
    }

    session.replace("x = 1\na = x\nx = \"a\"\nb = x\n").await;
    for line in [1, 3] {
        let declaration = session
            .request(
                "textDocument/declaration",
                json!({
                    "textDocument": {"uri": session.uri()},
                    "position": {"line": line, "character": 4}
                }),
            )
            .await;
        assert_eq!(declaration["range"]["start"]["line"], 0);

        let definitions = session
            .request(
                "textDocument/definition",
                json!({
                    "textDocument": {"uri": session.uri()},
                    "position": {"line": line, "character": 4}
                }),
            )
            .await;
        assert_eq!(
            response_array(&definitions)
                .iter()
                .map(|location| location["range"]["start"]["line"]
                    .as_u64()
                    .expect("definition line"))
                .collect::<Vec<_>>(),
            [0, 2]
        );
    }

    session.shutdown().await;
}

#[tokio::test]
async fn declarations_use_binding_identity_then_fall_back_to_the_first_unbound_reference() {
    let source = concat!(
        "future\n",
        "future = 1\n",
        "future\n",
        "f = name -> name\n",
        "g = name -> name\n",
        "unassigned\n",
        "h = unassigned -> unassigned\n",
        "unassigned\n",
        "ZZ\n",
        "ZZ\n",
    );
    let mut session = DocumentSession::open(source).await;

    for occurrence in [0, 2] {
        let declaration = session
            .request_at("textDocument/declaration", "future", occurrence)
            .await;
        assert_eq!(declaration["range"]["start"], position(source, "future", 1));
    }
    let future_definitions = session
        .request_at("textDocument/definition", "future", 0)
        .await;
    assert_eq!(
        future_definitions["range"]["start"],
        position(source, "future", 1)
    );

    for (occurrence, declaration_occurrence) in [(1, 0), (3, 2)] {
        let declaration = session
            .request_at("textDocument/declaration", "name", occurrence)
            .await;
        assert_eq!(
            declaration["range"]["start"],
            position(source, "name", declaration_occurrence)
        );
    }

    let local_declaration = session
        .request_at("textDocument/declaration", "unassigned", 2)
        .await;
    assert_eq!(
        local_declaration["range"]["start"],
        position(source, "unassigned", 1)
    );

    for occurrence in [0, 3] {
        let declaration = session
            .request_at("textDocument/declaration", "unassigned", occurrence)
            .await;
        assert_eq!(
            declaration["range"]["start"],
            position(source, "unassigned", 0)
        );
    }

    // A builtin is declared by its package, not by its first use in the file;
    // without configured Macaulay2 sources there is nowhere to go.
    let indexed_declaration = session
        .request_at("textDocument/declaration", "ZZ", 1)
        .await;
    assert!(indexed_declaration.is_null(), "{indexed_declaration}");

    session.shutdown().await;
}

#[tokio::test]
async fn type_definitions_and_method_implementations_use_analysis_facts() {
    let source = concat!(
        "Token = new Type of HashTable\n",
        "token = new Token\n",
        "token\n",
        "p = method()\n",
        "p(Token) := x -> x\n",
        "p(ZZ) := x -> x\n",
        "p\n",
    );
    let mut session = DocumentSession::open(source).await;

    let type_definition = session
        .request_at("textDocument/typeDefinition", "token", 1)
        .await;
    assert_eq!(
        type_definition["range"]["start"],
        position(source, "Token", 0)
    );

    let implementations = session
        .request_at("textDocument/implementation", "p", 3)
        .await;
    assert_eq!(
        response_array(&implementations)
            .iter()
            .map(|location| location["range"]["start"]["line"]
                .as_u64()
                .expect("implementation line"))
            .collect::<Vec<_>>(),
        [4, 5]
    );

    session.shutdown().await;
}

#[tokio::test]
async fn implementations_are_workspace_scoped_method_installations_or_lambda_assignments() {
    let source = concat!(
        "load \"related.m2\"\n",
        "p = method()\n",
        "p(ZZ) := x -> x\n",
        "p(QQ) := x -> x\n",
        "p\n",
        "p 1\n",
        "f = x -> x\n",
        "f = x -> x + 1\n",
        "f = 1\n",
        "f\n",
        "colonLambda := (x -> x)\n",
        "colonLambda\n",
        "outer = x -> x\n",
        "g = outer -> (\n",
        "    outer = y -> y;\n",
        "    outer\n",
        ")\n",
        "outer\n",
        "workspaceLambda\n",
        "workspaceMethod\n",
        "ghost\n",
        "ideal\n",
    );
    let related = concat!(
        "workspaceLambda = (x -> x)\n",
        "workspaceMethod = method()\n",
        "workspaceMethod(ZZ) := x -> x\n",
        "p(RR) := x -> x\n",
        "ghost(ZZ) := x -> x\n",
    );
    let mut session = DocumentSession::open_with_related(source, related).await;

    let methods = session
        .request_at("textDocument/implementation", "p", 3)
        .await;
    let methods = response_array(&methods);
    assert_eq!(methods.len(), 3);
    assert_eq!(
        methods
            .iter()
            .filter(|location| location["uri"] == session.uri())
            .map(|location| location["range"]["start"].clone())
            .collect::<Vec<_>>(),
        [position(source, "p", 1), position(source, "p", 2)]
    );
    assert!(methods.iter().any(
        |location| location["uri"] != session.uri() && location["range"]["start"]["line"] == 3
    ));

    let pinned_method = session
        .request_at("textDocument/implementation", "p", 4)
        .await;
    assert_eq!(pinned_method["range"]["start"], position(source, "p", 1));

    let lambdas = session
        .request_at("textDocument/implementation", "f", 3)
        .await;
    assert_eq!(
        response_array(&lambdas)
            .iter()
            .map(|location| location["range"]["start"].clone())
            .collect::<Vec<_>>(),
        [position(source, "f", 0), position(source, "f", 1)]
    );

    let colon_lambda = session
        .request_at("textDocument/implementation", "colonLambda", 1)
        .await;
    assert_eq!(
        colon_lambda["range"]["start"],
        position(source, "colonLambda", 0)
    );

    let local_lambda = session
        .request_at("textDocument/implementation", "outer", 3)
        .await;
    assert_eq!(local_lambda["range"]["start"], position(source, "outer", 2));
    let global_lambda = session
        .request_at("textDocument/implementation", "outer", 4)
        .await;
    assert_eq!(
        global_lambda["range"]["start"],
        position(source, "outer", 0)
    );

    for (name, implementation_line) in [("workspaceLambda", 0), ("workspaceMethod", 2)] {
        let implementation = session
            .request_at("textDocument/implementation", name, 0)
            .await;
        assert_ne!(implementation["uri"], session.uri());
        assert_eq!(
            implementation["range"]["start"]["line"],
            implementation_line
        );
    }

    let library_implementation = session
        .request_at("textDocument/implementation", "ideal", 0)
        .await;
    assert!(library_implementation.is_null());

    let invalid_installation = session
        .request_at("textDocument/implementation", "ghost", 0)
        .await;
    assert!(invalid_installation.is_null());

    session.shutdown().await;
}

#[tokio::test]
async fn workspace_method_declarations_validate_live_unresolved_installations() {
    let source = "load \"related.m2\"\np(ZZ) := x -> x\np\n";
    let mut session = DocumentSession::open_with_related(source, "p = method()\n").await;

    let implementation = session
        .request_at("textDocument/implementation", "p", 1)
        .await;
    assert_eq!(implementation["uri"], session.uri());
    assert_eq!(implementation["range"]["start"], position(source, "p", 0));

    session.shutdown().await;
}

#[tokio::test]
async fn method_calls_exclude_installations_that_occur_later() {
    let source = "p = method()\np 1\np(ZZ) := x -> x\np\n";
    let mut session = DocumentSession::open(source).await;

    let call_implementation = session
        .request_at("textDocument/implementation", "p", 1)
        .await;
    assert!(call_implementation.is_null());

    let method_implementations = session
        .request_at("textDocument/implementation", "p", 3)
        .await;
    assert_eq!(
        method_implementations["range"]["start"],
        position(source, "p", 2)
    );

    session.shutdown().await;
}

#[tokio::test]
async fn document_links_resolve_and_completion_surfaces_contextual_choices() {
    let source = concat!(
        "-- header\n",
        "x = 1\n",
        "-- use [[x]]\n",
        "request = needsPackage \"J\"\n",
        "determinant(Str)\n",
        "\n",
    );
    let mut session = DocumentSession::open(source).await;

    let links = session
        .request(
            "textDocument/documentLink",
            json!({"textDocument": {"uri": session.uri()}}),
        )
        .await;
    let local_link = response_array(&links)
        .iter()
        .find(|link| link["tooltip"] == "Open `x`")
        .expect("the documentation reference should be a document link")
        .clone();
    assert!(local_link["target"].is_null());
    let resolved = session.request("documentLink/resolve", local_link).await;
    assert!(
        resolved["target"]
            .as_str()
            .is_some_and(|target| target.ends_with("#L2,1")),
        "resolved local link should retain the definition position: {resolved}"
    );

    let package_completions = session.completion_labels("J", 0).await;
    assert!(package_completions.iter().any(|label| label == "JSON"));
    let option_completions = session.completion_labels("Str", 0).await;
    assert!(option_completions.iter().any(|label| label == "Strategy"));

    let empty_slot = session
        .request(
            "textDocument/completion",
            json!({
                "textDocument": {"uri": session.uri()},
                "position": {"line": 5, "character": 0}
            }),
        )
        .await;
    assert!(empty_slot.is_null());

    session.shutdown().await;
}

#[tokio::test]
async fn package_document_links_cover_imports_and_constructor_options() {
    let source = concat!(
        "needsPackage \"JSON\"\n",
        "newPackage(\"Pkg\", PackageImports => {\"Graphs\"}, PackageExports => {\"Chordal\"})\n",
        "ordinary = \"NotAPackage\"\n",
    );
    let mut session = DocumentSession::open(source).await;
    let links = session
        .request(
            "textDocument/documentLink",
            json!({
                "textDocument": {"uri": session.uri()}
            }),
        )
        .await;
    let tooltips = response_array(&links)
        .iter()
        .filter_map(|link| link["tooltip"].as_str())
        .collect::<Vec<_>>();
    for name in ["JSON", "Graphs", "Chordal"] {
        assert!(
            tooltips.contains(&format!("Open package `{name}`").as_str()),
            "{tooltips:?}"
        );
    }
    assert!(!tooltips
        .iter()
        .any(|tooltip| tooltip.contains("NotAPackage")));
    session.shutdown().await;
}

#[tokio::test]
async fn attached_markdown_is_visible_in_hover() {
    let source = "-- Computes **the answer** with [[ideal]].\nanswer := 42\nanswer\n";
    let mut session = DocumentSession::open(source).await;

    let hover = session.request_at("textDocument/hover", "answer", 1).await;
    assert!(
        hover["contents"]["value"]
            .as_str()
            .is_some_and(|markdown| markdown.contains("Computes **the answer** with `ideal`.")),
        "attached documentation should be part of the binding hover: {hover}"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn attached_markdown_excludes_nested_assignments() {
    let source = concat!(
        "-- Documents only f.\n",
        "f := x -> (g := y -> y; g x)\n",
        "f\n",
    );
    let mut session = DocumentSession::open(source).await;

    let outer = session.request_at("textDocument/hover", "f", 1).await;
    assert!(
        outer["contents"]["value"]
            .as_str()
            .is_some_and(|markdown| markdown.contains("Documents only f.")),
        "the directly following binding should own the documentation: {outer}"
    );

    let nested = session.request_at("textDocument/hover", "g", 0).await;
    assert!(
        nested["contents"]["value"]
            .as_str()
            .is_some_and(|markdown| !markdown.contains("Documents only f.")),
        "a nested binding must not inherit the outer binding's documentation: {nested}"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn method_installation_documentation_stays_with_its_signature() {
    let source = concat!(
        "p = method()\n",
        "-- Handles integers.\n",
        "p ZZ := value -> value\n",
        "p\n",
    );
    let mut session = DocumentSession::open(source).await;

    let installation = session.request_at("textDocument/hover", "p", 1).await;
    assert!(
        installation["contents"]["value"]
            .as_str()
            .is_some_and(|markdown| markdown.contains("Handles integers.")),
        "installation hover should include its own docs: {installation}"
    );

    let function = session.request_at("textDocument/hover", "p", 2).await;
    assert!(
        function["contents"]["value"]
            .as_str()
            .is_some_and(|markdown| !markdown.contains("Handles integers.")),
        "installation docs should not replace the method function docs: {function}"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn completion_patterns_filter_known_symbols_by_runtime_type() {
    let source = concat!(
        "LocalType = new Type\n",
        "plain = Loc\n",
        "constructed = new Loc\n",
    );
    let mut session = DocumentSession::open(source).await;

    let plain = session.completion_labels("plain = Loc", 0).await;
    assert!(plain.iter().any(|label| label == "Local"), "got {plain:?}");
    assert!(
        plain.iter().any(|label| label == "LocalDictionary"),
        "got {plain:?}"
    );

    let constructed = session.completion_labels("constructed = new Loc", 0).await;
    assert!(
        constructed.iter().any(|label| label == "LocalType"),
        "got {constructed:?}"
    );
    assert!(
        constructed.iter().any(|label| label == "LocalDictionary"),
        "got {constructed:?}"
    );
    assert!(!constructed.iter().any(|label| label == "Local"));

    session.shutdown().await;
}

#[tokio::test]
async fn ring_generator_reassignments_preserve_binding_identity() {
    let mut session = DocumentSession::open("R = QQ[x]\nx = 1\nx\n").await;
    let references = session
        .request(
            "textDocument/references",
            json!({
                "textDocument": {"uri": session.uri()},
                "position": {"line": 2, "character": 0},
                "context": {"includeDeclaration": true}
            }),
        )
        .await;
    let lines = response_array(&references)
        .iter()
        .map(|location| {
            location["range"]["start"]["line"]
                .as_u64()
                .expect("reference line")
        })
        .collect::<Vec<_>>();
    assert_eq!(lines, vec![0, 1, 2]);

    let highlights = session
        .request(
            "textDocument/documentHighlight",
            json!({
                "textDocument": {"uri": session.uri()},
                "position": {"line": 2, "character": 0}
            }),
        )
        .await;
    let lines = response_array(&highlights)
        .iter()
        .map(|highlight| {
            highlight["range"]["start"]["line"]
                .as_u64()
                .expect("highlight line")
        })
        .collect::<Vec<_>>();
    assert_eq!(lines, vec![0, 1, 2]);
    session.shutdown().await;
}

#[tokio::test]
async fn inlay_hints_track_values_destructuring_and_reassignments() {
    let source = concat!(
        "f = (count, text) -> text\n",
        "value = f(2, \"a\")\n",
        "[x, [y, z]] = [1, {\"a\", 1.5}]\n",
        "x = 2\n",
        "x = if condition then 3 else 4\n",
        "x = if condition then \"a\" else \"b\"\n",
        "broad = method()\n",
        "broad(Thing) := (item) -> item\n",
        "unknown = broad(missing)\n",
        "literalString = \"a\"\n",
        "literalArray = [1]\n",
        "literalInteger = 1\n",
        "literalReal = 1.1\n",
        "literalParenthesized = (2)\n",
        "lambda = argument -> argument\n",
        "constructed = new MutableList from {1, 2}\n",
    );
    let mut session = DocumentSession::open(source).await;
    session.show_default_inlay_hint_anchors().await;
    let hints = inlay_hints(&mut session).await;
    assert!(hints.iter().all(|hint| hint["kind"] == 1));

    let type_hints = hints
        .iter()
        .filter(|hint| hint["kind"] == 1)
        .map(|hint| {
            (
                hint["position"]["line"].as_u64().expect("hint line"),
                hint["position"]["character"]
                    .as_u64()
                    .expect("hint character"),
                hint["label"].as_str().expect("hint label"),
            )
        })
        .collect::<Vec<_>>();
    for expected in [(2, 2, "ZZ"), (2, 6, "String"), (2, 9, "RR")] {
        assert!(
            type_hints.contains(&expected),
            "missing destructuring hint {expected:?}: {type_hints:?}"
        );
    }
    assert!(type_hints
        .iter()
        .any(|(line, _, label)| { *line == 5 && *label == "String" }));
    for expected in [
        (0, 25, "↑Thing"),
        (1, 5, "↑Thing"),
        (7, 30, "↑Thing"),
        (8, 7, "↑Thing"),
        (14, 29, "↑Thing"),
    ] {
        assert!(
            type_hints.contains(&expected),
            "missing unresolved type hint {expected:?}: {type_hints:?}"
        );
    }
    for quiet_line in [3, 4, 9, 10, 11, 12, 13, 15] {
        assert!(
            type_hints.iter().all(|(line, _, _)| *line != quiet_line),
            "line {} should not have a type hint: {type_hints:?}",
            quiet_line + 1
        );
    }

    session.shutdown().await;
}

#[tokio::test]
async fn expression_type_hints_follow_typechecker_substitutions() {
    let mut session = DocumentSession::open("value = (toList 1, toList 2)\n").await;
    let hints = inlay_hints(&mut session).await;
    let list_positions = hints
        .iter()
        .filter(|hint| hint["label"] == "↑List")
        .map(|hint| {
            hint["position"]["character"]
                .as_u64()
                .expect("hint position")
        })
        .collect::<Vec<_>>();

    assert!(
        list_positions.contains(&17),
        "missing first call: {hints:?}"
    );
    assert!(
        list_positions.contains(&27),
        "missing second call: {hints:?}"
    );
    assert!(hints.iter().all(|hint| hint["kind"] == 1));

    session.shutdown().await;
}

#[tokio::test]
async fn expression_type_hints_render_complete_inferred_subsets() {
    let source = concat!(
        "if condition then 1 else toList 2\n",
        "if condition then 1 else \"text\"\n",
    );
    let mut session = DocumentSession::open(source).await;
    let hints = inlay_labels_by_line(&mut session).await;

    assert!(
        hints.contains(&(0, "ZZ | ↑List".to_string())),
        "missing upper-set and exact-point union: {hints:?}"
    );
    assert!(
        hints.contains(&(1, "String | ZZ".to_string())),
        "missing exact-point union: {hints:?}"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn inferred_subsets_are_reduced_with_source_type_edges() {
    let source = concat!(
        "TokenStream = new Type of HashTable\n",
        "known = method()\n",
        "known Thing := TokenStream => x -> new TokenStream\n",
        "f = x -> if condition then known x else mystery x\n",
    );
    let mut session = DocumentSession::open(source).await;
    session
        .set_inlay_hint_settings(json!({ "showThing": false }))
        .await;
    let calm = inlay_labels_by_line(&mut session).await;
    assert!(
        calm.iter().all(|(_, label)| !label.contains("Thing")),
        "a type that says nothing is hidden by default: {calm:?}"
    );
    session
        .set_inlay_hint_settings(json!({ "showThing": true }))
        .await;
    let hints = inlay_labels_by_line(&mut session).await;

    assert!(
        hints
            .iter()
            .any(|(line, label)| *line == 3 && label == "TokenStream"),
        "fixture did not infer the source codomain: {hints:?}"
    );
    assert!(
        hints
            .iter()
            .any(|(line, label)| *line == 3 && label == "↑Thing"),
        "unknown reduced result was hidden: {hints:?}"
    );
    assert!(
        hints.iter().all(|(_, label)| {
            !label.contains("↑TokenStream | ↑Thing") && !label.contains("↑Thing | ↑TokenStream")
        }),
        "source subtype was not absorbed by Thing: {hints:?}"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn call_hints_replace_parameter_names_with_types_and_codomains() {
    let source = concat!(
        "f = method()\n",
        "f ZZ := List => x -> toList x\n",
        "argument = 1\n",
        "f argument\n",
    );
    let mut session = DocumentSession::open(source).await;
    let hints = inlay_hints(&mut session).await;

    assert!(
        hints.iter().all(|hint| hint["kind"] == 1),
        "parameter-name hints should be gone: {hints:?}"
    );
    assert!(
        hints
            .iter()
            .all(|hint| { hint["position"]["line"] != 1 || hint["label"] != "↑ZZ" }),
        "installation-typed parameters should not be repeated: {hints:?}"
    );

    let terminal_labels = hints
        .iter()
        .filter(|hint| hint["position"] == json!({"line": 3, "character": 10}))
        .map(|hint| hint["label"].as_str().expect("hint label"))
        .collect::<Vec<_>>();
    assert_eq!(terminal_labels, ["ZZ", "↑List"]);

    session.shutdown().await;
}

#[tokio::test]
async fn lambda_bodies_keep_intermediate_and_return_type_hints() {
    let source = concat!(
        "f = x -> (\n",
        "    x === x;\n",
        "    toList x;\n",
        "    toList x\n",
        ")\n",
    );
    let mut session = DocumentSession::open(source).await;
    let hints = inlay_labels_by_line(&mut session).await;

    assert!(
        hints.contains(&(1, "Boolean".to_string())),
        "semicolon hid the comparison type inside a lambda: {hints:?}"
    );
    assert!(
        hints
            .iter()
            .any(|(line, label)| *line == 2 && label.as_str() == "↑List"),
        "semicolon hid a call codomain inside a lambda: {hints:?}"
    );
    assert!(
        hints
            .iter()
            .any(|(line, label)| *line == 3 && label.as_str() == "↑List"),
        "missing lambda return type: {hints:?}"
    );
    assert!(hints.iter().all(|(_, label)| label != "Nothing"));

    session.shutdown().await;
}

#[tokio::test]
async fn lambda_return_values_receive_nontrivial_type_hints() {
    let source = concat!(
        "direct = x -> toList x\n",
        "scoped = x -> (ignored := x; toList x)\n",
        "explicit = x -> (return toList x;)\n",
        "commented = x -> (return -- explanation\n",
        "    toList x;)\n",
        "literal = x -> 1\n",
        "constructed = x -> new MutableList from {}\n",
        "explicitLiteral = x -> (return 1;)\n",
        "explicitConstructed = x -> (return new MutableList from {};)\n",
        "boolean = x -> true\n",
        "nothing = x -> null\n",
        "explicitBoolean = x -> (return false;)\n",
        "explicitNothing = x -> (return null;)\n",
    );
    let mut session = DocumentSession::open(source).await;
    session.show_default_inlay_hint_anchors().await;
    assert!(
        !session.diagnostic_codes().contains(&"X01"),
        "a line comment must remain whitespace between `return` and its value: {:?}",
        session.diagnostics()
    );
    let type_hints = inlay_hints(&mut session)
        .await
        .into_iter()
        .filter(|hint| hint["kind"] == 1)
        .map(|hint| {
            (
                hint["position"]["line"].as_u64().expect("hint line"),
                hint["label"].as_str().expect("hint label").to_string(),
            )
        })
        .collect::<Vec<_>>();

    assert_eq!(
        type_hints,
        [
            // Each returns what its final call does.
            (0, "↑List".into()),
            (1, "↑Thing".into()),
            (1, "↑List".into()),
            (2, "↑List".into()),
            (4, "↑List".into()),
        ]
    );

    session.shutdown().await;
}

#[tokio::test]
async fn trivial_parallel_assignments_hint_each_target_occurrence() {
    let mut session = DocumentSession::open("(x, x) := (1, 3)\n").await;
    session.show_default_inlay_hint_anchors().await;
    let hints = inlay_hints(&mut session).await;
    let type_hints = hints
        .iter()
        .filter(|hint| hint["kind"] == 1)
        .map(|hint| {
            (
                hint["position"]["line"].as_u64().expect("hint line"),
                hint["position"]["character"]
                    .as_u64()
                    .expect("hint character"),
                hint["label"].as_str().expect("hint label"),
            )
        })
        .collect::<Vec<_>>();

    assert_eq!(type_hints, [(0, 2, "ZZ"), (0, 5, "ZZ")]);

    session.shutdown().await;
}

#[tokio::test]
async fn assignment_type_hint_follows_the_binding_target() {
    let mut session = DocumentSession::open("x = y\n").await;
    session.show_default_inlay_hint_anchors().await;
    let hints = inlay_hints(&mut session).await;
    let type_hint = hints
        .iter()
        .find(|hint| hint["kind"] == 1)
        .expect("the assignment should have a type hint");

    assert_eq!(type_hint["position"], json!({"line": 0, "character": 1}));

    session.shutdown().await;
}

#[tokio::test]
async fn indexed_callable_aliases_preserve_identity_for_local_installations() {
    let source = "f = ideal\ng = f\nf ZZ := x -> x\ny = g 1\n";
    let mut session = DocumentSession::open(source).await;

    assert!(!session.diagnostic_codes().contains(&"E01"));
    assert_eq!(hover_type_at(&mut session, 3, 0).await, "Thing");

    let signature_help = session
        .request(
            "textDocument/signatureHelp",
            json!({
                "textDocument": {"uri": session.uri()},
                "position": {"line": 3, "character": 6}
            }),
        )
        .await;
    assert!(
        signature_help["signatures"]
            .as_array()
            .is_some_and(|signatures| signatures
                .iter()
                .any(|signature| { signature["label"] == "g(ZZ)" })),
        "indexed alias installation should drive signature help: {signature_help}"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn core_method_function_single_call_reaches_hover() {
    let mut session = DocumentSession::open("I = ideal(12,18)\nI\n").await;
    assert_eq!(hover_type_at(&mut session, 1, 0).await, "Ideal");
    session.shutdown().await;
}

#[tokio::test]
async fn method_calling_conventions_preserve_domains_and_fold_left() {
    let mut session = DocumentSession::open("").await;
    for (source, expected) in [
        ("R = QQ[x,y]\nresult = ideal(x,y)\nresult\n", "Ideal"),
        ("f = ideal\nresult = f(12,18)\nresult\n", "Ideal"),
        ("f = method(Dispatch => Thing)\nf Sequence := List => x -> toList x\nresult = f(1,2,3)\nresult\n", "List"),
        ("f = method(Dispatch => Thing)\nf ZZ := String => x -> toString x\nresult = f(1)\nresult\n", "String"),
        ("f = method(Binary => true)\nf(ZZ,ZZ) := List => (x,y) -> {x,y}\nf(List,ZZ) := String => (x,y) -> toString x\nresult = f(1,2,3)\nresult\n", "String"),
        ("f = method(Binary => true)\nf Sequence := String => x -> toString x\nresult = f(1,2,3)\nresult\n", "String"),
        ("result = gcd(12,18,24)\nresult\n", "ZZ"),
        ("f = gcd\nresult = f(12,18,24)\nresult\n", "ZZ"),
    ] {
        session.replace(source).await;
        let line = source.lines().count() as u64 - 1;
        assert_eq!(hover_type_at(&mut session, line, 0).await, expected, "{source}");
        assert!(!session.diagnostic_codes().contains(&"T05"), "valid call: {source}\n{:?}", session.diagnostics());
    }
    session.shutdown().await;
}

#[tokio::test]
async fn disjoint_method_domains_warn_without_rejecting_uncertain_calls() {
    let mut session = DocumentSession::open("").await;
    for (source, expected) in [
        ("f = method()\nf ZZ := x -> x\nf(1,2)\n", true),
        ("f = method()\nf ZZ := x -> x\nf \"text\"\n", true),
        ("f = method()\nf ZZ := x -> x\nf mystery()\n", true),
        (
            "f = method()\nf ZZ := x -> x\nf(if condition then 1 else \"text\")\n",
            false,
        ),
        ("f = method()\nf UnknownType := x -> x\nf 1\n", false),
        (
            "f = method(Dispatch => Thing)\nf ZZ := x -> x\nf(1,2)\n",
            true,
        ),
        (
            "f = method(Dispatch => Thing)\nf Sequence := x -> x\nf(1,2)\n",
            false,
        ),
        (
            "f = method(Binary => true)\nf(ZZ,ZZ) := List => (x,y) -> {x,y}\nf(1,2,3)\n",
            true,
        ),
        ("ideal true\n", true),
        ("binomial(1,2,3)\n", true),
        ("f = x -> x\nf \"text\"\n", false),
        // A function body dispatches when it is called, after later installations.
        (
            "f = method()\nf String := s -> s\nh = () -> f 3\nf QQ := n -> n\n",
            true,
        ),
        (
            "f = method()\nf String := s -> s\nh = () -> f 3\nf ZZ := n -> n\n",
            false,
        ),
        (
            "T = new Type of HashTable\nl = () -> (new T) - (new T)\nT - T := (a, b) -> a\n",
            false,
        ),
        // A top-level branch runs where it is written, before later rebindings.
        ("x = 1\nif true then x + 1\nx = \"s\"\n", false),
        ("x = \"s\"\nif true then x + 1\nx = 1\n", true),
    ] {
        // Saved, since a body above an edit is checked again on save.
        session.replace(source).await;
        session.save().await;
        assert_eq!(
            session.diagnostic_codes().contains(&"T05"),
            expected,
            "unexpected T05 diagnostic state for:\n{source}\nall diagnostics: {:?}",
            session.diagnostics()
        );
    }
    session.shutdown().await;
}

#[tokio::test]
async fn scopes_bindings_and_callable_metadata_drive_editor_capabilities() {
    let source = concat!(
        "outside := 1\n",
        "f = parameter -> (\n",
        "  inside := parameter;\n",
        "  inside\n",
        ")\n",
        "outside\n",
        "[a, [b, c]] = [1, {2, 3}]\n",
        "p = method(Binary => true, TypicalValue => List)\n",
        "p(ZZ,ZZ) := p(List,ZZ) := (i,j) -> {i,j}\n",
        "result := p(1,2)\n",
        "result\n",
    );
    let mut session = DocumentSession::open(source).await;

    let local_completions = session.completion_labels("inside", 1).await;
    assert!(local_completions.iter().any(|label| label == "inside"));
    let global_completions = session.completion_labels("outside", 1).await;
    assert!(global_completions.iter().any(|label| label == "outside"));
    assert!(!global_completions.iter().any(|label| label == "inside"));

    let definition = session
        .request_at("textDocument/definition", "parameter", 1)
        .await;
    assert_eq!(
        definition["range"]["start"],
        position(source, "parameter", 0)
    );

    let symbols = session
        .request(
            "textDocument/documentSymbol",
            json!({"textDocument": {"uri": session.uri()}}),
        )
        .await;
    let symbol_names = response_array(&symbols)
        .iter()
        .filter_map(|symbol| symbol["name"].as_str())
        .collect::<Vec<_>>();
    for expected in ["outside", "f", "a", "b", "c", "p", "result"] {
        assert!(
            symbol_names.contains(&expected),
            "document symbols should contain {expected}: {symbols}"
        );
    }

    let signatures = session
        .request_at("textDocument/signatureHelp", "1,2", 0)
        .await;
    assert!(
        response_array(&signatures["signatures"])
            .iter()
            .any(|signature| signature["label"] == "p(ZZ, ZZ) -> List"),
        "local installed method signatures should reach signature help: {signatures}"
    );
    assert_eq!(hover_type_at(&mut session, 10, 0).await, "List");

    let tokens = semantic_tokens(&mut session).await;
    let function_token = session.semantic_token_type("function");
    let parameter_token = session.semantic_token_type("parameter");
    let (function_type, function_modifiers) = token_at(&tokens, source, "f", 0);
    assert_eq!(
        function_type, function_token,
        "local callables should be function tokens"
    );
    assert_ne!(
        function_modifiers & session.semantic_token_modifier("declaration"),
        0,
        "the callable declaration should carry the declaration modifier"
    );
    for occurrence in [0, 1] {
        assert_eq!(
            token_at(&tokens, source, "parameter", occurrence).0,
            parameter_token,
            "function parameters should retain the standard parameter role"
        );
    }

    session.shutdown().await;
}

#[tokio::test]
async fn algebraic_runtime_types_and_generator_rebinding_reach_hover() {
    let source = concat!(
        "R = QQ[a..d]\n",
        "I = ideal(a^2,b)\n",
        "Q = R/I\n",
        "M = Q^2\n",
        "J = ideal(a,b)\n",
        "N = M/J\n",
        "a\n",
        "b\n",
        "R\n",
        "I\n",
        "Q\n",
        "M\n",
        "J\n",
        "N\n",
    );
    let mut session = DocumentSession::open(source).await;
    let hints = inlay_labels_by_line(&mut session).await;
    for (line, expected) in [
        (6, "Q"),
        (7, "Q"),
        (8, "PolynomialRing"),
        (9, "↑Ideal"),
        (10, "QuotientRing"),
        (11, "Module"),
        (12, "↑Ideal"),
        (13, "Module"),
    ] {
        assert!(
            hints
                .iter()
                .any(|(hint_line, label)| *hint_line == line && label == expected),
            "missing {expected} hint on line {line}: {hints:?}"
        );
    }

    session
        .replace(
            "before := u_0\nS = ZZ/101[t_0..t_3]\nafter := t_1\nV = QQ[Variables => 3, VariableBaseName => v]\ngenerated := v_2\nt\nS\nbefore\nafter\ngenerated\n",
        )
        .await;
    let hints = inlay_labels_by_line(&mut session).await;
    for (line, expected) in [
        (5, "IndexedVariableTable"),
        (6, "PolynomialRing"),
        (7, "IndexedVariable"),
        (8, "S"),
        (9, "V"),
    ] {
        assert!(
            hints
                .iter()
                .any(|(hint_line, label)| *hint_line == line && label == expected),
            "missing {expected} hint on line {line}: {hints:?}"
        );
    }

    session
        .replace("A = QQ[x]\nJ = ideal(x^2)\nQ = A/J\nx\nQ\nT = QQ[y]/J\ny\nT\n")
        .await;
    let hints = inlay_labels_by_line(&mut session).await;
    for (line, expected) in [(3, "Q"), (4, "QuotientRing"), (6, "T"), (7, "QuotientRing")] {
        assert!(
            hints
                .iter()
                .any(|(hint_line, label)| *hint_line == line && label == expected),
            "missing {expected} hint on line {line}: {hints:?}"
        );
    }

    session
        .replace("R = QQ[x]\nf = x^2\nJ = ideal(f)\nf\nJ\n")
        .await;
    let hints = inlay_labels_by_line(&mut session).await;
    assert!(hints.contains(&(3, "↑RingElement".to_string())));
    assert!(hints.contains(&(4, "↑Ideal".to_string())));

    session.shutdown().await;
}

#[tokio::test]
async fn ring_indexed_generators_distinguish_indices_and_cartesian_ranges() {
    let source = concat!(
        "R = QQ[a..c, x_1..y_3, w_2, v, t_{1,2}..u_{2,3}, z_{-1,2}]\n",
        "a\nb\nc\nd\nx\nx_1\nx_3\nx_4\ny_2\ny_0\nw_2\nw_3\nv\n",
        "t_{1,2}\nt_{2,3}\nt_{1,3}\nt_{2,2}\nt_{3,2}\nu_{2,3}\nu_{1,4}\nz_{-1,2}\nz_{1,2}\n",
    );
    let mut session = DocumentSession::open(source).await;
    let hints = inlay_labels_by_line(&mut session).await;
    for (line, expected) in [
        (1, "R"),
        (2, "R"),
        (3, "R"),
        (4, "Symbol"),
        (5, "IndexedVariableTable"),
        (6, "R"),
        (7, "R"),
        (8, "IndexedVariable"),
        (9, "R"),
        (10, "IndexedVariable"),
        (11, "R"),
        (12, "IndexedVariable"),
        (13, "R"),
        (14, "R"),
        (15, "R"),
        (16, "R"),
        (17, "R"),
        (18, "IndexedVariable"),
        (19, "R"),
        (20, "IndexedVariable"),
        (21, "R"),
        (22, "IndexedVariable"),
    ] {
        assert!(
            hints.contains(&(line, expected.to_string())),
            "missing {expected} on line {line}: {hints:?}"
        );
    }
    session.shutdown().await;
}

#[tokio::test]
async fn ring_generator_reuse_updates_only_the_current_table_entries() {
    let source = concat!(
        "R = QQ[x_1, x_3, a]\n",
        "x_1\nx_2\nx_3\na\n",
        "S = QQ[x_2..x_3, a]\n",
        "x_1\nx_2\nx_3\na\n",
        "T = QQ[x]\n",
        "x\nx_1\n",
        "U = QQ[x_4]\n",
        "x\nx_1\nx_4\n",
        "Q = U/ideal(x_4^2)\n",
        "x_1\nx_4\n",
        "x = 7\nx\n",
        "V = QQ[x_5]\nx_4\nx_5\n",
    );
    let mut session = DocumentSession::open(source).await;
    let hints = inlay_labels_by_line(&mut session).await;
    for (line, expected) in [
        (1, "R"),
        (2, "IndexedVariable"),
        (3, "R"),
        (4, "R"),
        (6, "R"),
        (7, "S"),
        (8, "S"),
        (9, "S"),
        (11, "T"),
        (12, "IndexedVariable"),
        (14, "IndexedVariableTable"),
        (15, "IndexedVariable"),
        (16, "U"),
        (18, "IndexedVariable"),
        (19, "Q"),
        (21, "ZZ"),
        (23, "IndexedVariable"),
        (24, "V"),
    ] {
        assert!(
            hints.contains(&(line, expected.to_string())),
            "missing {expected} on line {line}: {hints:?}"
        );
    }
    session.shutdown().await;
}

#[tokio::test]
async fn ring_generated_variable_counts_bound_the_indices() {
    let mut session = DocumentSession::open(concat!(
        "R = QQ[Variables => 3, VariableBaseName => v]\n",
        "v_0\nv_2\nv_3\nv_(-1)\n",
        "S = QQ[v_1]\nv_0\nv_1\nv_2\nv_3\n",
    ))
    .await;
    let hints = inlay_labels_by_line(&mut session).await;
    for (line, expected) in [
        (1, "R"),
        (2, "R"),
        (3, "IndexedVariable"),
        (4, "IndexedVariable"),
        (6, "R"),
        (7, "S"),
        (8, "R"),
        (9, "IndexedVariable"),
    ] {
        assert!(
            hints.contains(&(line, expected.to_string())),
            "missing {expected} on line {line}: {hints:?}"
        );
    }
    session.shutdown().await;
}

#[tokio::test]
async fn ring_quotients_rebind_all_disjoint_index_specs() {
    let mut session = DocumentSession::open(concat!(
        "R = QQ[x_1, x_3, x_5..x_7]\n",
        "S = QQ[x_2]\n",
        "Q = R/ideal(x_1^2)\n",
        "x_1\nx_2\nx_3\nx_4\nx_5\nx_7\nx_8\n",
    ))
    .await;
    let hints = inlay_labels_by_line(&mut session).await;
    for (line, expected) in [
        (3, "Q"),
        (4, "S"),
        (5, "Q"),
        (6, "IndexedVariable"),
        (7, "Q"),
        (8, "Q"),
        (9, "IndexedVariable"),
    ] {
        assert!(
            hints.contains(&(line, expected.to_string())),
            "missing {expected} on line {line}: {hints:?}"
        );
    }
    session.shutdown().await;
}

#[tokio::test]
async fn numeric_literal_promotion_preserves_the_ring_element_type() {
    let mut session = DocumentSession::open(
        "S = QQ[x]\nR = S\na := 1_R\nb := (2)_R\nc := (2.5)_(R)\nq := 3_QQ\na\nb\nc\nq\n",
    )
    .await;

    for (line, expected) in [(6, "S"), (7, "S"), (8, "S"), (9, "QQ")] {
        assert_eq!(hover_type_at(&mut session, line, 0).await, expected);
    }

    session.shutdown().await;
}

const PACKAGE_WITH_TEST: &str = concat!(
    "newPackage \"Pkg\"\n",
    "export {\"double\"}\n",
    "double = x -> 2 * x\n",
    "helper = x -> x\n",
    "TEST ///\n",
    "result := double 3\n",
    "assert(result == 6)\n",
    "helper\n",
    "///\n",
    "endPackage \"Pkg\"\n",
);

const PACKAGE_WITH_OPTIONS: &str = concat!(
    "newPackage(\"Pkg\", PackageImports => {\"Graphs\"}, PackageExports => {\"Chordal\"})\n",
    "export {\"double\", \"Twice\" => \"double\"}\n",
    "double = x -> 2 * x\n",
    "shape = (Digraph, ChordalGraph)\n",
    "endPackage \"Pkg\"\n",
);

#[tokio::test]
async fn package_constructors_bind_names_from_typed_string_arguments() {
    for (declaration, name) in [
        ("newPackage \"AlphaPkg\"", "AlphaPkg"),
        ("newPackage(\"BetaPkg\", PackageImports => {})", "BetaPkg"),
        ("newPackage ///GammaPkg///", "GammaPkg"),
    ] {
        let mut session = DocumentSession::open(&format!("{declaration}\n{name}\n")).await;
        let definition = session.request_at("textDocument/definition", name, 1).await;
        assert_eq!(
            definition["range"]["start"]["line"], 0,
            "{declaration}: {definition}"
        );
        session.shutdown().await;
    }
}

#[tokio::test]
async fn exported_name_strings_refer_to_the_globals_they_name() {
    let mut session = DocumentSession::open(PACKAGE_WITH_OPTIONS).await;
    let definition_line = 2;

    for occurrence in [0, 1] {
        let definition = session
            .request_at("textDocument/definition", "double", occurrence)
            .await;
        assert_eq!(
            definition["range"]["start"]["line"], definition_line,
            "an exported name resolves to the global it names: {definition}"
        );
    }

    let references = session
        .request(
            "textDocument/references",
            json!({
                "textDocument": {"uri": session.uri()},
                "position": position(PACKAGE_WITH_OPTIONS, "double", 2),
                "context": {"includeDeclaration": true}
            }),
        )
        .await;
    assert_eq!(
        response_array(&references).len(),
        3,
        "both export strings and the definition: {references}"
    );

    let highlights = session
        .request_at("textDocument/documentHighlight", "double", 0)
        .await;
    assert_eq!(
        response_array(&highlights).len(),
        3,
        "an export string highlights the global it names: {highlights}"
    );

    let hover = session.request_at("textDocument/hover", "double", 0).await;
    assert!(
        hover.to_string().contains("double"),
        "an export string hovers as the global it names: {hover}"
    );

    let rename = session
        .request(
            "textDocument/rename",
            json!({
                "textDocument": {"uri": session.uri()},
                "position": position(PACKAGE_WITH_OPTIONS, "double", 0),
                "newName": "triple"
            }),
        )
        .await;
    let edited_starts = response_array(&rename["changes"][session.uri()])
        .iter()
        .map(|edit| edit["range"]["start"].clone())
        .collect::<Vec<_>>();
    assert_eq!(
        edited_starts,
        [0, 1, 2].map(|occurrence| position(PACKAGE_WITH_OPTIONS, "double", occurrence)),
        "renaming from an export string renames the name inside its quotes and the global"
    );
    let synonym = session
        .request_at("textDocument/definition", "Twice", 0)
        .await;
    assert!(
        response_array_or_empty(&synonym).is_empty(),
        "a synonym is a new name, not a use of a package global: {synonym}"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn package_options_load_the_packages_they_list() {
    let mut session = DocumentSession::open(PACKAGE_WITH_OPTIONS).await;
    let tokens = semantic_tokens(&mut session).await;
    let namespace = session.semantic_token_type("namespace");

    for package in ["Graphs", "Chordal"] {
        assert_eq!(
            token_at(&tokens, PACKAGE_WITH_OPTIONS, &format!("\"{package}\""), 0).0,
            namespace,
            "a package an option lists is a package object"
        );
    }
    for loaded in ["Digraph", "ChordalGraph"] {
        assert_eq!(
            token_at(&tokens, PACKAGE_WITH_OPTIONS, loaded, 0).0,
            session.semantic_token_type("type"),
            "{loaded} is loaded by the option listing its package"
        );
    }

    let without_options = PACKAGE_WITH_OPTIONS.replace(
        ", PackageImports => {\"Graphs\"}, PackageExports => {\"Chordal\"}",
        "",
    );
    session.replace(&without_options).await;
    let tokens = semantic_tokens(&mut session).await;
    assert_eq!(
        token_at(&tokens, &without_options, "Digraph", 0),
        (session.semantic_token_type("variable"), 0),
        "without the option the package is not loaded"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn test_block_code_is_analyzed_as_a_session_that_loaded_the_package() {
    let mut session = DocumentSession::open(PACKAGE_WITH_TEST).await;

    let tokens = semantic_tokens(&mut session).await;
    let function = session.semantic_token_type("function");
    assert_eq!(
        token_at(&tokens, PACKAGE_WITH_TEST, "double", 2).0,
        function,
        "an exported global is seen in the TEST block"
    );
    assert_eq!(
        token_at(&tokens, PACKAGE_WITH_TEST, "helper", 1),
        (
            session.semantic_token_type("variable"),
            session.semantic_token_modifier("test")
                | session.semantic_token_modifier("injectedCode"),
        ),
        "an unexported global is not"
    );
    assert_eq!(
        token_at(&tokens, PACKAGE_WITH_TEST, "assert", 0).0,
        session.semantic_token_type("method"),
        "assert is a method function"
    );

    let definition = session
        .request_at("textDocument/definition", "double", 2)
        .await;
    assert!(
        definition.to_string().contains("\"line\":2"),
        "an exported name in a TEST block resolves to the package's definition: {definition}"
    );
    let private = session
        .request_at("textDocument/definition", "helper", 1)
        .await;
    assert!(
        response_array_or_empty(&private).is_empty(),
        "a private name resolves to nothing in a TEST block: {private}"
    );

    let references = session
        .request(
            "textDocument/references",
            json!({
                "textDocument": {"uri": session.uri()},
                "position": position(PACKAGE_WITH_TEST, "result", 1),
                "context": {"includeDeclaration": true}
            }),
        )
        .await;
    assert_eq!(
        response_array(&references).len(),
        2,
        "a TEST block's own binding has its references inside the block: {references}"
    );
    let exported_references = session
        .request(
            "textDocument/references",
            json!({
                "textDocument": {"uri": session.uri()},
                "position": position(PACKAGE_WITH_TEST, "double", 1),
                "context": {"includeDeclaration": true}
            }),
        )
        .await;
    assert_eq!(
        response_array(&exported_references).len(),
        3,
        "the export, the package's definition, and the TEST block's use: {exported_references}"
    );

    let broken = PACKAGE_WITH_TEST.replace("assert(result == 6)", "assert(result == ]");
    session.replace(&broken).await;
    session.save().await;
    assert!(
        session
            .diagnostic_lines("X01")
            .iter()
            .chain(&session.diagnostic_lines("X02"))
            .any(|line| (5..=7).contains(line)),
        "a syntax error in a TEST block is reported in it: {:?}",
        session.diagnostics()
    );
    session.shutdown().await;
}

fn response_array_or_empty(result: &Value) -> Vec<Value> {
    result.as_array().cloned().unwrap_or_default()
}

#[tokio::test]
async fn an_instance_of_a_type_parameter_has_no_deducible_codomain() {
    let source = concat!(
        "MarkdownType = new Type of List\n",
        "MarkdownType Thing := (T, x) -> new T from if instance(x, VisibleList) then toList x else {x}\n",
    );
    let mut session = DocumentSession::open(source).await;
    assert!(
        session.diagnostic_lines("T03").is_empty(),
        "`T` is a parameter, not a type name: {:?}",
        session.diagnostics()
    );

    let global = concat!(
        "MarkdownType = new Type of List\n",
        "wrap = method()\n",
        "wrap Thing := x -> new MarkdownType from {x}\n",
    );
    replace_and_assert_diagnostic(&mut session, global, "T03", true).await;
    session.shutdown().await;
}

#[tokio::test]
async fn a_codomain_known_only_at_run_time_is_not_suggested_as_an_annotation() {
    let source = concat!(
        "MarkdownType = new Type of List\n",
        "MarkdownType Thing := (T, x) -> new T from if instance(x, VisibleList) then toList x else {x}\n",
    );
    let mut session = DocumentSession::open(source).await;
    assert!(
        session.diagnostic_lines("T03").is_empty(),
        "`T` is a parameter, so no annotation can name it: {:?}",
        session.diagnostics()
    );

    let global = concat!(
        "MarkdownType = new Type of List\n",
        "wrap = method()\n",
        "wrap Thing := x -> new MarkdownType from {x}\n",
    );
    replace_and_assert_diagnostic(&mut session, global, "T03", true).await;
    session.shutdown().await;
}

#[tokio::test]
async fn an_installation_of_a_library_method_inherits_its_typical_value() {
    let source = concat!(
        "MarkdownMath = new Type of List\n",
        "toString MarkdownMath := x -> \"$\" | concatenate toList x | \"$\"\n",
    );
    let session = DocumentSession::open(source).await;
    assert!(
        session.diagnostic_lines("T03").is_empty(),
        "`toString` already has the typical value `String`: {:?}",
        session.diagnostics()
    );
    session.shutdown().await;
}

#[tokio::test]
async fn delimited_application_precedence_is_independent_of_ring_semantics() {
    let mut session = DocumentSession::open("").await;
    for (domain, argument) in [("Array", "[1]"), ("AngleBarList", "<|1|>"), ("List", "{1}")] {
        for (expression, expected) in [
            (format!("f{argument}/2"), "Boolean"),
            (format!("f {argument} / 2"), "Boolean"),
            (format!("(f{argument})/2"), "Boolean"),
            (format!("f{argument} / 2 / 3"), "RR"),
            (format!("f{argument} / (2+1)"), "Boolean"),
            (format!("f{argument} ^ 2"), "Boolean"),
        ] {
            let source = format!(
                concat!(
                    "f = method()\n",
                    "f {domain} := String => values -> \"value\"\n",
                    "String / ZZ := Boolean => (left, right) -> true\n",
                    "Boolean / ZZ := RR => (left, right) -> 1.0\n",
                    "String ^ ZZ := Boolean => (left, right) -> true\n",
                    "result = {expression}\nresult\n",
                ),
                domain = domain,
                expression = expression
            );
            session.replace(&source).await;
            assert_eq!(
                hover_type_at(&mut session, 6, 0).await,
                expected,
                "wrong application precedence for {expression:?}"
            );
        }
    }
    session.shutdown().await;
}

#[tokio::test]
async fn documentation_strings_highlight_their_code_as_what_it_names() {
    let source = concat!(
        "newPackage \"Foo\"\n",
        "export {\"bar\", \"Baz\"}\n",
        "exportMutable {\"counter\"}\n",
        "Baz = new Type of HashTable\n",
        "counter = 0\n",
        "bar = method()\n",
        "bar ZZ := n -> n + 1\n",
        "beginDocumentation()\n",
        "doc ///\n",
        "Key\n",
        "  (bar, ZZ)\n",
        "Usage\n",
        "  bar(arg, n)\n",
        "Inputs\n",
        "  arg:ZZ\n",
        "Description\n",
        "  Text\n",
        "    See @TO \"Foo\"@ and @TO Baz@ and @TO \"no such page\"@.\n",
        "///\n",
    );
    let mut session = DocumentSession::open(source).await;
    let tokens = semantic_tokens(&mut session).await;
    let token_type =
        |needle: &str, occurrence: usize| token_at(&tokens, source, needle, occurrence).0;

    assert_eq!(token_type("Key", 0), session.semantic_token_type("keyword"));
    assert_eq!(
        token_type("bar, ZZ", 0),
        session.semantic_token_type("method")
    );
    assert_eq!(token_type("ZZ)", 0), session.semantic_token_type("type"));
    assert_eq!(
        token_type("bar(arg", 0),
        session.semantic_token_type("method")
    );
    // `arg` is an input of the page; `n`, only some function's parameter.
    assert_eq!(
        token_type("arg, n", 0),
        session.semantic_token_type("parameter")
    );
    assert_eq!(
        token_type("n)\nInputs", 0),
        session.semantic_token_type("variable"),
        "unresolved code names retain a variable token"
    );
    assert_eq!(
        token_type("arg:", 0),
        session.semantic_token_type("parameter")
    );
    assert_eq!(
        token_type("\"Foo\"@", 0),
        session.semantic_token_type("namespace")
    );
    assert_eq!(token_type("Baz@", 0), session.semantic_token_type("type"));
    let counter = position(source, "counter\"", 0);
    assert!(
        !tokens.iter().any(|(line, character, ..)| {
            Some(*line) == counter["line"].as_u64()
                && Some(*character) == counter["character"].as_u64()
        }),
        "a plain mutable export keeps the surrounding string's highlighting"
    );
    // A link to no symbol leaves its string uncovered.
    let unknown_link = position(source, "no such page", 0);
    assert!(
        !tokens.iter().any(|(line, character, ..)| {
            Some(*line) == unknown_link["line"].as_u64()
                && Some(*character) == unknown_link["character"].as_u64()
        }),
        "a link to no symbol keeps its string's highlight"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn deduced_codomains_type_later_calls_and_are_marked_in_hover() {
    let source = concat!(
        "Point2D = new Type of List\n",
        "point = method()\n",
        "point(ZZ,ZZ) := (x,y) -> new Point2D from {x,y}\n",
        "p = point(1,2)\n",
    );
    let mut session = DocumentSession::open(source).await;

    assert_eq!(hover_type_at(&mut session, 3, 0).await, "Point2D");
    assert!(
        session.diagnostic_codes().contains(&"T03"),
        "a deduced codomain is still worth annotating: {:?}",
        session.diagnostics()
    );
    let hover = session.request_at("textDocument/hover", "point", 0).await;
    let markdown = hover["contents"]["value"].as_str().unwrap_or_default();
    assert!(
        markdown.contains("point(ZZ, ZZ) -> Point2D  -- deduced"),
        "{markdown}"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn simple_doc_prose_reads_its_tex_markup_and_the_string_is_documentation() {
    let source = concat!(
        "newPackage \"Foo\"\n",
        "export {\"f\"}\n",
        "f = n -> n + 1\n",
        "beginDocumentation()\n",
        "doc ///\n",
        "Key\n",
        "  f\n",
        "Headline\n",
        "  adds one\n",
        "Description\n",
        "  Text\n",
        "    Takes {\\tt n} to {\\bf the next} number -- see \\url{https://macaulay2.com}, 1--2.\n",
        "  Example\n",
        "    f 2\n",
        "///\n",
    );
    let mut session = DocumentSession::open(source).await;

    let hover = session.request_at("textDocument/hover", "f", 2).await;
    let markdown = hover["contents"]["value"].as_str().unwrap_or_default();
    assert!(
        markdown.contains("Takes `n` to **the next** number -- see <https://macaulay2.com>, 1–2."),
        "{markdown}"
    );

    let tokens = semantic_tokens(&mut session).await;
    let markup = session.semantic_token_type("macro");
    for delimiter in ["{\\tt", "} to", "{\\bf", "} number", "\\url{", "}, 1"] {
        assert_eq!(
            token_at(&tokens, source, delimiter, 0).0,
            markup,
            "{delimiter} is markup"
        );
    }
    for (styled, style) in [
        ("n} to", "monospace"),
        ("the next", "strong"),
        ("https://", "url"),
        ("adds one", "strong"),
    ] {
        let (token_type, modifiers) = token_at(&tokens, source, styled, 0);
        assert_eq!(
            token_type,
            session.semantic_token_type("string"),
            "styled text stays text"
        );
        assert_ne!(
            modifiers & session.semantic_token_modifier(style),
            0,
            "{styled} is {style}"
        );
    }
    assert_eq!(
        token_at(&tokens, source, "Text", 0),
        (
            session.semantic_token_type("keyword"),
            session.semantic_token_modifier("documentation")
        ),
        "a part of a section is a section keyword like any other"
    );
    let (string_type, modifiers) = token_at(&tokens, source, "///\nKey", 0);
    assert_eq!(string_type, session.semantic_token_type("string"));
    assert_ne!(
        modifiers & session.semantic_token_modifier("documentation"),
        0,
        "the documentation string is documentation"
    );
    assert_eq!(
        token_at(&tokens, source, "2\n///", 0).0,
        session.semantic_token_type("number"),
        "syntax highlighting cannot see the literals of example code"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn documentation_markup_marks_delimiters_links_and_option_keys() {
    let source = concat!(
        "newPackage \"Pkg\"\n",
        "export {\"area\", \"Coarse\"}\n",
        "area = method(Options => {Coarse => false})\n",
        "area ZZ := o -> n -> n\n",
        "beginDocumentation()\n",
        "doc ///\n",
        "Key\n",
        "  [area, Coarse]\n",
        "Headline\n",
        "  coarse areas\n",
        "Description\n",
        "  Text\n",
        "    See @TO area@ and {\\tt typed} text.\n",
        "  Example\n",
        "    area 3\n",
        "///\n",
        "document { Key => [area, Coarse], PARA { TT \"mono\", TO area } }\n",
        "endPackage \"Pkg\"\n",
    );
    let mut session = DocumentSession::open(source).await;
    let tokens = semantic_tokens(&mut session).await;
    let token = |needle: &str, occurrence: usize| token_at(&tokens, source, needle, occurrence);
    let documentation = session.semantic_token_modifier("documentation");
    let option = session.semantic_token_modifier("optionalParameter");
    let example = session.semantic_token_modifier("example");
    let monospace = session.semantic_token_modifier("monospace");
    let macro_type = session.semantic_token_type("macro");
    let string = session.semantic_token_type("string");
    let decorator = session.semantic_token_type("decorator");

    for occurrence in [2, 3] {
        assert_eq!(
            token("Coarse", occurrence),
            (
                session.semantic_token_type("property"),
                option | documentation | session.semantic_token_modifier("documentTag")
            ),
            "the option of an optional-argument key is an option name"
        );
    }
    assert_eq!(
        token("{\\tt ", 0).0,
        macro_type,
        "the TeX delimiter is markup"
    );
    assert_eq!(
        token("} text", 0).0,
        macro_type,
        "the closing brace is markup"
    );
    assert_eq!(
        token("typed", 0),
        (string, documentation | monospace),
        "styled text stays text"
    );
    assert_eq!(token("TT", 0).0, macro_type);
    assert_eq!(token("\"mono\"", 0), (string, documentation | monospace));
    for occurrence in [0, 1] {
        assert_eq!(token("TO area", occurrence).0, decorator, "a link is a tag");
    }
    let (keyword_type, keyword_modifiers) = token("Example", 0);
    assert_eq!(keyword_type, session.semantic_token_type("keyword"));
    assert_eq!(
        keyword_modifiers & example,
        0,
        "the keyword is not example code"
    );
    let (example_type, example_modifiers) = token("area 3", 0);
    assert_eq!(
        example_type,
        session.semantic_token_type("method"),
        "example code sees the package's exports"
    );
    assert_ne!(example_modifiers & example, 0);

    session.shutdown().await;
}

/// Ring variables the program determines reach the client as inline values,
/// subscripts past a written ring's variables as `E14` errors, and lookups
/// of names it lacks as `E15` errors, each once: a holder around a
/// subscript, `(S_6)` or a function body ending in one, adds nothing.
#[tokio::test]
async fn ring_subscripts_evaluate_to_inline_values_and_bound_errors() {
    let mut session = DocumentSession::open(concat!(
        "R = RR_7\n",
        "S = R[x_0..y_2, z, w_(1,1)]\n",
        "S_6\n",
        "T = S[t]\n",
        "(T_1, T_9)\n",
        "U = R[u]\n",
        "U_1\n",
        "P = RR[p, q_1]\n",
        "(\"q_1\"_P, \"q\"_P)\n",
        "(S_6)\n",
        "f = () -> (V := QQ[v]; V_5)\n",
    ))
    .await;
    assert_eq!(
        inline_values(&mut session).await,
        vec![
            (2, "S_6 = z".to_string()),
            (4, "T_1 = x_0".to_string()),
            (8, "\"q_1\"_P = q_1".to_string()),
            (9, "S_6 = z".to_string()),
            (10, "QQ[v] = 1 variable, char 0, dim 1".to_string()),
        ]
    );

    assert_eq!(session.diagnostic_lines("E14"), vec![4, 6, 10]);
    assert_eq!(session.diagnostic_lines("E15"), vec![8]);
    let messages = session
        .diagnostics()
        .iter()
        .filter(|diagnostic| diagnostic["code"] == "E14")
        .map(|diagnostic| {
            diagnostic["message"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        })
        .collect::<Vec<_>>();
    assert!(
        messages[0].starts_with("index 9 out of bounds 0 .. 8"),
        "unexpected message: {messages:?}"
    );
}

/// Range filtering follows relocated syntax cells after an edit.
#[tokio::test]
async fn inline_values_respect_requested_ranges_after_cell_relocation() {
    let source = "S = QQ[x,y]\nS_0\nS_1\n";
    let mut session = DocumentSession::open(source).await;
    session.replace(&format!("-- 😀\n{source}")).await;
    let values = session
        .request(
            "textDocument/inlineValue",
            json!({
                "textDocument": {"uri": session.uri()},
                "range": {"start": {"line": 3, "character": 0}, "end": {"line": 3, "character": 3}},
                "context": {"frameId": 0, "stoppedLocation": {
                    "start": {"line": 3, "character": 0}, "end": {"line": 3, "character": 3}
                }}
            }),
        )
        .await;
    let values = response_array(&values);
    assert_eq!(values.len(), 1, "{values:?}");
    assert_eq!(values[0]["text"], "S_1 = y");
    assert_eq!(values[0]["range"]["start"]["line"], 3);
    session.shutdown().await;
}

#[tokio::test]
async fn parse_diagnostics_follow_malformed_cells_across_edits() {
    let source = "a = 1\nf = x -> (x + )\nb = 2\n";
    let mut session = DocumentSession::open(source).await;
    assert_eq!(session.diagnostic_lines("X01"), vec![1]);
    session.replace(&format!("-- α\n{source}")).await;
    assert_eq!(session.diagnostic_lines("X01"), vec![2]);
    session
        .replace("-- α\na = 1\nf = x -> (x + 1)\nb = 2\n")
        .await;
    assert!(session.diagnostic_lines("X01").is_empty());
    session.shutdown().await;
}

/// Typed operands retain scope and output-history semantics when shared cells move
/// and later revisions change the type of a preceding binding.
#[tokio::test]
async fn typed_inference_tracks_scope_output_history_and_revisions() {
    let source = concat!(
        "label = \"α\"\n",
        "number = 7\n",
        "first = oo\n",
        "muted = false;\n",
        "second = oo\n",
        "quoted = symbol number\n",
        "inside = \"inner\"\n",
        "readLocal = input -> (inside := false; inside)\n",
        "outside = inside\n",
        "branch = if true then number else first\n",
    );
    let mut session = DocumentSession::open(source).await;
    for (line, expected) in [
        (2, "ZZ"),
        (4, "Boolean"),
        (5, "Symbol"),
        (6, "String"),
        (8, "String"),
        (9, "ZZ"),
    ] {
        assert_eq!(hover_type_at(&mut session, line, 1).await, expected);
    }

    let relocated = source.replacen("\"α\"", "\"αβγδε\"", 1);
    session.replace(&relocated).await;
    assert_eq!(hover_type_at(&mut session, 4, 1).await, "Boolean");
    assert_eq!(hover_type_at(&mut session, 8, 1).await, "String");

    session
        .replace(&relocated.replacen("number = 7", "number = false", 1))
        .await;
    for (line, expected) in [
        (2, "Boolean"),
        (4, "Boolean"),
        (5, "Symbol"),
        (8, "String"),
        (9, "Boolean"),
    ] {
        assert_eq!(hover_type_at(&mut session, line, 1).await, expected);
    }
}

/// Retained ring lookups follow shifted cells, aliases, changed generators, and
/// newly invalid indices rather than reusing a previous revision's value.
#[tokio::test]
async fn typed_ring_values_follow_aliases_across_document_revisions() {
    let body = concat!(
        "A = R\n",
        "selected := A_1\n",
        "promoted := 1_A\n",
        "selected\n",
        "promoted\n",
    );
    let mut session = DocumentSession::open(&format!("R = QQ[x_0..x_2]\n{body}")).await;
    for (prefix, variables, expected) in [
        ("", "x_0..x_2", "x_1"),
        ("-- α\n", "x_0..x_2", "x_1"),
        ("-- α\n", "y_0..y_2", "y_1"),
    ] {
        session
            .replace(&format!("{prefix}R = QQ[{variables}]\n{body}"))
            .await;
        let shift = prefix.lines().count() as u64;
        assert_eq!(hover_type_at(&mut session, shift + 4, 0).await, "R");
        assert_eq!(hover_type_at(&mut session, shift + 5, 0).await, "R");
        let values = inline_values(&mut session).await;
        assert!(
            values.contains(&(shift + 2, format!("A_1 = {expected}"))),
            "{values:?}"
        );
        assert!(session.diagnostic_lines("E14").is_empty());
    }
    session.replace(&format!("-- α\nR = QQ[y_0]\n{body}")).await;
    assert_eq!(session.diagnostic_lines("E14"), vec![3]);
    session.shutdown().await;
}

/// Inline values show what algebraic expressions certainly evaluate to: exact
/// arithmetic and logic with Macaulay2's semantics, the invariants of rings the
/// program writes out, and the shapes of matrices and ideals; names count only
/// when assigned once.
#[tokio::test]
async fn inline_values_evaluate_exact_arithmetic_and_ring_invariants() {
    let source = concat!(
        "n = 5\n",
        "a = 2^10 + n\n",
        "b = 7 // 2 * 3\n",
        "c = (-7) % 3\n",
        "d = binomial(10, 3)\n",
        "e = 1 < 2 and not false\n",
        "f = 4/2 === 2\n",
        "g = 1/0\n",
        "m = 2\n",
        "m = m + 1\n",
        "h = m * 2\n",
        "R = QQ[x, y, z]\n",
        "dimension = dim R\n",
        "generators = numgens R\n",
        "characteristic = char (ZZ/101)\n",
        "M = matrix {{1, 2, 3}, {4, 5, 6}}\n",
        "rows = numRows M\n",
        "P = M * transpose M\n",
        "I = ideal(x^2, y)\n",
        "count = numgens I\n",
    );
    let mut session = DocumentSession::open(source).await;
    let texts = inline_value_texts(&mut session).await;
    for expected in [
        "2^10 + n = 1029",
        "7 // 2 * 3 = 9",
        "(-7) % 3 = 2",
        "binomial(10, 3) = 120",
        "1 < 2 and not false = true",
        "4/2 === 2 = false",
        "QQ[x, y, z] = 3 variables, char 0, dim 3",
        "dim R = 3",
        "numgens R = 3",
        "char (ZZ/101) = 101",
        "matrix {{1, 2, 3}, {4, 5, 6}} = 2×3 matrix",
        "numRows M = 2",
        "M * transpose M = 2×2 matrix",
        "ideal(x^2, y) = ideal with 2 generators",
        "numgens I = 2",
    ] {
        assert!(
            texts.contains(&expected.to_owned()),
            "{expected:?} in {texts:?}"
        );
    }
    for unexpected in ["1/0", "m * 2", "m + 1", "5 = 5", "n = 5"] {
        assert!(
            !texts.iter().any(|text| text.starts_with(unexpected)),
            "{unexpected:?} must not be evaluated: {texts:?}"
        );
    }

    // The output variables hold what Macaulay2 1.26 binds: a muted input is
    // still output, a null one leaves `oo` and shifts `ooo` and `oooo`, `oN`
    // names input `N`, and a function body reads them only when called.
    session
        .replace(concat!(
            "3\n",
            "oo + 1\n",
            "5;\n",
            "oo * 2\n",
            "x = 7\n",
            "null\n",
            "oo - oooo\n",
            "o1 + o4\n",
            "f = () -> oo * 3\n",
            "y := 4\n",
            "oo + 1\n",
        ))
        .await;
    let values = inline_values(&mut session).await;
    for expected in [
        (1, "oo + 1 = 4"),
        (3, "oo * 2 = 10"),
        (6, "oo - oooo = -3"),
        (7, "o1 + o4 = 13"),
        (10, "oo + 1 = 5"),
    ] {
        assert!(
            values.contains(&(expected.0, expected.1.to_string())),
            "{expected:?} in {values:?}"
        );
    }
    assert!(
        !values.iter().any(|(line, _)| *line == 8),
        "a function body reads `oo` when called: {values:?}"
    );
    session.shutdown().await;
}

/// An expression lives in the ring its operands promote to along the
/// lineage of coefficient and quotiented rings; rings built separately, even
/// identically (`p` of the later `U` against `T_0`), never mix, and a number joins a ring only if it promotes to
/// the field the ring is built on.
#[tokio::test]
async fn inline_values_name_the_ring_an_expression_lives_in() {
    let source = concat!(
        "A = ZZ[x, y]\n",
        "B = A[y, z]/ideal(y)\n",
        "C = B[x, z]/ideal(x - z)\n",
        "T = QQ[p]\n",
        "U = QQ[p]\n",
        "V = ZZ[q]\n",
        "(1 + x - z) * y\n",
        "p + 1/2\n",
        "p * 1.5\n",
        "p + T_0\n",
        "T_0 + 1/2\n",
        "q + 1/2\n",
        "k = 1\n",
        "T_k * 2\n",
    );
    let mut session = DocumentSession::open(source).await;
    let texts = inline_value_texts(&mut session).await;
    for expected in [
        "(1 + x - z) * y in C",
        "p + 1/2 in U",
        "T_0 + 1/2 in T",
        "T_k * 2 in T",
    ] {
        assert!(
            texts.contains(&expected.to_owned()),
            "{expected:?} in {texts:?}"
        );
    }
    for unrelated in ["p * 1.5", "p + T_0", "q + 1/2"] {
        assert!(
            !texts
                .iter()
                .any(|text| text.starts_with(unrelated) && text.contains(" in ")),
            "{unrelated:?} mixes rings the interpreter will not mix: {texts:?}"
        );
    }
    session.shutdown().await;
}

/// `use R` rebinds the names of R's own variables to R's generators, so the
/// ring a name denotes follows the source order of constructions and `use`s;
/// the variables of coefficient rings keep the names they have.
#[tokio::test]
async fn use_rebinds_the_names_of_a_rings_own_variables() {
    let mut session = DocumentSession::open(concat!(
        "R = QQ[x, y]\n",
        "S = QQ[x]\n",
        "x\n",
        "use R\n",
        "x\n",
        "y\n",
        "use S\n",
        "x\n",
        "y\n",
        "A = ZZ[a]\n",
        "B = A[b]\n",
        "use A\n",
        "(a, b)\n",
        "use B\n",
        "(a, b)\n",
    ))
    .await;
    for (line, column, expected) in [
        (2, 0, "S"),
        (4, 0, "R"),
        (5, 0, "R"),
        (7, 0, "S"),
        (8, 0, "R"),
        (12, 1, "A"),
        (12, 4, "B"),
        (14, 1, "A"),
        (14, 4, "B"),
    ] {
        assert_eq!(
            hover_type_at(&mut session, line, column).await,
            expected,
            "line {line}, column {column}"
        );
    }
    session.shutdown().await;
}

/// Constructor calls retain their requested class through inherited metaclasses.
#[tokio::test]
async fn abbreviated_constructors_infer_the_constructed_type() {
    let source = concat!(
        "Markdown = new Type of SelfInitializingType;\n",
        "MarkdownSpan = new Type of BasicList;\n",
        "new MarkdownSpan from Thing := (t,x) -> {x};\n",
        "MarkdownText = new Markdown of MarkdownSpan;\n",
        "text = MarkdownText \"hello\";\n",
        "Wrapped = new WrapperType of BasicList;\n",
        "wrapped = Wrapped 1;\n",
        "Header = new HeaderType of BasicList;\n",
        "header = Header {1,2};\n",
        "sequence = Header (1,2);\n",
        "plain = new Type of BasicList;\n",
        "MarkdownBlock = new Type of BasicList;\n",
        "new MarkdownBlock from MarkdownSpan := (t,x) -> {x};\n",
        "c = MarkdownText [1];\n",
    );
    let mut session = DocumentSession::open(source).await;
    assert!(
        !session.diagnostic_codes().contains(&"T03"),
        "{:?}",
        session.diagnostics()
    );
    for (line, expected) in [
        (4, "MarkdownText"),
        (6, "Wrapped"),
        (8, "Header"),
        (9, "Header"),
        (13, "MarkdownText"),
    ] {
        assert_eq!(hover_type_at(&mut session, line, 0).await, expected);
    }
    session
        .set_inlay_hint_settings(json!({"showLiteral": true}))
        .await;
    let labels = inlay_labels_by_line(&mut session).await;
    assert!(
        labels
            .iter()
            .any(|(line, label)| *line == 2 && label.contains("MarkdownSpan")),
        "{labels:?}"
    );
    assert!(
        !labels
            .iter()
            .any(|(line, label)| *line == 2 && label.contains("List")),
        "{labels:?}"
    );
    session.shutdown().await;
}

/// Only pattern arguments receive regexp tokens; package-like method domains do not recolor strings.
#[tokio::test]
async fn string_tokens_distinguish_patterns_packages_and_ordinary_text() {
    let source = concat!(
        "toString \"_\"\n",
        "net \"__\"\n",
        "replace(\"a+\", \"replacement\", \"subject\")\n",
        "match(///b+///, \"target\")\n",
        "regex(\"c+\", \"text\")\n",
        "select(\"d+\", \"input\")\n",
        "separate(\"e+\", \"words\")\n",
        "separate \"lines\"\n",
        "needsPackage \"JSON\"\n",
        "f = (replace) -> replace(\"local\", 1)\n",
    );
    let mut session = DocumentSession::open(source).await;
    let tokens = semantic_tokens(&mut session).await;
    for needle in ["\"a+\"", "///b+///", "\"c+\"", "\"d+\"", "\"e+\""] {
        assert_eq!(
            token_at(&tokens, source, needle, 0).0,
            session.semantic_token_type("string"),
            "{needle}"
        );
    }
    for occurrence in 0..5 {
        assert_eq!(
            token_at(&tokens, source, "+", occurrence).0,
            session.semantic_token_type("regexp")
        );
    }
    for needle in [
        "\"_\"",
        "\"__\"",
        "\"replacement\"",
        "\"subject\"",
        "\"target\"",
        "\"lines\"",
        "\"local\"",
    ] {
        // Ordinary strings remain semantic tokens alongside syntax highlighting.
        let position = position(source, needle, 0);
        let token_type = tokens
            .iter()
            .find(|(line, character, _, _)| {
                *line == position["line"].as_u64().unwrap()
                    && *character == position["character"].as_u64().unwrap()
            })
            .map(|(_, _, token_type, _)| *token_type);
        assert_eq!(
            token_type,
            Some(session.semantic_token_type("string")),
            "{needle}: {token_type:?}"
        );
    }
    assert_eq!(
        token_at(&tokens, source, "\"JSON\"", 0).0,
        session.semantic_token_type("namespace")
    );
    session.shutdown().await;
}

/// Adjacent type labels collapse to the final label, independently of their types.
#[tokio::test]
async fn sequential_type_hints_keep_only_the_final_label() {
    let source = concat!(
        "MarkdownBlock = new Type of BasicList;\n",
        "MarkdownSpan = new Type of BasicList;\n",
        "new MarkdownBlock from MarkdownSpan := (t,x) -> {x};\n",
        "new MarkdownBlock from BasicList := (t,x) -> (toList x);\n",
        "new MarkdownBlock from Thing := (t,x) -> {x};\n",
    );
    let mut session = DocumentSession::open(source).await;
    let settings = |sequential| {
        json!({
            "argNames": {"enabled": false},
        "showRepeated": true,
            "types": {"after": {"return": true}},
            "hide": {"literal": false, "trivial": false, "sequential": sequential, "calls": []}
        })
    };
    session.set_inlay_hint_settings(settings(false)).await;
    let before = session.request("textDocument/inlayHint", json!({
        "textDocument": {"uri": session.uri()},
        "range": {"start": {"line": 0, "character": 0}, "end": {"line": 100, "character": 0}}
    })).await;
    session.set_inlay_hint_settings(settings(true)).await;
    let after = session.request("textDocument/inlayHint", json!({
        "textDocument": {"uri": session.uri()},
        "range": {"start": {"line": 0, "character": 0}, "end": {"line": 100, "character": 0}}
    })).await;
    for line in [2, 4] {
        let ending = source.lines().nth(line).unwrap().find(';').unwrap() as u64;
        let labels_at_end = |hints: &Value| {
            response_array(hints)
                .iter()
                .filter(|hint| {
                    hint["position"]["line"] == line as u64
                        && hint["position"]["character"] == ending
                })
                .map(|hint| hint["label"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };
        let complete = labels_at_end(&before);
        assert!(
            complete
                .iter()
                .any(|label| label.contains("FunctionClosure")),
            "{before}"
        );
        assert!(
            complete.iter().any(|label| label.contains("MarkdownBlock")),
            "{before}"
        );
        assert_eq!(
            labels_at_end(&after),
            vec![complete.last().unwrap().clone()]
        );
    }
    session.shutdown().await;
}

/// Literal filtering covers written values without classifying constructor calls as literals.
#[tokio::test]
async fn grouped_literal_filter_distinguishes_literals_from_constructor_calls() {
    let source = concat!(
        "ordinaryValue = \"a\";\n",
        "rawValue = ///b///;\n",
        "integerValue = 1;\n",
        "realValue = 1.2;\n",
        "booleanValue = true;\n",
        "nothingValue = null;\n",
        "listValue = {isPrime 7};\n",
        "arrayValue = [1];\n",
        "sequenceValue = (1,2);\n",
        "closureValue = x -> x;\n",
        "constructedValue = new String from 1;\n",
        "convertedValue = matrix {{1},{1}};\n",
    );
    let mut session = DocumentSession::open(source).await;
    session
        .set_inlay_hint_settings(json!({
            "everywhere": false,
            "argNames": {"enabled": false},
            "types": {"after": {"call": false, "endOfLine": false, "endOfCell": false,
                "assignment": true, "brackets": [], "return": false}},
            "hide": {"literal": true, "trivial": false, "types": [], "calls": [],
                "sequential": false, "operatorCalls": false}
        }))
        .await;
    let labels = inlay_labels_by_line(&mut session).await;
    assert!(!labels.is_empty(), "{labels:?}");
    assert!(labels.iter().all(|(line, _)| *line == 11), "{labels:?}");
    assert!(
        labels.iter().any(|(_, label)| label.contains("Matrix")),
        "{labels:?}"
    );
    session.shutdown().await;
}

/// The name limit applies separately to each parameter, preserving types and colons.
#[tokio::test]
async fn argument_name_truncation_preserves_domains_and_value_positions() {
    let source = concat!(
        "pairLabel = method();\n",
        "pairLabel(ZZ,String) := (longParameterName,anotherParameterName) -> longParameterName;\n",
        "pairLabel(1,\"x\")\n",
    );
    let mut session = DocumentSession::open(source).await;
    session
        .set_inlay_hint_settings(json!({
            "everywhere": false,
            "argNames": {"enabled": true, "maxLength": 4}, "argTypes": true,
            "maxLabelLength": 2,
            "types": {"after": {"call": false, "endOfLine": false, "endOfCell": false,
                "assignment": false, "brackets": [], "return": false}}
        }))
        .await;
    let hints = inlay_hints(&mut session).await;
    let arguments = hints
        .iter()
        .filter(|hint| hint["kind"] == 2)
        .collect::<Vec<_>>();
    assert_eq!(arguments.len(), 2, "{hints:?}");
    for (hint, column, label, full_name) in [
        (arguments[0], 10, "ZZ lon…:", "longParameterName"),
        (arguments[1], 12, "String ano…:", "anotherParameterName"),
    ] {
        assert_eq!(hint["position"], json!({"line": 2, "character": column}));
        assert_eq!(hint["label"], label);
        assert_eq!(hint["tooltip"], full_name);
    }
    session.shutdown().await;
}

/// Sequence parentheses and holders are distinct, and holders explicitly request hints.
#[tokio::test]
async fn delimiter_hints_distinguish_sequences_holders_and_collections() {
    let mut session = DocumentSession::open("(2,2)\n(1)\n((1,1))\n[1]\n{1}\n").await;
    let settings = |brackets: Vec<&str>, hide_literals| {
        json!({
            "everywhere": false, "argNames": {"enabled": false},
            "types": {"after": {"call": false, "endOfLine": false, "endOfCell": false,
                "assignment": false, "brackets": brackets, "return": false}},
            "hide": {"literal": hide_literals, "trivial": hide_literals, "sequential": false}
        })
    };
    session
        .set_inlay_hint_settings(settings(vec!["parentheses"], false))
        .await;
    let sequences = inlay_hints(&mut session).await;
    assert_eq!(sequences.len(), 2, "{sequences:?}");
    assert_eq!(sequences[0]["position"], json!({"line": 0, "character": 5}));
    assert_eq!(sequences[1]["position"], json!({"line": 2, "character": 6}));
    assert!(sequences.iter().all(|hint| hint["label"] == "Sequence"));
    session
        .set_inlay_hint_settings(settings(vec!["holder"], true))
        .await;
    let holders = inlay_hints(&mut session).await;
    assert_eq!(holders.len(), 2, "{holders:?}");
    assert_eq!(holders[0]["position"], json!({"line": 1, "character": 3}));
    assert_eq!(holders[0]["label"], "ZZ");
    assert_eq!(holders[1]["position"], json!({"line": 2, "character": 7}));
    assert_eq!(holders[1]["label"], "Sequence");
    session
        .set_inlay_hint_settings(settings(vec!["array", "list"], false))
        .await;
    let collections = inlay_hints(&mut session).await;
    assert_eq!(collections.len(), 2, "{collections:?}");
    assert_eq!(collections[0]["label"], "Array");
    assert_eq!(collections[1]["label"], "List");
    session.shutdown().await;
}

/// Operator-call filtering removes operand parameter labels while preserving type hints.
#[tokio::test]
async fn operator_call_filter_hides_parameter_labels_without_hiding_expression_types() {
    let source = concat!(
        "Token = new Type of BasicList;\n",
        "Token + Token := (leftValue,rightValue) -> leftValue;\n",
        "a = new Token from {};\n",
        "b = new Token from {};\n",
        "a + b\n",
    );
    let mut session = DocumentSession::open(source).await;
    let settings = |hidden| {
        json!({
            "argNames": {"enabled": true, "requireBracket": false},
            "hide": {"operatorCalls": hidden, "sequential": false, "literal": true, "trivial": false, "calls": []}
        })
    };
    session.set_inlay_hint_settings(settings(false)).await;
    let visible = inlay_hints(&mut session).await;
    let labels = visible
        .iter()
        .filter(|hint| hint["kind"] == 2)
        .collect::<Vec<_>>();
    assert_eq!(labels.len(), 2, "{visible:?}");
    assert_eq!(labels[0]["position"], json!({"line": 4, "character": 0}));
    assert_eq!(labels[0]["label"], "leftValue:");
    assert_eq!(labels[1]["position"], json!({"line": 4, "character": 4}));
    assert_eq!(labels[1]["label"], "rightValue:");
    session.set_inlay_hint_settings(settings(true)).await;
    let hidden = inlay_hints(&mut session).await;
    assert!(hidden.iter().all(|hint| hint["kind"] != 2), "{hidden:?}");
    let types = |hints: Vec<Value>| {
        hints
            .into_iter()
            .filter(|hint| hint["kind"] == 1)
            .collect::<Vec<_>>()
    };
    let expected = types(visible);
    assert!(!expected.is_empty());
    assert_eq!(types(hidden), expected);
    session.shutdown().await;
}

/// Explicit holder requests retain their location instead of moving to the assigned name.
#[tokio::test]
async fn explicit_holder_hint_takes_precedence_over_assignment_hint() {
    let source = "value = (isPrime 7)\n";
    let mut session = DocumentSession::open(source).await;
    session
        .set_inlay_hint_settings(json!({
            "everywhere": false, "argNames": {"enabled": false},
            "types": {"after": {"call": false, "endOfLine": true, "endOfCell": true,
                "assignment": true, "brackets": ["holder"], "return": true}},
            "hide": {"literal": true, "trivial": true, "sequential": true}
        }))
        .await;
    let hints = inlay_hints(&mut session).await;
    assert_eq!(hints.len(), 1, "{hints:?}");
    assert_eq!(hints[0]["position"], json!({"line": 0, "character": 19}));
    assert_eq!(hints[0]["label"], "Boolean");
    session.shutdown().await;
}

/// Three parameter inheritance tests suggest dispatch regardless of their placement.
#[tokio::test]
async fn repeated_instance_tests_suggest_method_dispatch() {
    let mut session = DocumentSession::open("").await;
    for (source, expected) in [
        ("f = x -> if instance(x, String) then x else if instance(x, ZZ) then toString x else if instance(x, List) then toString x else null\n", true),
        ("f = x -> if instance(x, String) then x else (if instance(x, ZZ) then toString x else null)\n", false),
        ("f = x -> if instance(x, String) then x else null\n", false),
        ("f = x -> if not instance(x, String) then error \"text required\"\n", false),
        ("f = (x, y) -> if instance(x, String) then x else if instance(y, ZZ) then y else null\n", false),
        ("f = x -> if instance(x, String) then x else if instance(x, String) then x else null\n", false),
        ("instance = (x, T) -> true\nf = x -> if instance(x, String) then x else if instance(x, ZZ) then x else null\n", false),
        ("f = x -> if instance(x, String) then error \"invalid\" else if instance(x, ZZ) then toString x else null\n", false),
        ("f = x -> if instance(x, String) then x else if instance(x, ZZ) then (error \"invalid\") else null\n", false),
        ("f = x -> if instance(x, String) then error \"invalid\" else if instance(x, ZZ) then toString x else if instance(x, List) then toString x else null\n", true),
        ("f = x -> (y := x#0; if instance(y, String) then y else if instance(y, ZZ) then toString y else null)\n", false),
        ("x = 3\nif instance(x, String) then x else if instance(x, ZZ) then toString x else null\n", false),
        ("f = x -> if instance(x#0, String) then x else if instance(x#0, ZZ) then x else null\n", false),
        ("leaf := x -> (drawing := node(class x, {}, if instance(x, String) then x else try toString x else typeText class x); if instance(x, Ring) or instance(x, RingFamily) then withMetadata(drawing, {\"tex\" => (try texMath x)}) else drawing)\n", true),
        ("f = x -> (instance(x, String); not instance(x, String); instance(x, String); instance(x, String))\n", true),
        ("f = x -> (if not instance(x, String) then error \"text\"; if instance(x, ZZ) then error \"integer\"; instance(x, List))\n", true),
        ("f = (x, T) -> (instance(x, T); instance(x, class T); instance(x, T))\n", true),
        ("f = x -> (((instance(x, String))); (instance(x, ZZ)))\n", false),
        ("f = x -> (((instance((x), String))); (instance(x, ZZ)); instance(x, List))\n", true),
        ("f = (x, y) -> (instance(x, String); instance(y, ZZ); instance(x, List); instance(y, Ring))\n", false),
        ("f = x -> (instance(x, String); instance(x, ZZ))\ng = x -> instance(x, List)\n", false),
        ("f = x -> (instance(x, String); g := x -> instance(x, ZZ); instance(x, List))\n", false),
        ("f = x -> (instance(x, String); g := y -> instance(x, ZZ); instance(x, List))\n", true),
        ("f = x -> (y := x; instance(y, String); instance(y, ZZ); instance(y, List))\n", false),
        ("x = 3\ninstance(x, String); instance(x, ZZ); instance(x, List)\n", false),
        ("f = x -> (instance(x#0, String); instance(x#0, ZZ); instance(x#0, List))\n", false),
        ("instance = (x, T) -> true\nf = x -> (instance(x, String); instance(x, ZZ); instance(x, List))\n", false),
    ] {
        replace_and_assert_diagnostic(&mut session, source, "E19", expected).await;
        if expected {
            let findings = session.diagnostics().iter().filter(|item| item["code"] == "E19").collect::<Vec<_>>();
            assert_eq!(findings.len(), 1, "one warning per parameter");
            assert_eq!(findings[0]["severity"], 2);
        }
    }
    session.shutdown().await;
}

/// Fixed-size list validation suggests named record fields for any subject.
#[tokio::test]
async fn fixed_list_shapes_suggest_hash_table_records() {
    let mut session = DocumentSession::open("").await;
    for (condition, expected) in [
        ("not instance(task, VisibleList) or #task != 2", true),
        ("instance(task, List) and #task == 3", true),
        ("#task != 4 or not instance(task, BasicList)", true),
        ("instance(task#0, List) and #(task#0) == 2", true),
        ("(instance(task, List)) and (2 == #task)", true),
        ("instance(task, List) and #task == 1", false),
        ("instance(task, List) and #task != 0", false),
        ("instance(task, List) and #task > 2", false),
        ("instance(task, List) and #task === 2", false),
        ("instance(task, List) and #other == 2", false),
        ("instance(task, HashTable) and #task == 2", false),
        ("instance(task, List) and #task == count", false),
        ("instance(task, List)", false),
        ("#task == 2", false),
    ] {
        let source = format!("task = {{1, 2}}\nif {condition} then null else null\n");
        replace_and_assert_diagnostic(&mut session, &source, "E20", expected).await;
    }
    let shadowed = "instance = (x, T) -> true\nif instance(task, List) and #task == 2 then null\n";
    replace_and_assert_diagnostic(&mut session, shadowed, "E20", false).await;
    session.shutdown().await;
}

/// Pattern tokens preserve literal delimiters and source-mapped escape spelling.
#[tokio::test]
async fn regex_tokens_split_text_syntax_and_escapes() {
    let source = concat!(
        r#"match(///a[b-d].*\d\.\x41///, "text")"#,
        "\n",
        r#"regex("a\\d\\.[x]", "text")"#,
        "\n",
        r#"match(///😀é[.*]///, "text")"#,
        "\n",
    );
    let mut session = DocumentSession::open(source).await;
    let response = session
        .request(
            "textDocument/semanticTokens/full",
            json!({"textDocument": {"uri": session.uri()}}),
        )
        .await;
    let data = response["data"].as_array().expect("semantic token data");
    let mut line = 0;
    let mut character = 0;
    let lines = source.lines().collect::<Vec<_>>();
    let mut patterns = [Vec::new(), Vec::new(), Vec::new()];
    for token in data.as_chunks::<5>().0 {
        let delta_line = token[0].as_u64().unwrap() as usize;
        line += delta_line;
        character =
            if delta_line == 0 { character } else { 0 } + token[1].as_u64().unwrap() as usize;
        let length = token[2].as_u64().unwrap() as usize;
        let pattern_start = 6;
        let pattern_end = lines[line]
            .split(',')
            .next()
            .unwrap()
            .encode_utf16()
            .count();
        if character >= pattern_start && character < pattern_end {
            let spelling = String::from_utf16(
                &lines[line]
                    .encode_utf16()
                    .skip(character)
                    .take(length)
                    .collect::<Vec<_>>(),
            )
            .unwrap();
            let kind = token[3].as_u64().unwrap();
            patterns[line].push((spelling, kind));
        }
    }
    let string = session.semantic_token_type("string");
    let regex = session.semantic_token_type("regexp");
    let escape = session.semantic_token_type("escapeSequence");
    assert_eq!(
        patterns[0],
        vec![
            ("///a".into(), string),
            ("[".into(), regex),
            ("b".into(), string),
            ("-".into(), regex),
            ("d".into(), string),
            ("].*".into(), regex),
            (r"\d\.\x41".into(), escape),
            ("///".into(), string)
        ]
    );
    assert_eq!(
        patterns[1],
        vec![
            ("\"a".into(), string),
            (r"\\d\\.".into(), escape),
            ("[".into(), regex),
            ("x".into(), string),
            ("]".into(), regex),
            ("\"".into(), string)
        ]
    );
    assert_eq!(
        patterns[2],
        vec![
            ("///😀é".into(), string),
            ("[".into(), regex),
            (".*".into(), string),
            ("]".into(), regex),
            ("///".into(), string)
        ]
    );
    session.shutdown().await;
}

/// Shared defaults require five methods and a strict three-quarter annotation majority.
#[tokio::test]
async fn dominant_method_codomains_suggest_a_typical_value() {
    let mut session = DocumentSession::open("").await;
    for (types, expected) in [
        (vec!["String"; 4], false),
        (vec!["String"; 5], true),
        (vec!["String", "String", "String", "String", "ZZ"], true),
        (vec!["String", "String", "String", "String", ""], true),
        (vec!["String", "String", "String", "ZZ", "ZZ"], false),
        (
            vec![
                "String", "String", "String", "String", "String", "String", "ZZ", "ZZ",
            ],
            false,
        ),
    ] {
        let mut source = String::from("renderLabel = method()\n");
        for (index, codomain) in types.iter().enumerate() {
            source.push_str(&format!("Domain{index} = new Type of List\n"));
            let annotation = if codomain.is_empty() {
                String::new()
            } else {
                format!("{codomain} => ")
            };
            source.push_str(&format!(
                "renderLabel Domain{index} := {annotation}x -> \"text\"\n"
            ));
        }
        session.replace(&source).await;
        session.save().await;
        assert_eq!(
            session.diagnostic_codes().contains(&"S07"),
            expected,
            "{source}\n{:?}",
            session.diagnostics()
        );
        if expected {
            let findings = session
                .diagnostics()
                .iter()
                .filter(|item| item["code"] == "S07")
                .collect::<Vec<_>>();
            assert_eq!(findings.len(), 1);
            assert_eq!(findings[0]["severity"], 4);
            assert_eq!(findings[0]["range"]["start"]["line"], 0);
            let uri = session.uri().to_string();
            let actions = session
                .request(
                    "textDocument/codeAction",
                    json!({
                        "textDocument": {"uri": uri},
                        "range": findings[0]["range"],
                        "context": {"diagnostics": [findings[0]]}
                    }),
                )
                .await;
            let insertion = json!({"line": 0, "character": "renderLabel = method(".len()});
            assert_eq!(
                response_array(&actions)[0]["edit"]["changes"][&uri][0],
                json!({
                    "range": {"start": insertion, "end": insertion},
                    "newText": "TypicalValue => String"
                })
            );
            let declared = source.replace("method()", "method(TypicalValue => String)");
            session.replace(&declared).await;
            session.save().await;
            assert!(!session.diagnostic_codes().contains(&"S07"));
        }
    }
    session.shutdown().await;
}

/// Loaded type bindings classify identically in source and documentation references.
#[tokio::test]
async fn loaded_types_keep_their_code_classification_in_documentation() {
    let source = r#"newPackage "DocTypes"
export {"Block", "Inline"}
load "related.m2"
Block
Inline
beginDocumentation()
doc ///
Key
  Block
Description
  Text
    See @TO Block@ and @TO Inline@.
///
"#;
    let mut session = DocumentSession::open_with_related(
        source,
        "Meta = new Type of SelfInitializingType\nBlock = new Type of BasicList\nInline = new Meta of Block\n",
    )
    .await;
    let tokens = semantic_tokens(&mut session).await;
    let expected = session.semantic_token_type("type");
    for (needle, occurrence) in [
        ("Block\n", 0),
        ("Inline\n", 0),
        ("Block\n", 1),
        ("Block@", 0),
        ("Inline@", 0),
    ] {
        assert_eq!(
            token_at(&tokens, source, needle, occurrence).0,
            expected,
            "{needle}"
        );
    }
    session.shutdown().await;
}

/// Constructor families have independent diagnostic codes and precedence-safe edits.
#[tokio::test]
async fn constructor_shorthand_has_one_rule_per_metaclass() {
    let source = concat!(
        "SelfNode = new SelfInitializingType of List\n",
        "HeaderNode = new HeaderType of List\n",
        "WrapperNode = new WrapperType of List\n",
        "new SelfNode from {1, 2}\n",
        "new HeaderNode from {1, 2}\n",
        "new WrapperNode from (1, 2)\n",
        "new WrapperNode from 1\n",
        "new HeaderNode from 1\n",
        "new List from {1, 2}\n",
        "new SelfNode from (1 + 2)\n",
        "new SelfNode -- preserve this explanation\nfrom {}\n",
    );
    let mut session = DocumentSession::open(source).await;
    for (code, lines) in [("S19", vec![3, 9]), ("S20", vec![4]), ("S21", vec![5])] {
        assert_eq!(
            session.diagnostic_lines(code),
            lines,
            "{:?}",
            session.diagnostics()
        );
    }
    for (line, code, expected) in [
        (3, "S19", "SelfNode {1, 2}"),
        (4, "S20", "HeaderNode {1, 2}"),
        (5, "S21", "WrapperNode (1, 2)"),
        (9, "S19", "SelfNode (1 + 2)"),
    ] {
        let actions = session.request("textDocument/codeAction", json!({
            "textDocument": {"uri": session.uri()},
            "range": {"start": {"line": line, "character": 0}, "end": {"line": line, "character": 30}},
            "context": {"diagnostics": session.diagnostics().iter().filter(|diagnostic| diagnostic["code"] == code && diagnostic["range"]["start"]["line"] == line).collect::<Vec<_>>()}
        })).await;
        assert!(actions.to_string().contains(expected), "{code}: {actions}");
    }
    session.shutdown().await;
}

#[tokio::test]
async fn quoted_names_are_symbols_whatever_they_are_bound_to() {
    for directive in ["", "-- m2-ls: primaryCode\n"] {
        let source = format!(
            "{directive}Superscript = new HeaderType of Expression\nSuperscript#operator = symbol ^\nb = symbol if\nqf = x -> (x + 1)\nc = symbol qf\nd = symbol Superscript\nsin = 3\ne = symbol sin\n"
        );
        let mut session = DocumentSession::open(&source).await;
        let tokens = semantic_tokens(&mut session).await;
        let symbol = session.semantic_token_type("enumMember");
        for (name, occurrence) in [
            ("^", 0),
            ("if", 0),
            ("qf", 1),
            ("Superscript", 2),
            ("sin", 1),
        ] {
            assert_eq!(
                token_at(&tokens, &source, name, occurrence).0,
                symbol,
                "{directive:?} {name}"
            );
        }
        session.shutdown().await;
    }
}

#[tokio::test]
async fn quoted_names_do_not_highlight_with_the_binding_they_spell() {
    let source = "x = 1\nx + x\ny = symbol x\nz = symbol x\n";
    let mut session = DocumentSession::open(source).await;
    let uri = session.uri().to_string();
    let highlight = |line: u64, character: u64| json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": character}});
    let binding = session
        .request("textDocument/documentHighlight", highlight(0, 0))
        .await;
    let lines = |highlights: &serde_json::Value| {
        highlights
            .as_array()
            .map(|all| {
                all.iter()
                    .map(|h| h["range"]["start"]["line"].as_u64().unwrap())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    assert_eq!(lines(&binding), vec![0, 1, 1], "{binding}");
    let quoted = session
        .request("textDocument/documentHighlight", highlight(2, 11))
        .await;
    assert_eq!(lines(&quoted), vec![2, 3], "{quoted}");
    session.shutdown().await;
}

#[tokio::test]
async fn documentation_links_highlight_each_part_of_their_tag() {
    let source = r#"newPackage "P"
export {"f"}
f = method()
f ZZ := x -> x
doc ///
Key
  ((symbol +, symbol =), ZZ, ZZ)
Description
  Text
    @TO2 {(f, ZZ), "zz alias"}@ @TO2 ([f, Limit], "opt alias")@ @TO "page title"@ @TO (symbol +, ZZ)@
///
"#;
    let mut session = DocumentSession::open(source).await;
    let tokens = semantic_tokens(&mut session).await;
    let symbol = session.semantic_token_type("enumMember");
    let property = session.semantic_token_type("property");
    let string = session.semantic_token_type("string");
    let url = session.semantic_token_modifier("url");
    // Quoted operator names are symbols, in the key and in a link to it.
    for occurrence in [0, 1] {
        assert_eq!(
            token_at(&tokens, source, "+", occurrence).0,
            symbol,
            "+ {occurrence}"
        );
    }
    assert_eq!(token_at(&tokens, source, "=", 2).0, symbol);
    // The option of a key inside a `TO2` list or sequence is an option.
    assert_eq!(token_at(&tokens, source, "Limit", 0).0, property);
    // The text a `TO2` shows, and a page named by a title, read as link text.
    for text in ["\"zz alias\"", "\"opt alias\"", "\"page title\""] {
        let (token_type, modifiers) = token_at(&tokens, source, text, 0);
        assert_eq!(token_type, string, "{text}");
        assert_ne!(modifiers & url, 0, "{text}");
    }
    session.shutdown().await;
}

#[tokio::test]
async fn optional_argument_names_in_documentation_are_properties() {
    let source = r#"newPackage "P"
export {"f", "Wide"}
f = method(Options => {Wide => 1})
f ZZ := o -> x -> x
doc ///
Key
  [f, Wide]
  [f, Unlisted]
Headline
  h
Inputs
  Wide => List
    as before
  Unlisted => String
///
"#;
    let mut session = DocumentSession::open(source).await;
    let tokens = semantic_tokens(&mut session).await;
    let property = session.semantic_token_type("property");
    for (name, occurrence) in [("Wide", 2), ("Unlisted", 0), ("Wide", 3), ("Unlisted", 1)] {
        assert_eq!(
            token_at(&tokens, source, name, occurrence).0,
            property,
            "{name} {occurrence}"
        );
    }
    session.shutdown().await;
}

#[tokio::test]
async fn option_keys_in_shown_documentation_code_are_properties() {
    let source = r#"newPackage "P"
export {"f"}
f = method(Options => {Gone => 1})
f ZZ := o -> x -> x
doc ///
Key
  f
Headline
  h
Description
  CannedExample
    i1 : f(1, Gone => {"a"})
    o1 = 2
  Example
    f(1, Gone => 3)
///
"#;
    let mut session = DocumentSession::open(source).await;
    let tokens = semantic_tokens(&mut session).await;
    let property = session.semantic_token_type("property");
    for occurrence in [1, 2] {
        assert_eq!(
            token_at(&tokens, source, "Gone", occurrence).0,
            property,
            "{occurrence}"
        );
    }
    session.shutdown().await;
}

#[tokio::test]
async fn unresolved_documentation_references_are_errors_in_any_file() {
    let source = "f = x -> x\ndoc ///\nKey\n  f\nSeeAlso\n  f\n  missingPage\n///\n";
    let session = DocumentSession::open(source).await;
    assert_eq!(session.diagnostic_lines("D05"), vec![6]);
    session.shutdown().await;
}

#[tokio::test]
async fn a_package_that_loads_files_still_defines_its_own_name_as_a_key() {
    let source = "newPackage \"P\"\nload \"./other.m2\"\nbeginDocumentation()\ndoc ///\nKey\n  P\nHeadline\n  the package\n///\n";
    let session = DocumentSession::open(source).await;
    assert!(session.diagnostic_lines("D05").is_empty());
    let mut session = session;
    let tokens = semantic_tokens(&mut session).await;
    let package = session.semantic_token_type("namespace");
    assert_eq!(token_at(&tokens, source, "P\nHeadline", 0).0, package);
    session.shutdown().await;
}

#[tokio::test]
async fn documentation_tags_carry_the_document_tag_modifier() {
    let source = r#"newPackage "P"
export {"f"}
f = method(Options => {Wide => 1})
f ZZ := o -> x -> x
doc ///
Key
  f
  (f, ZZ)
  [f, Wide]
Headline
  tagged
Description
  Text
    plain f then @TO2 {(f, ZZ), "alias"}@ and @TO "page title"@
///
"#;
    let mut session = DocumentSession::open(source).await;
    let tokens = semantic_tokens(&mut session).await;
    let tag = session.semantic_token_modifier("documentTag");
    for (needle, occurrence, expected) in [
        ("f\n  (f", 0, true),
        ("f, ZZ)\n", 0, true),
        ("Wide]", 0, true),
        ("(f, ZZ), \"alias", 0, true),
        ("ZZ), \"alias", 0, true),
        ("\"page title\"", 0, true),
        ("\"alias\"", 0, true),
        ("tagged", 0, false),
    ] {
        let (_, modifiers) = token_at(&tokens, source, needle, occurrence);
        assert_eq!(modifiers & tag != 0, expected, "{needle}");
    }
    session.shutdown().await;
}

#[tokio::test]
async fn documentation_links_to_own_exports_are_tags_without_protection() {
    let source = r#"newPackage "P"
export {"viewBook", "Serve"}
viewBook = method(Options => {Serve => false})
doc ///
Key
  viewBook
Description
  Text
    @TO viewBook@ and @TO "viewBook"@ and @TO "Core"@ and @TO "Unknownpkg"@ and @TO unknownThing@ and @TO2 {"Macaulay2Doc :: matrix(List)", "A link"}@
///
"#;
    let mut session = DocumentSession::open(source).await;
    let tokens = semantic_tokens(&mut session).await;
    let tag = session.semantic_token_modifier("documentTag");
    let readonly = session.semantic_token_modifier("readonly");
    for (needle, occurrence) in [
        ("viewBook\nDescription", 0),
        ("viewBook@ and", 0),
        ("\"viewBook\"@", 0),
        ("\"Core\"", 0),
        ("\"Unknownpkg\"", 0),
        ("unknownThing@", 0),
        ("\"Macaulay2Doc :: matrix(List)\"", 0),
        ("\"A link\"", 0),
    ] {
        let (_, modifiers) = token_at(&tokens, source, needle, occurrence);
        assert!(modifiers & tag != 0, "tag {needle}");
        assert_eq!(modifiers & readonly, 0, "readonly {needle}");
    }
    session.shutdown().await;
}

#[tokio::test]
async fn predicates_declare_boolean_methods() {
    let mut session = DocumentSession::open("x = 1\n").await;
    for (source, code, expected) in [
        ("isGood = method()\n", "S22", true),
        ("isGood = method(TypicalValue => ZZ)\n", "S22", true),
        ("isGood = method(TypicalValue => Boolean)\n", "S22", false),
        ("isolated = method()\n", "S22", false),
        ("isGood = n -> n > 0\n", "S23", true),
        ("isGood = method(TypicalValue => Boolean)\n", "S23", false),
        ("isolated = n -> n\n", "S23", false),
    ] {
        session.replace(source).await;
        session.save().await;
        assert_eq!(
            session.diagnostic_codes().contains(&code),
            expected,
            "{code} for:\n{source}\n{:?}",
            session.diagnostics()
        );
    }
    session.shutdown().await;
}

#[tokio::test]
async fn types_used_as_table_keys_are_properties() {
    let source = "Rule = new Type of HashTable\nrules = new MutableHashTable\nrules#Rule = 1\nx = rules#?ZZ\ny = rules#Rule\nn = Rule\n";
    let mut session = DocumentSession::open(source).await;
    let tokens = semantic_tokens(&mut session).await;
    let property = session.semantic_token_type("property");
    let type_token = session.semantic_token_type("type");
    for (needle, occurrence) in [("Rule", 1), ("ZZ", 0), ("Rule", 2)] {
        assert_eq!(
            token_at(&tokens, source, needle, occurrence).0,
            property,
            "{needle} {occurrence}"
        );
    }
    assert_eq!(token_at(&tokens, source, "Rule", 3).0, type_token);
    session.shutdown().await;
}

/// Repeated typical values are hints with an edit preserving the implementation.
#[tokio::test]
async fn redundant_method_codomains_offer_removal() {
    let mut session = DocumentSession::open("").await;
    for implementation in ["identity", "x -> x", "(x -> x)"] {
        let source = format!("specNet = method(Dispatch => Thing, TypicalValue => SpecNet)\nspecNet SpecNet := SpecNet => {implementation}\n");
        session.replace(&source).await;
        let diagnostic = session
            .diagnostics()
            .iter()
            .find(|diagnostic| diagnostic["code"] == "S27")
            .expect("repeated typical value should be a hint")
            .clone();
        assert_eq!(diagnostic["severity"], 4);
        let uri = session.uri().to_string();
        let response = session
            .request(
                "textDocument/codeAction",
                json!({
                    "textDocument": {"uri": uri},
                    "range": diagnostic["range"],
                    "context": {"diagnostics": [diagnostic]}
                }),
            )
            .await;
        let action = response_array(&response)
            .iter()
            .find(|action| action["title"] == "Remove redundant codomain annotation")
            .expect("redundant annotation should have a removal fix");
        let edit = &action["edit"]["changes"][&uri][0];
        assert_eq!(edit["newText"], "");
        assert_eq!(
            edit["range"],
            json!({
                "start": {"line": 1, "character": 19},
                "end": {"line": 1, "character": 30}
            })
        );
        session.replace(&source.replace("SpecNet => ", "")).await;
        assert!(!session.diagnostic_codes().contains(&"S27"));
    }
    for source in [
        "f = method(TypicalValue => List)\nf ZZ := Array => x -> [x]\n",
        "f = method()\nf ZZ := List => x -> {x}\n",
        "f = method(TypicalValue => List)\nf ZZ := x -> {x}\n",
        "f = method(TypicalValue => List)\nf ZZ := List => -- keep this comment\n x -> {x}\n",
    ] {
        replace_and_assert_diagnostic(&mut session, source, "S27", false).await;
    }
    session.shutdown().await;
}

/// A composition `f @@ g` returns what `f` does, so annotating that type is repeated.
#[tokio::test]
async fn composition_codomain_annotation_is_redundant() {
    let mut session = DocumentSession::open("").await;
    let prelude = "Rod = new Type of HashTable\nrodOutline = method()\nrodOutline Rod := Net => x -> net \"rod\"\n";
    for (installation, redundant) in [
        ("net Rod := Net => net @@ rodOutline", true),
        ("net Rod := net @@ rodOutline", false),
        ("net Rod := String => net @@ rodOutline", false),
    ] {
        let source = format!("{prelude}{installation}\n");
        replace_and_assert_diagnostic(&mut session, &source, "S27", redundant).await;
    }
    session.shutdown().await;
}

/// Every domain receives the redundant-annotation hint, and Fix All removes
/// all repeated codomains while preserving the installed function bodies.
#[tokio::test]
async fn redundant_method_codomains_are_fixed_across_all_domains() {
    let source = concat!(
        "specNet = method(Dispatch => Thing, TypicalValue => SpecNet)\n",
        "specNet Nothing := SpecNet => value -> word(\"null\", Nothing)\n",
        "specNet Boolean := SpecNet => value -> word(toString value, Boolean)\n",
        "specNet String := SpecNet => value -> word(value, String)\n",
        "specNet Package := SpecNet => value -> word(toString value, Package)\n",
    );
    let mut session = DocumentSession::open(source).await;
    assert_eq!(session.diagnostic_lines("S27"), vec![1, 2, 3, 4]);
    let uri = session.uri().to_string();
    let diagnostics = session.diagnostics().to_vec();
    let response = session
        .request(
            "textDocument/codeAction",
            json!({
                "textDocument": {"uri": uri},
                "range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 0}},
                "context": {"diagnostics": diagnostics}
            }),
        )
        .await;
    let action = response_array(&response)
        .iter()
        .find(|action| action["kind"] == "source.fixAll")
        .expect("file-wide fix should include every redundant codomain");
    let edits = action["edit"]["changes"][&uri].as_array().unwrap();
    assert_eq!(edits.len(), 4);
    let mut lines = source.lines().map(str::to_string).collect::<Vec<_>>();
    for edit in edits.iter().rev() {
        let range = &edit["range"];
        let line = range["start"]["line"].as_u64().unwrap() as usize;
        assert_eq!(range["end"]["line"], line);
        let start = range["start"]["character"].as_u64().unwrap() as usize;
        let end = range["end"]["character"].as_u64().unwrap() as usize;
        lines[line].replace_range(start..end, edit["newText"].as_str().unwrap());
    }
    let fixed = lines.join("\n") + "\n";
    assert_eq!(fixed, source.replace("SpecNet => ", ""));
    session.replace(&fixed).await;
    assert!(!session.diagnostic_codes().contains(&"S27"));
    session.shutdown().await;
}

/// Package preamble exporting the declarations of the documentation fixtures,
/// which follow it on [`DOCUMENTED_LINE`].
const EXPORTING_PACKAGE: &str = "newPackage \"DocFixture\"\nexport {\"f\", \"T\"}\n";

/// The line of the declaration following [`EXPORTING_PACKAGE`].
const DOCUMENTED_LINE: u32 = 2;

/// The documentation placeholder titles offered at the start of `line`.
async fn documentation_actions(session: &mut DocumentSession, line: u32) -> Vec<String> {
    let uri = session.uri().to_string();
    let actions = session.request("textDocument/codeAction", json!({
        "textDocument": {"uri": uri},
        "range": {"start": {"line": line, "character": 0}, "end": {"line": line, "character": 0}},
        "context": {"diagnostics": []}
    })).await;
    // The server answers `null` when it has no action at all.
    (actions.as_array().into_iter().flatten())
        .filter_map(|action| action["title"].as_str())
        .filter(|title| title.starts_with("Generate SimpleDoc documentation"))
        .map(str::to_string)
        .collect()
}

/// Documentation refactors preserve SimpleDoc's template and insert before each declaration.
#[tokio::test]
async fn simple_doc_placeholders_cover_declarations_and_options() {
    let exported = |declaration: &str| format!("{EXPORTING_PACKAGE}{declaration}");
    for (source, line, keys) in [
        (
            exported("T = new Type of Thing\n"),
            DOCUMENTED_LINE,
            vec!["T"],
        ),
        (exported("f = x -> x\n"), DOCUMENTED_LINE, vec!["f"]),
        (
            exported("f = method(Options => {Verbose => false})\n"),
            DOCUMENTED_LINE,
            vec!["f", "[f, Verbose]"],
        ),
        (
            exported("f = {Verbose => false} >> o -> x -> x\n"),
            DOCUMENTED_LINE,
            vec!["f", "[f, Verbose]"],
        ),
        (
            exported("f ZZ := ZZ => x -> x\n"),
            DOCUMENTED_LINE,
            vec!["(f, ZZ)"],
        ),
        (
            "newPackage \"DocFixture\"\n".to_string(),
            0,
            vec!["DocFixture"],
        ),
    ] {
        let mut session = DocumentSession::open(&source).await;
        let uri = session.uri().to_string();
        let actions = session.request("textDocument/codeAction", json!({
            "textDocument": {"uri": uri},
            "range": {"start": {"line": line, "character": 0}, "end": {"line": line, "character": 0}},
            "context": {"diagnostics": []}
        })).await;
        let is_method = source.contains("f = method");
        for key in keys {
            let title = format!("Generate SimpleDoc documentation for {key}");
            let action = response_array(&actions)
                .iter()
                .find(|action| action["title"] == title)
                .unwrap_or_else(|| panic!("missing {title}: {actions}"));
            let edit = &action["edit"]["changes"][&uri][0];
            let text = edit["newText"].as_str().unwrap();
            assert!(
                text.starts_with(&format!("doc ///\nNode\n  Key\n    {key}\n")),
                "{text}"
            );
            assert!(text.contains("Explain what this item does"));
            assert!(text.contains("  Caveat\n"));
            assert_eq!(text.contains("  Acknowledgement\n"), key == "DocFixture");
            assert_eq!(text.contains("  Subnodes\n"), key == "DocFixture");
            assert!(!text.contains("CannedExample"));
            assert!(!text.contains("ExampleFiles"));
            assert!(!text.contains("  SeeAlso\n"));
            let sections = text
                .lines()
                .filter(|line| line.starts_with("  ") && !line.starts_with("   "))
                .collect::<Vec<_>>();
            let mut expected = vec!["  Key", "  Headline"];
            let callable = key.starts_with('[') || key == "(f, ZZ)" || key == "f" && !is_method;
            if callable {
                expected.extend(["  Usage", "  Inputs"]);
                if !key.starts_with('[') {
                    expected.push("  Outputs");
                }
                expected.push("  Consequences");
            }
            expected.push("  Description");
            if key == "DocFixture" {
                expected.extend(["  Acknowledgement", "  Contributors", "  References"]);
            }
            expected.push("  Caveat");
            if key == "DocFixture" {
                expected.push("  Subnodes");
            }
            assert_eq!(sections, expected, "{key}: {text}");
            assert!(text.contains("    Example\n"));
            assert!(text.contains("    Text\n      Explain the example"));

            if key == "(f, ZZ)" {
                assert!(text.contains("  Usage\n    f(x)\n"), "{text}");
                assert!(text.contains("    x:ZZ\n"), "{text}");
                assert!(text.contains("    result:ZZ\n"), "{text}");
            }
            if key.starts_with('[') {
                assert!(!text.contains("  Outputs\n"));
            }
            if key == "T" || is_method && key == "f" {
                assert!(!text.contains("  Inputs\n"));
                assert!(!text.contains("  Outputs\n"));
            }
            assert!(
                !response_array(&actions).iter().any(|action| action["title"]
                    .as_str()
                    .is_some_and(|title| title.contains("minimal SimpleDoc")))
            );
            assert_eq!(
                edit["range"]["start"],
                json!({"line": line, "character": 0})
            );
            assert_eq!(edit["range"]["start"], edit["range"]["end"]);
        }
        session.shutdown().await;
    }
}

/// Documentation is offered only for what a package exports: a script, a
/// package's private globals, and a private method installed on an exported
/// type have no documentation reader, while `net` installed on it has.
#[tokio::test]
async fn simple_doc_placeholders_require_an_export() {
    for (source, line, expected) in [
        ("f = x -> x\n".to_string(), 0, vec![]),
        (
            format!("{EXPORTING_PACKAGE}g = x -> x\n"),
            DOCUMENTED_LINE,
            vec![],
        ),
        (
            format!("{EXPORTING_PACKAGE}T = new Type of List\ng = method()\ng T := x -> x\n"),
            DOCUMENTED_LINE + 2,
            vec![],
        ),
        (
            format!("{EXPORTING_PACKAGE}T = new Type of List\nnet T := x -> \"t\"\n"),
            DOCUMENTED_LINE + 1,
            vec!["Generate SimpleDoc documentation for (net, T)"],
        ),
    ] {
        let mut session = DocumentSession::open(&source).await;
        assert_eq!(
            documentation_actions(&mut session, line).await,
            expected,
            "{source}"
        );
        session.shutdown().await;
    }
}

/// A file a package loads is documented by the exports of the package's own
/// file.
#[tokio::test]
async fn simple_doc_placeholders_follow_the_loading_package_exports() {
    let package = concat!(
        "newPackage \"DocFixture\"\n",
        "export {\"linkText\"}\n",
        "load \"capability_spectrum.m2\"\n",
    );
    let mut session =
        DocumentSession::open_with_related("linkText = x -> x\ntargetName = x -> x\n", package)
            .await;
    assert_eq!(
        documentation_actions(&mut session, 0).await,
        ["Generate SimpleDoc documentation for linkText"]
    );
    assert!(documentation_actions(&mut session, 1).await.is_empty());
    session.shutdown().await;
}

/// Markup constructors do not become unresolved keys when the catalog lacks Text exports.
#[tokio::test]
async fn documentation_markup_constructors_are_not_undefined_keys() {
    let source = concat!(
        "f = x -> x\n",
        "doc ///\n",
        "Key\n  f\n",
        "Description\n  Text\n",
        "    @TO f@ @TOH f@ @TO2 {f, \"label\"}@\n",
        "    @TT \"code\"@ @BOLD \"bold\"@\n",
        "    @TO missingTarget@\n",
        "Subnodes\n  TO f\n",
        "///\n",
        "document {Key => f, PARA {TO f, TOH f, TO2(f, \"label\"), TT \"code\"}}\n",
    );
    let session = DocumentSession::open(source).await;
    let findings = session
        .diagnostics()
        .iter()
        .filter(|diagnostic| diagnostic["code"] == "D05")
        .collect::<Vec<_>>();
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert!(findings[0]["message"]
        .as_str()
        .unwrap()
        .contains("`missingTarget`"));
    session.shutdown().await;
}

/// Documentation examples remain navigable code without publishing their lint diagnostics.
#[tokio::test]
async fn documentation_examples_do_not_publish_diagnostics() {
    let source = concat!(
        "f = x -> x\n",
        "doc ///\nKey\n  f\nDescription\n  Example\n",
        "    exampleResult = unknownExampleName\n",
        "    if 1 then exampleResult else null\n",
        "///\n",
        "document {Key => f, EXAMPLE {\"hypertextResult = unknownHypertextName\"}}\n",
        "TEST ///\nZZ = 7\n///\n",
        "QQ = 7\n",
    );
    let mut session = DocumentSession::open(source).await;
    let messages = session
        .diagnostics()
        .iter()
        .filter_map(|diagnostic| diagnostic["message"].as_str())
        .collect::<Vec<_>>();
    for name in ["unknownExampleName", "unknownHypertextName"] {
        assert!(
            messages.iter().all(|message| !message.contains(name)),
            "{messages:?}"
        );
    }
    for name in ["`ZZ`", "`QQ`"] {
        assert!(
            messages.iter().any(|message| message.contains(name)),
            "{messages:?}"
        );
    }
    assert!(session.diagnostics().iter().all(|diagnostic| {
        let line = diagnostic["range"]["start"]["line"].as_u64().unwrap();
        !(6..=7).contains(&line)
    }));
    let tokens = semantic_tokens(&mut session).await;
    assert_eq!(
        token_at(&tokens, source, "exampleResult", 0).0,
        session.semantic_token_type("variable")
    );
    session.shutdown().await;
}

/// Documentation prose has its own type while embedded syntax retains complete code tokens.
#[tokio::test]
async fn documentation_prose_and_embedded_code_have_distinct_tokens() {
    let source = concat!(
        "f = x -> x\n",
        "doc ///\nKey\n  f\nUsage\n  f(x + spare, {1, 2})\n",
        "Inputs\n  x:ZZ\nOutputs\n  :ZZ\nDescription\n  Text\n    ordinary prose\n",
        "  Example\n    localValue = (\n      2 + 3\n    )\n    f(localValue, \"literal\")\n///\n",
    );
    let mut session = DocumentSession::open(source).await;
    let tokens = semantic_tokens(&mut session).await;
    let documentation = session.semantic_token_modifier("documentation");
    assert_eq!(
        token_at(&tokens, source, "    ordinary prose", 0),
        (session.semantic_token_type("string"), documentation)
    );
    assert_eq!(
        token_at(&tokens, source, "spare", 0).0,
        session.semantic_token_type("variable")
    );
    assert_eq!(
        token_at(&tokens, source, ":", 0).0,
        session.semantic_token_type("punctuation")
    );
    for (text, occurrence, kind) in [
        ("(", 0, "delimiter"),
        ("{", 0, "delimiter"),
        (",", 0, "punctuation"),
        ("+", 0, "operator"),
        ("(", 1, "delimiter"),
        (")", 1, "delimiter"),
        ("localValue", 0, "variable"),
        ("\"literal\"", 0, "string"),
    ] {
        let (ty, modifiers) = token_at(&tokens, source, text, occurrence);
        assert_eq!(ty, session.semantic_token_type(kind), "{text} {occurrence}");
        assert_ne!(
            modifiers & documentation,
            0,
            "code written in documentation is documentation: {text}"
        );
    }
    session.shutdown().await;
}

/// SimpleDoc sections fold independently, including nested sections and multiple nodes.
#[tokio::test]
async fn documentation_sections_have_nested_folding_ranges() {
    let source = concat!(
        "doc ///\n",
        "Node\n",
        "  Key\n    firstPage\n",
        "  Description\n",
        "    Text\n      First paragraph.\n      Second line.\n",
        "\n",
        "    Example\n      x = 1\n      x + 1\n",
        "  Caveat\n",
        "Node\n",
        "  Key\n    secondPage\n",
        "  Usage\n    f x\n",
        "///\n",
    );
    let mut session = DocumentSession::open(source).await;
    let response = session
        .request(
            "textDocument/foldingRange",
            json!({"textDocument": {"uri": session.uri()}}),
        )
        .await;
    let sections = response_array(&response)
        .iter()
        .filter(|range| range["kind"] == "region")
        .map(|range| {
            (
                range["startLine"].as_u64().unwrap(),
                range["endLine"].as_u64().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        sections,
        vec![
            (1, 12),
            (2, 3),
            (4, 11),
            (5, 7),
            (9, 11),
            (13, 17),
            (14, 15),
            (16, 17)
        ]
    );
    assert!(
        response_array(&response)
            .iter()
            .any(|range| range["startLine"] == 0 && range["endLine"] == 18),
        "the whole string still folds: {response}"
    );
    session.shutdown().await;
}

/// Overview title references span SimpleDoc and hypertext without treating link labels as keys.
#[tokio::test]
async fn quoted_documentation_titles_support_navigation_and_references() {
    let source = concat!(
        "doc ///\nKey\n  \"Guide to rings\"\n  \"Guide alias\"\nDescription\n  Text\n",
        "    @TO \"Guide to rings\"@ @TOH \"Guide to rings\"@ @TO2 {\"Guide to rings\", \"label\"}@\n",
        "SeeAlso\n  \"Guide to rings\"\nSubnodes\n  \"Guide to rings\"\n///\n",
    );
    let related = "document {Key => \"Other page\", TO \"Guide to rings\", TO2(\"Guide to rings\", \"label\"), SeeAlso => {\"Guide to rings\"}, TO2(\"Other page\", \"Guide to rings\")}\n";
    let mut session = DocumentSession::open_with_related(source, related).await;
    let uri = session.uri().to_string();
    for method in ["textDocument/definition", "textDocument/declaration"] {
        let response = session
            .request(
                method,
                document_position(&uri, position(source, "\"Guide to rings\"", 1)),
            )
            .await;
        let locations = response_locations(&response);
        assert_eq!(locations.len(), 1, "{response}");
        assert_eq!(locations[0]["uri"], uri);
        assert_eq!(
            locations[0]["range"]["start"],
            position(source, "\"Guide to rings\"", 0)
        );
    }
    for (include, count) in [(false, 8), (true, 9)] {
        let response = session.request("textDocument/references", json!({
            "textDocument": {"uri": uri}, "position": position(source, "\"Guide to rings\"", 1),
            "context": {"includeDeclaration": include}
        })).await;
        assert_eq!(response_array(&response).len(), count, "{response}");
    }
    let changed = source.replacen("\"Guide to rings\"", "\"Renamed guide\"", 1);
    session.replace(&changed).await;
    let response = session
        .request(
            "textDocument/definition",
            document_position(&uri, position(&changed, "\"Guide to rings\"", 0)),
        )
        .await;
    assert!(
        response.is_null(),
        "the old definition must leave the index: {response}"
    );
    session.shutdown().await;
}

/// Equal overview titles in different packages remain separate, with explicit qualification supported.
#[tokio::test]
async fn documentation_title_navigation_respects_package_qualification() {
    let source = "newPackage \"P\"\ndoc ///\nKey\n  \"Shared guide\"\nDescription\n  Text\n    @TO \"Shared guide\"@ @TO \"Q :: Shared guide\"@\n///\n";
    let related = "newPackage \"Q\"\ndoc ///\nKey\n  \"Shared guide\"\nDescription\n  Text\n    @TO \"Shared guide\"@\n///\n";
    let mut session = DocumentSession::open_with_related(source, related).await;
    let uri = session.uri().to_string();
    for (title, occurrence, own) in [
        ("\"Shared guide\"", 1, true),
        ("\"Q :: Shared guide\"", 0, false),
    ] {
        let response = session
            .request(
                "textDocument/definition",
                document_position(&uri, position(source, title, occurrence)),
            )
            .await;
        let locations = response_locations(&response);
        assert_eq!(locations.len(), 1, "{response}");
        assert_eq!(locations[0]["uri"] == uri, own, "{response}");
        let refs = session.request("textDocument/references", json!({"textDocument": {"uri": uri}, "position": position(source, title, occurrence), "context": {"includeDeclaration": false}})).await;
        assert_eq!(
            response_array(&refs).len(),
            if own { 1 } else { 2 },
            "{refs}"
        );
    }
    session.shutdown().await;
}

/// A single-word quoted title remains a page when no symbol supplies that name.
#[tokio::test]
async fn single_word_overview_titles_navigate_to_their_key() {
    let source =
        "doc ///\nKey\n  \"Introduction\"\nDescription\n  Text\n    @TO \"Introduction\"@\n///\n";
    let mut session = DocumentSession::open(source).await;
    let uri = session.uri().to_string();
    let response = session
        .request(
            "textDocument/definition",
            document_position(&uri, position(source, "\"Introduction\"", 1)),
        )
        .await;
    assert_eq!(
        response_locations(&response)[0]["range"]["start"],
        position(source, "\"Introduction\"", 0)
    );
    session.shutdown().await;
}

/// Retained semantic spans follow source relocation through shortening and UTF-8 edits.
#[tokio::test]
async fn semantic_tokens_survive_shortening_documents_with_retained_cells() {
    let mut session =
        DocumentSession::open("prefix = 12345\nretainedName = 1\nretainedName\n").await;
    for source in [
        "prefix = 1\nretainedName = 1\nretainedName\n",
        "-- λ\nprefix = 1\nretainedName = 1\nretainedName\n",
        "retainedName = 1\nretainedName\n",
        "retainedName = 1\nretainedName",
        "x\n",
    ] {
        session.replace(source).await;
        let tokens = semantic_tokens(&mut session).await;
        assert!(!tokens.is_empty(), "{source}");
        let symbol = if source == "x\n" { "x" } else { "retainedName" };
        assert_eq!(
            token_at(&tokens, source, symbol, 0).0,
            session.semantic_token_type("variable")
        );
    }
    session.shutdown().await;
}

/// Emoji identifiers use UTF-16 ranges while retaining their full UTF-8 spelling.
#[tokio::test]
async fn emoji_identifier_tokens_and_navigation_use_utf16_ranges() {
    let source = "😀😀=11\nanswer = 😀😀 + 1\n𝒜 = 😀😀\n";
    let mut session = DocumentSession::open(source).await;
    let uri = session.uri().to_string();
    let response = session
        .request(
            "textDocument/semanticTokens/full",
            json!({"textDocument": {"uri": uri}}),
        )
        .await;
    assert_eq!(response["data"][2], 4, "two emoji occupy four UTF-16 units");
    let definition = session
        .request(
            "textDocument/definition",
            document_position(&uri, json!({"line":1, "character":9})),
        )
        .await;
    assert_eq!(
        definition["range"],
        json!({"start":{"line":0,"character":0},"end":{"line":0,"character":4}})
    );
    let references = session.request("textDocument/references", json!({"textDocument": {"uri": uri}, "position": {"line":0,"character":2}, "context": {"includeDeclaration":true}})).await;
    assert_eq!(response_array(&references).len(), 3);
    for location in response_array(&references) {
        assert_eq!(
            location["range"]["end"]["character"].as_u64().unwrap()
                - location["range"]["start"]["character"].as_u64().unwrap(),
            4
        );
    }
    session.shutdown().await;
}

/// Stacked `disable-next-line` directives all silence the expression below
/// the stack, on every line it spans, and nothing after it.
#[tokio::test]
async fn stacked_next_line_directives_silence_the_expression_below() {
    let expression = "(if not (left == right)\n    then value\n    else null)\n";
    let mut session = DocumentSession::open(expression).await;
    let reported = |session: &DocumentSession| {
        (session.diagnostics().iter())
            .map(|diagnostic| {
                let line = diagnostic["range"]["start"]["line"].as_u64().unwrap();
                (diagnostic["code"].as_str().unwrap().to_string(), line)
            })
            .collect::<BTreeSet<_>>()
    };
    let unsilenced = reported(&session);
    let codes = unsilenced
        .iter()
        .map(|(code, _)| code)
        .collect::<BTreeSet<_>>();
    assert!(
        codes.len() > 1,
        "the fixture needs several rules: {unsilenced:?}"
    );
    let directives = (codes.iter())
        .map(|code| format!("-- m2-ls: disable-next-line {code}\n"))
        .collect::<String>();
    session
        .replace(&format!("{directives}{expression}{expression}"))
        .await;
    let shift = (codes.len() + expression.lines().count()) as u64;
    let shifted = (unsilenced.into_iter())
        .map(|(code, line)| (code, line + shift))
        .collect::<BTreeSet<_>>();
    assert_eq!(reported(&session), shifted);
    session.shutdown().await;
}
