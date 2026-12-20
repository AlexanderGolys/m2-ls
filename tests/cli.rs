//! Process-level contracts for the standalone tools.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "m2-cli-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        fs::write(path.join("M2LS.toml"), "").unwrap();
        Self(path)
    }

    fn run(&self, binary: &str, args: &[&str], stdin: &str) -> Output {
        let mut child = Command::new(binary)
            .env("M2_LS_USAGE_LOG", "off")
            .env("M2_LS_LOG", "off")
            .args(args)
            .current_dir(&self.0)
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env(
                "M2_LS_CATALOG",
                m2_ls::catalog::CatalogSource::current()
                    .and_then(|source| source.path())
                    .expect("test catalog must be available"),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

const FMT: &str = env!("CARGO_BIN_EXE_m2-fmt");
const LINT: &str = env!("CARGO_BIN_EXE_m2-lint");
const SERVER: &str = env!("CARGO_BIN_EXE_m2-ls");

/// The standalone linter shares package-wide coverage with the editor and counts
/// documentation in included files even without a local documentation section.
#[test]
fn lint_checks_exports_against_loaded_documentation() {
    let workspace = Workspace::new();
    fs::write(workspace.0.join("P.m2"), "newPackage \"P\"\nexport {\"covered\", \"missing\"}\ncovered = 1\nmissing = 2\nload \"docs.m2\"\nendPackage \"P\"\n").unwrap();
    fs::write(workspace.0.join("docs.m2"), "document {Key => covered}\n").unwrap();
    let output = workspace.run(LINT, &["--deny-warnings", "P.m2"], "");
    let text = String::from_utf8_lossy(&output.stdout);
    let findings = text
        .lines()
        .filter(|line| line.contains("D07"))
        .collect::<Vec<_>>();
    assert_eq!(findings.len(), 1, "{output:?}");
    assert!(findings[0].contains("`missing`"), "{output:?}");
    assert!(!output.status.success());
    fs::write(
        workspace.0.join("docs.m2"),
        "document {Key => covered}\nundocumented {missing}\n",
    )
    .unwrap();
    let output = workspace.run(LINT, &["P.m2"], "");
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains("D07"),
        "{output:?}"
    );
}

#[test]
fn server_can_prepare_a_catalog_without_starting_a_session() {
    let workspace = Workspace::new();
    let prepared = workspace.run(SERVER, &["--download-catalog"], "");
    assert!(prepared.status.success(), "{prepared:?}");
    let path = m2_ls::catalog::CatalogSource::current()
        .and_then(|source| source.path())
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&prepared.stdout).trim_end(),
        path.to_str().unwrap()
    );
    assert!(prepared.stderr.is_empty(), "{prepared:?}");

    let missing = workspace.0.join("missing-catalog.jsonl");
    for option in ["--help", "-h", "--version", "-V"] {
        let output = Command::new(SERVER)
            .arg(option)
            .env("M2_LS_CATALOG", &missing)
            .output()
            .unwrap();
        assert!(output.status.success(), "{option}: {output:?}");
        assert!(!output.stdout.is_empty());
    }
    let failed = Command::new(SERVER)
        .arg("--download-catalog")
        .env("M2_LS_CATALOG", &missing)
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(2));
    assert!(failed.stdout.is_empty());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("missing-catalog.jsonl"));
    let unknown = workspace.run(SERVER, &["--unknown"], "");
    assert_eq!(unknown.status.code(), Some(2));
}

#[test]
fn formatter_and_linter_remain_usable_without_a_catalog() {
    let workspace = Workspace::new();
    let source = workspace.0.join("file.m2");
    fs::write(&source, "x=1+2\n").unwrap();
    let missing = workspace.0.join("missing-catalog.jsonl");
    let formatted = Command::new(FMT)
        .env("M2_LS_USAGE_LOG", "off")
        .env("M2_LS_LOG", "off")
        .args(["--stdout", source.to_str().unwrap()])
        .env("M2_LS_CATALOG", &missing)
        .output()
        .unwrap();
    assert!(formatted.status.success(), "{formatted:?}");
    assert!(!formatted.stdout.is_empty());
    let linted = Command::new(LINT)
        .env("M2_LS_USAGE_LOG", "off")
        .env("M2_LS_LOG", "off")
        .arg(&source)
        .env("M2_LS_CATALOG", &missing)
        .output()
        .unwrap();
    assert_ne!(linted.status.code(), Some(2), "{linted:?}");
    assert!(String::from_utf8_lossy(&linted.stderr).contains("missing-catalog.jsonl"));
}

#[test]
fn formatter_check_write_and_stdin_agree() {
    let workspace = Workspace::new();
    let source = "x=1+2\n";
    fs::write(workspace.0.join("file.m2"), source).unwrap();
    let formatted = workspace.run(FMT, &["-"], source);
    assert!(formatted.status.success());
    assert_ne!(formatted.stdout, source.as_bytes());
    let check = workspace.run(FMT, &["--check", "file.m2"], "");
    assert_eq!(check.status.code(), Some(1));
    assert_eq!(
        fs::read_to_string(workspace.0.join("file.m2")).unwrap(),
        source
    );
    let stdout = workspace.run(FMT, &["--stdout", "file.m2"], "");
    assert_eq!(stdout.stdout, formatted.stdout);
    assert!(workspace.run(FMT, &["file.m2"], "").status.success());
    assert_eq!(
        fs::read(workspace.0.join("file.m2")).unwrap(),
        formatted.stdout
    );
    assert!(workspace
        .run(FMT, &["--check", "file.m2"], "")
        .status
        .success());
}

#[test]
fn tools_take_exactly_one_file() {
    let workspace = Workspace::new();
    fs::create_dir(workspace.0.join("nested")).unwrap();
    for name in ["a.m2", "b.m2", "nested/c.m2"] {
        fs::write(workspace.0.join(name), "x=1\n").unwrap();
    }
    for binary in [FMT, LINT] {
        for args in [
            vec![],
            vec!["a.m2", "b.m2"],
            vec!["nested"],
            vec!["-", "a.m2"],
        ] {
            let output = workspace.run(binary, &args, "");
            assert_eq!(output.status.code(), Some(2), "{binary} {args:?}");
        }
    }
    for name in ["a.m2", "b.m2", "nested/c.m2"] {
        assert_eq!(fs::read_to_string(workspace.0.join(name)).unwrap(), "x=1\n");
    }
    let lint = workspace.run(LINT, &["nested/c.m2"], "");
    assert!(lint.status.success(), "{lint:?}");
    let lint = workspace.run(
        LINT,
        &["--deny-warnings", "-"],
        "L = {10, 20}\nsecond = L.1\n",
    );
    assert!(
        String::from_utf8_lossy(&lint.stdout).starts_with("-:2:"),
        "{lint:?}"
    );
    fs::write(
        workspace.0.join("nested/c.m2"),
        "L = {10, 20}\nsecond = L.1\n",
    )
    .unwrap();
    let lint = workspace.run(LINT, &["nested/c.m2"], "");
    assert!(
        String::from_utf8_lossy(&lint.stdout).starts_with("nested/c.m2:2:"),
        "{lint:?}"
    );
}

#[test]
fn lint_reports_shared_diagnostics_and_respects_config() {
    let workspace = Workspace::new();
    let source = "if 1 then 2 else 3\n";
    let lint = workspace.run(LINT, &["--deny-warnings", "-"], source);
    assert_eq!(lint.status.code(), Some(1), "{lint:?}");
    let stdout = String::from_utf8(lint.stdout).unwrap();
    assert!(stdout.contains("-:1:"), "{stdout}");
    assert!(stdout.contains("warning[T"), "{stdout}");
    fs::write(
        workspace.0.join("settings.json"),
        r#"{"diagnostics":{"enabled":false}}"#,
    )
    .unwrap();
    let filtered = workspace.run(LINT, &["--config", "settings.json", "-"], source);
    assert!(filtered.status.success(), "{filtered:?}");
    assert!(filtered.stdout.is_empty());
    assert!(workspace.run(LINT, &["-"], "1 + 2\n").status.success());
    assert_eq!(
        workspace.run(LINT, &["-"], "x = (1 + ]\n").status.code(),
        Some(1)
    );
}

#[test]
fn usage_and_io_errors_have_distinct_exit_status() {
    let workspace = Workspace::new();
    for args in [
        vec!["--unknown"],
        vec!["missing.m2"],
        vec!["-", "file.m2"],
        vec!["--config"],
    ] {
        assert_eq!(workspace.run(FMT, &args, "").status.code(), Some(2));
    }
    fs::write(
        workspace.0.join("settings.json"),
        r#"{"formatting":{"indent":"bad"}}"#,
    )
    .unwrap();
    assert_eq!(
        workspace
            .run(FMT, &["--config", "settings.json", "-"], "")
            .status
            .code(),
        Some(2)
    );
    fs::write(
        workspace.0.join("settings.json"),
        r#"{"inlayHints":{"calls":"every"}}"#,
    )
    .unwrap();
    let deprecated = workspace.run(LINT, &["--config", "settings.json", "-"], "1 + 2\n");
    assert!(deprecated.status.success(), "{deprecated:?}");
    assert!(
        String::from_utf8_lossy(&deprecated.stderr).contains("deprecated, read as"),
        "{deprecated:?}"
    );
    assert!(workspace.run(FMT, &["--help"], "").status.success());
    assert!(workspace.run(LINT, &["--version"], "").status.success());
}

#[test]
fn lint_warning_policy_and_formatter_configuration() {
    let workspace = Workspace::new();
    let warning_source = "L = {10, 20}\nsecond = L.1\n";
    let warning = workspace.run(LINT, &["-"], warning_source);
    assert!(warning.status.success(), "{warning:?}");
    assert!(String::from_utf8_lossy(&warning.stdout).contains("warning[X03]"));
    assert_eq!(
        workspace
            .run(LINT, &["--deny-warnings", "-"], warning_source)
            .status
            .code(),
        Some(1)
    );
    fs::write(
        workspace.0.join("settings.json"),
        r#"{"diagnostics":{"disabled":["X03"]},"formatting":{"indent":2}}"#,
    )
    .unwrap();
    assert!(workspace
        .run(
            LINT,
            &["--deny-warnings", "--config", "settings.json", "-"],
            warning_source
        )
        .status
        .success());
    let formatted = workspace.run(
        FMT,
        &["--config", "settings.json", "-"],
        "f = x -> (\nx+1\n)\n",
    );
    assert!(formatted.status.success());
    assert!(
        String::from_utf8_lossy(&formatted.stdout).contains("\n  x + 1\n"),
        "{formatted:?}"
    );
}

#[test]
fn formatter_leaves_invalid_source_untouched() {
    let workspace = Workspace::new();
    let invalid = "x = (1 + ]\n";
    fs::write(workspace.0.join("a.m2"), invalid).unwrap();
    assert_eq!(workspace.run(FMT, &["a.m2"], "").status.code(), Some(2));
    assert_eq!(
        fs::read_to_string(workspace.0.join("a.m2")).unwrap(),
        invalid
    );
}

/// The grouped TOML configuration is accepted by both standalone tools.
#[test]
fn grouped_toml_configuration_controls_formatting_and_diagnostic_emission() {
    let workspace = Workspace::new();
    fs::write(
        workspace.0.join("settings.toml"),
        include_str!("../src/settings/defaults.toml"),
    )
    .unwrap();
    let formatted = workspace.run(
        FMT,
        &["--config", "settings.toml", "-"],
        "f = x -> (\nx+1\n)\n",
    );
    assert!(formatted.status.success(), "{formatted:?}");
    assert!(
        String::from_utf8_lossy(&formatted.stdout).contains("\n     x + 1"),
        "{formatted:?}"
    );
    fs::write(
        workspace.0.join("settings.toml"),
        "[diagnostics.emitAs]\nerror = [\"unused-binding\"]\n[initialization]\nfiles = []\n",
    )
    .unwrap();
    let linted = workspace.run(
        LINT,
        &["--config", "settings.toml", "-"],
        "f = () -> (unused := 1; 2)\n",
    );
    assert_eq!(linted.status.code(), Some(1), "{linted:?}");
    assert!(
        String::from_utf8_lossy(&linted.stdout).contains("error["),
        "{linted:?}"
    );
    fs::write(workspace.0.join("settings.toml"), "[diagnostics.emitAs]\nfixActionOnly = [\"unused-binding\"]\n[initialization]\nfiles = []\n").unwrap();
    let hidden = workspace.run(
        LINT,
        &["--config", "settings.toml", "-"],
        "f = () -> (unused := 1; 2)\n",
    );
    assert!(hidden.status.success(), "{hidden:?}");
    assert!(
        !String::from_utf8_lossy(&hidden.stdout).contains("unused-binding"),
        "{hidden:?}"
    );
}

/// The nearest project settings and explicit options form overlays; a file
/// under the home directory is not configuration.
#[test]
fn automatic_configuration_respects_overlay_precedence() {
    let workspace = Workspace::new();
    let disabled = "[diagnostics]\nenabled = false\n";
    let source = "x = new Missing\n";
    let reports = |output: &Output| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("E33"),
            "{output:?}"
        );
    };
    fs::create_dir(workspace.0.join(".m2-ls")).unwrap();
    fs::write(workspace.0.join(".m2-ls/M2LS.toml"), disabled).unwrap();
    reports(&workspace.run(LINT, &["-"], source));
    fs::write(workspace.0.join("M2LS.toml"), disabled).unwrap();
    let local = workspace.run(LINT, &["-"], source);
    assert!(local.status.success(), "{local:?}");
    assert!(local.stdout.is_empty());
    fs::write(
        workspace.0.join("explicit.toml"),
        "[diagnostics]\nenabled = true\n",
    )
    .unwrap();
    reports(&workspace.run(LINT, &["--config", "explicit.toml", "-"], source));
    fs::write(workspace.0.join("M2LS.toml"), "not valid [toml").unwrap();
    let invalid = workspace.run(LINT, &["-"], source);
    assert_eq!(invalid.status.code(), Some(2), "{invalid:?}");
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("M2LS.toml"));
}

/// Each formatting rule through `m2-fmt --config`: the settings, the source,
/// and the Core-library layout it becomes. Every result is a fixpoint.
#[test]
fn formatter_follows_the_core_layout_rules() {
    let workspace = Workspace::new();
    let cases: &[(&str, &str, &str, &str)] = &[
        (
            "brackets indent by 5, written with a tab from 8 columns",
            "",
            "f = x -> (\nif x then (\ny)\nelse x)\n",
            "f = x -> (\n     if x then (\n\t  y)\n     else x)\n",
        ),
        (
            "the configured width holds whatever the file does",
            "[formatting.indent]\nwidth = 4\n",
            "f = x -> (\n  a;\n  g(y -> (\n        b))\n     )\n",
            "f = x -> (\n    a;\n    g(y -> (\n\t    b))\n    )\n",
        ),
        (
            "a width of one tab writes one tab per open bracket",
            "[formatting.indent]\nwidth = 8\n",
            "f = x -> (\na;\ng(y -> (\nb)))\n",
            "f = x -> (\n\ta;\n\tg(y -> (\n\t\t\tb)))\n",
        ),
        (
            "opener closers dedent to the opening line",
            "[formatting.indent]\nclosers = \"opener\"\nwhitespace = \"spaces\"\n",
            "f = x -> (\n     y\n     )\n",
            "f = x -> (\n     y\n)\n",
        ),
        (
            "commas and arithmetic are spaced, lambda parameters and indices tight",
            "",
            "f(a,b)\nk = (x, y) -> x\na+b\nx#(i + 1)\n",
            "f(a, b)\nk = (x,y) -> x\na + b\nx#(i+1)\n",
        ),
        (
            "padding that aligns with a neighbour stays",
            "",
            "isDocumentableThing    String := a\nisDocumentableThing  Sequence := key -> false\nx   = 1\n",
            "isDocumentableThing    String := a\nisDocumentableThing  Sequence := key -> false\nx = 1\n",
        ),
        (
            "rules widen to the banner, blank lines collapse, comments sit one space off",
            "",
            concat!(
                "------------------------------------------------------------------------\n",
                "x = 1    -- note\n\n\n\ny = {\n\n  1}\n"
            ),
            concat!(
                "-----------------------------------------------------------------------------\n",
                "x = 1 -- note\n\ny = {\n     1}\n"
            ),
        ),
        (
            "closing up never fuses tokens",
            "",
            "f = mats#0 .?RingMap\ng = - -x\n",
            "f = mats#0 .?RingMap\ng = - -x\n",
        ),
        (
            "normalize lays out bodies, statements, lists and conditionals",
            "[formatting.lines]\nbreaks = \"normalize\"\n",
            concat!(
                "f = x -> ( a := 1; b := 2; a + b)\ng = x -> ( x + 1)\n",
                "h = {\n  a => 1,\n  b => 2}\nm = x -> (\n  if x\n  then y\n  else z)\n"
            ),
            concat!(
                "f = x -> (\n     a := 1;\n     b := 2;\n     a + b)\ng = x -> (x + 1)\n",
                "h = {\n     a => 1,\n     b => 2\n     }\nm = x -> (\n     if x then y else z)\n"
            ),
        ),
        (
            "wrapping breaks after an opener, then after the outermost commas",
            "[formatting.lines]\nbreaks = \"wrap\"\nsoftWidth = 40\n",
            "result = someFunction(firstArgument, secondArgument, thirdArgument)\n",
            "result = someFunction(\n     firstArgument, secondArgument,\n     thirdArgument)\n",
        ),
        (
            "the experimental profile indents by 4 with spaces and spaces arithmetic",
            "[formatting]\nprofile = \"experimental\"\n",
            "f = x -> (\nif x then (\ny)\nelse x+1)\n",
            "f = x -> (\n    if x then (\n        y)\n    else x + 1)\n",
        ),
        (
            "splitLists puts every element of a broken list on its own line",
            "[formatting]\nprofile = \"experimental\"\n[formatting.lines]\nbreaks = \"normalize\"\n",
            "L = {a, b,\nc}\nM = {1, 2}\n",
            "L = {\n    a,\n    b,\n    c\n    }\nM = {1, 2}\n",
        ),
    ];
    for (rule, settings, source, expected) in cases {
        fs::write(workspace.0.join("settings.toml"), settings).unwrap();
        let format = |text: &str| {
            let output = workspace.run(FMT, &["--config", "settings.toml", "-"], text);
            assert!(output.status.success(), "{rule}: {output:?}");
            String::from_utf8(output.stdout).unwrap()
        };
        let formatted = format(source);
        assert_eq!(formatted, *expected, "{rule}");
        assert_eq!(format(&formatted), formatted, "{rule}: not a fixpoint");
    }
}
