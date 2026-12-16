//! Shared Macaulay2 language names, documentation rules, and installation layouts.

use std::ops::RangeInclusive;

/// Macaulay2 names and conventions used for parsing and source discovery.
///
/// Installation paths follow `Layout` in its startup code (`startup.m2.in`,
/// `system.m2`, `last.m2` and `Core.m2`), using configure's default directories.
pub struct Macaulay2Conventions;

impl Macaulay2Conventions {
    /// Noninteractive execution: retain ordinary initialization, stop on an
    /// error, and evaluate the source supplied after `-e`.
    pub const EXECUTION_ARGUMENTS: [&str; 5] =
        ["--silent", "--no-readline", "--no-prompts", "--stop", "-e"];

    /// Type named by a conventional constructor or conversion: `markdown`
    /// and `toMarkdown` both name `Markdown`. This recognizes spelling only;
    /// callers must resolve the type in the relevant scope.
    pub fn constructed_type_name(name: &str) -> Option<String> {
        if let Some(target) = name
            .strip_prefix("to")
            .filter(|rest| rest.starts_with(|first: char| first.is_ascii_uppercase()))
        {
            return Some(target.to_owned());
        }
        if !name.starts_with(|first: char| first.is_ascii_lowercase()) {
            return None;
        }
        let mut target = name.to_owned();
        target[..1].make_ascii_uppercase();
        Some(target)
    }

    /// Whether a string given as an `Inputs` or `Outputs` item names the
    /// item rather than describing it, as Core's `isVariable` decides: a word
    /// of letters, digits and primes, so `"x"` and `"f'"` name their items,
    /// or text holding something bracketed by [`Self::ITEM_NAME_BRACKETS`],
    /// so `"{v,w,...}"` and `"f(x)"` do too.
    pub fn is_item_name(text: &str) -> bool {
        let word = !text.is_empty()
            && text
                .chars()
                .all(|character| character.is_alphanumeric() || character == Self::ITEM_NAME_PRIME);
        word || Self::ITEM_NAME_BRACKETS.iter().any(|(open, close)| {
            text.lines().any(|line| {
                line.find(open).is_some_and(|start| {
                    line[start + open.len()..]
                        .rfind(close)
                        .is_some_and(|inside| inside > 0)
                })
            })
        })
    }

    /// Runtime operator name used to dispatch application by juxtaposition.
    pub const APPLICATION_OPERATOR: &str = "SPACE";

    /// The Core file installing, for every form of a flexible operator, the
    /// `Thing` methods that only raise "no method for binary operator +
    /// applied to objects": `Thing + Thing`, `- Thing`, `Thing SPACE Thing`.
    /// They are no methods but the error of their absence.
    pub const NO_METHOD_FALLBACK_SOURCE: &str = "Core/robust.m2";

    /// Quiet startup skips user initialization and prints the installation prefix.
    pub const INSTALLATION_QUERY_ARGUMENTS: [&str; 7] = [
        "-q",
        "--silent",
        "--no-readline",
        "--no-prompts",
        "--stop",
        "-e",
        "print prefixDirectory; exit 0",
    ];

    /// The package-import option of `newPackage`.
    pub const PACKAGE_IMPORTS_OPTION: &str = "PackageImports";

    /// The package-export option of `newPackage`.
    pub const PACKAGE_EXPORTS_OPTION: &str = "PackageExports";

    /// Functions whose first string argument identifies a package to import.
    pub const PACKAGE_IMPORT_FUNCTIONS: [&str; 4] =
        ["needsPackage", "loadPackage", "debug", "importFrom"];

    /// Runtime dictionary that binds names to package objects.
    pub const PACKAGE_DICTIONARY: &str = "PackageDictionary";

    /// Qualified-name prefix for package objects, independent of their class.
    pub const PACKAGE_NAMESPACE: &str = "Package";

    /// Package owning ordinary workspace globals.
    pub const USER_PACKAGE: &str = "User";

    /// Mutable runtime context selected by package entry and exit operations.
    pub const CURRENT_PACKAGE: &str = "currentPackage";

    /// Core calls whose first string argument identifies a package.
    pub const PACKAGE_NAME_FUNCTIONS: [&str; 10] = [
        "needsPackage",
        "loadPackage",
        "debug",
        "importFrom",
        "exportFrom",
        "newPackage",
        "endPackage",
        "installPackage",
        "uninstallPackage",
        "check",
    ];

    /// Core functions taking a regular expression as their first positional argument.
    pub const REGEXP_FUNCTIONS: [&str; 5] = ["match", "regex", "replace", "select", "separate"];

    /// Functions whose first string argument identifies a source file to run.
    pub const FILE_LOAD_FUNCTIONS: [&str; 3] = ["load", "needs", "input"];

    /// The function whose call runs a file every time, with the file's
    /// top-level code as if written in its place: what makes inlining it
    /// meaningful, unlike `needs` (once) or `input` (echoed).
    pub const LOAD_FUNCTION: &str = "load";

    /// Globals telling code which file it is read from, so their value
    /// changes when the code moves to another file.
    pub const FILE_CONTEXT_NAMES: [&str; 3] = [
        "currentFileName",
        "currentFileDirectory",
        "currentLineNumber",
    ];

    /// The character M2 allows to end an identifier with, any number of
    /// times: `x'` and `x''` are names, so a fresh name for a clashing `x`
    /// keeps its spelling recognizable.
    pub const PRIME: char = '\'';

    /// The first characters of a name `load` opens as a socket (`$`) or a
    /// pipe (`!`) instead of a file.
    pub const NON_FILE_NAME_PREFIXES: [char; 2] = ['$', '!'];

    /// The prefix of a file name `load` looks up in the home directory.
    pub const HOME_DIRECTORY_PREFIX: &str = "~/";

    /// The prefix of a file name relative to the directory of the loading
    /// file only.
    pub const CURRENT_DIRECTORY_PREFIX: &str = "./";

    /// Source-file extension, without the leading dot.
    pub const SOURCE_EXTENSION: &str = "m2";

    /// Environment variable for additional package source directories.
    pub const SOURCE_PATH_VARIABLE: &str = "M2_LSP_SOURCE_PATH";

    /// Core's list of packages loaded at startup.
    pub const PRELOADED_PACKAGES_KEY: &str = "preloaded packages";

    /// The function that creates a package and binds its global name.
    pub const PACKAGE_CONSTRUCTOR: &str = "newPackage";

    /// The headline length past which `document` warns that headlines must be
    /// shorter than 100 characters.
    pub const HEADLINE_WARNING_LENGTH: usize = 100;

    /// The headline length past which `document` rejects the headline.
    pub const HEADLINE_MAXIMUM_LENGTH: usize = 200;

    /// The characters besides letters and digits an identifier may continue
    /// with, the `ALNUMEXTRA` class of the interpreter's `ctype.d`: `x'`,
    /// `f''`, `a$b`.
    pub const IDENTIFIER_MARKS: [char; 2] = ['$', '\''];

    /// The non-ASCII characters the interpreter's `ismathoperator`
    /// (`ctype.d`) lexes as operator tokens of their own rather than letters:
    /// Latin-1 punctuation and symbols such as `§` and `·`, then `×` and `÷`,
    /// the arrows with the mathematical operators and technical symbols, the
    /// miscellaneous mathematical symbols with the supplemental arrows A, and
    /// the supplemental arrows B through the miscellaneous symbols and arrows.
    pub const MATH_OPERATOR_RANGES: [RangeInclusive<char>; 6] = [
        '\u{A0}'..='\u{BF}',
        '\u{D7}'..='\u{D7}',
        '\u{F7}'..='\u{F7}',
        '\u{2180}'..='\u{23FF}',
        '\u{27C0}'..='\u{27FF}',
        '\u{2900}'..='\u{2BFF}',
    ];

    /// Whether an identifier may start with `character`: an ASCII letter, or
    /// any other non-ASCII character that is no math operator, as `isalpha`
    /// classes every byte from 128 on as a letter: `x`, `α`.
    pub fn starts_identifier(character: char) -> bool {
        character.is_ascii_alphabetic()
            || !character.is_ascii()
                && !Self::MATH_OPERATOR_RANGES
                    .iter()
                    .any(|operators| operators.contains(&character))
    }

    /// Whether an identifier may continue with `character`: what may start
    /// one, a digit or a mark, as in `x2` and `x'`.
    pub fn continues_identifier(character: char) -> bool {
        Self::starts_identifier(character)
            || character.is_ascii_digit()
            || Self::IDENTIFIER_MARKS.contains(&character)
    }

    /// Whether `name` is one identifier: `x'`, `α2` and `a$b`, but not `2x`,
    /// `x_1`, whose `_` is an operator, or `x×y`.
    pub fn is_identifier(name: &str) -> bool {
        let mut characters = name.chars();
        characters.next().is_some_and(Self::starts_identifier)
            && characters.all(Self::continues_identifier)
    }

    /// The character besides letters and digits that a string naming an
    /// `Inputs` or `Outputs` item may hold: `"f'"`.
    pub const ITEM_NAME_PRIME: char = '\'';

    /// The brackets around nonempty text on one line that make an `Inputs`
    /// or `Outputs` string an item name, as the second pattern of Core's
    /// `isVariable` lists them: `"\"x\""`, `"(x)"`, `"[x]"`, `"{x}"`, `"<|x|>"`.
    pub const ITEM_NAME_BRACKETS: [(&str, &str); 5] = [
        ("\"", "\""),
        ("(", ")"),
        ("[", "]"),
        ("{", "}"),
        ("<|", "|>"),
    ];

    /// The function splitting a string into its lines, by which an `EXAMPLE`
    /// takes one input per line: `EXAMPLE lines ///…///`.
    pub const LINES: &str = "lines";

    /// The function after whose call a package's documentation starts: what
    /// follows it is skipped when the package loads without documentation.
    pub const BEGIN_DOCUMENTATION: &str = "beginDocumentation";

    /// The packages a `beginDocumentation()` call loads with `needsPackage`
    /// for the documentation after it: the hypertext of `Text` (`TO`, `PARA`,
    /// …) and the `doc` function of `SimpleDoc`.
    pub const DOCUMENTATION_PACKAGES: [&str; 2] = ["Text", "SimpleDoc"];

    /// What separates a package from the key in a documentation tag naming
    /// another package's page: `TO "Macaulay2Doc :: ideal"`.
    pub const DOCUMENT_TAG_PACKAGE_SEPARATOR: &str = "::";

    /// The package writing the documentation of [`Self::CORE`]: Core
    /// is loaded before any documentation can be, so its pages live in a
    /// package of their own.
    pub const CORE_DOCUMENTATION_PACKAGE: &str = "Macaulay2Doc";

    /// The package whose sources write the documentation of `package`: its
    /// own, but [`Self::CORE_DOCUMENTATION_PACKAGE`] for Core.
    pub fn documentation_package(package: &str) -> &str {
        if package == Self::CORE {
            Self::CORE_DOCUMENTATION_PACKAGE
        } else {
            package
        }
    }

    /// The language Markdown code blocks of Macaulay2 code are tagged with:
    /// the name of its tree-sitter grammar, by which editors highlight them.
    pub const MARKDOWN_CODE_LANGUAGE: &str = "macaulay2";

    /// The columns a tab advances SimpleDoc indentation to the next multiple
    /// of.
    pub const SIMPLE_DOC_TAB_WIDTH: usize = 8;

    /// The command Macaulay2 is run by.
    #[cfg(not(windows))]
    pub const EXECUTABLE: &str = "M2";
    #[cfg(windows)]
    pub const EXECUTABLE: &str = "M2.exe";

    /// `Layout#1#"bin"`, the executables relative to a prefix; under
    /// `Layout#2` the same directory sits in the machine directory.
    pub const BIN: &str = "bin";

    /// `Layout#1#"packages"`, the package sources relative to a prefix: each
    /// package's main file `PKG.m2`, beside the directory `PKG/` of its other
    /// files (`Layout#1#"package"`).
    pub const PKG: &str = "share/Macaulay2";

    /// `Layout#1#"packagelib"` without its package: the architecture-dependent
    /// package files, which with the package sources identify a layout.
    pub const PACKAGE_LIBRARIES: &str = "lib/Macaulay2";

    /// What `Layout#2` puts in place of `${prefix}`, holding the
    /// architecture-independent files; it puts the machine directory
    /// (`version#"machine"`) in place of `${exec_prefix}`.
    pub const ARCHITECTURE_INDEPENDENT: &str = "common";

    /// The prefix a build directory (`topBuilddir`) installs into.
    pub const BUILD_PREFIX: &str = "usr-dist";

    /// The file of a build directory whose first line names its source
    /// directory (`topSrcdir`), relative to the build directory.
    pub const SRC_DIR: &str = "srcdir";

    /// Core's files relative to a source or build directory.
    pub const CORE_SOURCES: &str = "Macaulay2/m2";

    /// The package sources relative to a source directory.
    pub const PACKAGES_DIR: &str = "Macaulay2/packages";

    /// The package made of Macaulay2's basic files, which loads from
    /// `corepath` rather than from `path`.
    pub const CORE: &str = "Core";

    /// `applicationDirectorySuffix`, the user's application directory relative
    /// to `HOME`.
    #[cfg(not(target_os = "macos"))]
    pub const APPLICATION_DIRECTORY_SUFFIX: &str = ".Macaulay2";
    #[cfg(target_os = "macos")]
    pub const APPLICATION_DIRECTORY_SUFFIX: &str = "Library/Application Support/Macaulay2";

    /// The application directory's source directory, first on `path`.
    pub const APPLICATION_CODE: &str = "code";

    /// The prefix inside the application directory that `installPackage`
    /// installs into; it always has `Layout#1`.
    pub const APPLICATION_PREFIX: &str = "local";

    /// The initialization file in the application directory.
    pub const INITIALIZATION_FILE: &str = "init.m2";
}
