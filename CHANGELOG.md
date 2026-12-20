# Changelog

## 2.14.1 - 2026-12-20

- S23 `predicate-function-closure` is removed: a predicate such as `isGood`
  defined as a function closure is no longer reported.

- `S27 redundant-method-codomain` also flags an annotation repeating what an
  installed composition `f @@ g` returns as `f` does, as `Net` in
  `net Rod := Net => net @@ rodOutline`, and offers to remove it.

- `S27 redundant-method-codomain` sees the `TypicalValue` of a method a
  loader declares: in a package fragment, `rod QQ := Rod => …` is flagged
  when the package file declared `rod = method(TypicalValue => Rod)`.
  Before, only a declaration in the same file counted.

- `S38 forwarding-lambda` (hint) flags a lambda passing its sole parameter
  straight to a lowercase function already bound where it is written, as
  `toString Rod := rod' -> toJSON rod'`, and offers to replace it with the
  function itself.

- A chained installation `f A := f B := C => x -> …` shares its one
  annotation across every link: T03 no longer asks the outer links to
  annotate again, and codomain checks run once, on the last link.

- The subscript `_` no longer carries the `memberAccess` semantic-token
  modifier: it is an ordinary installable operator, and the `0` of `L_0`
  stays a number. `.` and binary `#` keep the modifier; a ring generator
  selected by `R_0` keeps its algebraic variable token.

## 2.14.0 - 2026-12-20

- `formatting.layout.splitLists` (boolean, default `false`, `true` in the
  `experimental` profile): once any element of a `{…}` list starts a line of
  its own, every element does, one per line. Read under
  `lines.breaks = "normalize"`.

- `E40 method-positional-argument` (error) flags a `method(...)` call given
  an argument that is no option, as in `method(Dispatch => Thing, a)`:
  `method` takes options only, and Macaulay2 refuses the call with
  "expected only optional arguments".

- A type error caused by a name with no binding that catalog packages
  export, such as `G = graph({{1, 2}})` without Graphs loaded, names those
  packages, the widely used ones first: `T05` and `E33` say "import it from
  `Graphs`, `EdgeIdeals` or `Cremona`", and offer importing each as a quick
  fix. A script gains a `needsPackage "Graphs"` line after its imports; a
  package section adds `"Graphs"` to the `PackageImports` of its
  `newPackage` call.

- Four checks on the names `export` and `exportMutable` make public.
  `E37 export-shadows-prelude` (error) flags a name a preloaded package
  exports, such as `ideal`: the export replaces Core's `ideal` in every
  session loading the package. `E38 export-shadows-package` (warning) flags
  a name a widely used package exports, such as Graphs' `graph`.
  `E39 single-letter-export-refused` (error) flags `export {"x"}`, which
  Macaulay2 refuses, and `S37 single-letter-export` (warning) the single
  letters it lets through, such as the synonym `"t" => "temperature"`. A
  package is never checked against its own catalog entry.

## 2.13.0 - 2026-12-17

- A type made by `new T from x` without `of`, such as
  `Rod = new Enum from {...}`, is no longer taken for a child of `T`: its
  parent is `Nothing`, or whatever a `new T from` method chooses. Before,
  every value of `Rod` was presented as a type, and a lowercase name bound
  to one, `mapsTo := atom(...)`, drew the S08 type-naming hint.

- The formatter hangs a statement continued on the next line one width, as
  the body after a line-ending `->` or the branch after `then`, and the
  next statement drops back. Brackets opened on a hanging line nest from
  it; clause keywords, an `else` ladder and chained assignments stay lined
  up with their construct. Before, only brackets indented.

- Hover shows everything known about the hovered object: tags saying what
  it is (`protected · ring · type`, `method function · global`), then one
  line per known fact — class or the range of classes it may have, the
  parent chain of a type, package, aliases, exports, source file, the value
  the program determines, the ring an element lives in, the object an alias
  names, typical value, arity, `Dispatch`, how options reach the methods,
  the options with the types or values each accepts, operator forms, and the
  functions a symbol is an option or option value of — then every method.
  Hover no longer calls names "user-defined"; a name the file binds says
  whether it is `local` or `global`.

- `importFrom` and `exportFrom` bind the names they import, as
  `importFrom_Core {"lprec"}` binds `lprec`, in all their forms:
  `importFrom_P names`, `importFrom(P, names)`, with `P` a package or its
  name string and `names` one string or a list. An imported name is no
  longer reported as an unbound symbol, and definition on it or on its
  string jumps to where the package's sources define it, also for symbols
  the package does not export.

- `S36 prefer-import-from` flags a statement binding a package's
  unexported symbol's value to its own name,
  `precedence := value Core#"private dictionary"#"precedence"`, and fixes
  it to `importFrom_Core {"precedence"}`. Only a top-level statement is
  flagged: an import inside a function body comes after the body's names
  are resolved.

- Library tables — dictionaries, hash tables such as `typicalValues`, and
  the lists Core keeps as its state, such as `loadedPackages` — are
  highlighted as the variables they are, no longer as `struct`.

- Documentation links navigate to the page they link to whatever their tag:
  a method `TO (f, ZZ)`, an optional argument `TO [f, Limit]` or a page
  title, in SimpleDoc or hypertext. Definition jumps to the page's `Key`,
  in the workspace or else in the installed sources of the library package
  documenting it; references on a key or a link list every link to the same
  page. Before, only quoted page titles navigated. `TO (f, ZZ)` and
  `TOH (f, ZZ)` are read as links to the method's page, no longer as links
  to `f` showing `ZZ`.

- Typing analyzes only the edited buffer. Other files, open or closed, see
  an edit once it is saved; until then the buffer is analyzed against the
  workspace as it was last linked. An edit that changes what the buffer
  itself loads, or which init file it starts with, still links that buffer
  right away. Before, every keystroke re-analyzed every indexed file of the
  repository, which took seconds per edit and queued up while typing.
  Source objects keep their identity across edits: a definition is named
  by its file, scope, name and assignment, no longer by the analysis run.

- Typing analyzes again only the edited statement and the statements after
  it; the analysis of the statements above is kept, since top-level code
  runs in order and they read the same text. Their function bodies, which
  may read a global the edit assigns, and the whole-document checks catch
  up on save, when the buffer is analyzed whole. An edit at the end of a
  file whose method calls take seconds to resolve no longer waits for the
  rest of the file.

- Saving, opening or closing a file analyzes again only the files linked
  with it by loads, package imports and init files, and of those only the
  ones whose imported definitions changed. `m2-lint` likewise analyzes only
  the linted file's linked files, no longer the whole repository.

- The server keeps the order the client sent its messages in: a request is
  answered after the notifications sent before it took effect, so results
  never reflect an older state than the client's. Edits the client already
  followed with another one, before any request could read them, are applied
  but not analyzed, and analysis runs off the message loop, so cancellations
  and other requests are read while a buffer is analyzed.

- Divergence is checked. An expression that always leaves, by `return`,
  `break`, `continue`, `throw`, a call of `error` or `exit`, or a loop
  without end, now reports what it keeps from running: E34
  `unreachable-code` fades the statements after it, as `print n` in
  `(return n; print n)`; E35 `abandoned-operation` marks the operation
  waiting for its value, as `total := return n` or
  `message = (false, error "…")`; E36 `loop-never-repeats` marks a loop
  whose body always leaves on its first iteration, as
  `for x in L do return x`. Conditional exits, `try` fallbacks, the right
  side of `and`, `or` and `??`, and loops holding a `break` are left alone.

- S02 `unused-binding` no longer documents an exemption for names starting
  with `_`: Macaulay2 has no such names.

- S35 `prefer-first` suggests `first L` for `L#0`. The index stays where
  the same statement reads further elements of the subject, as in
  `(a, b, c) = (y#0, y#1, y#2)`, where an assignment writes to it, and
  where the subject is a hash table, whose `h#0` looks up the key `0`.
  S28 and S12 take the first element too: `arr -> foo arr#0` is
  `foo @@ first`, `apply(L, x -> f x#0)` is `L / f @@ first`.

- Rewrites parenthesize their replacement only where the surrounding
  operator would take an operand from it, by the parser's precedences:
  `a + L#0` becomes `a + first L` and `L#0^2` `(first L)^2`, and a
  composition or constructor call no longer gains parentheses as the
  operand of an operator binding looser than it.

- E33 `new-operand-not-hash-table`: the class and the `of` parent of `new`
  must be hash tables, which Macaulay2 checks when the line runs. One check
  covers both slots, so `new A of E from (name => ())` with `E` unbound is
  now an error, like `new 3` or `new Type of "s"`. An unbound class of
  `new` moves from E22 to E33. Installations `new T of P := …` stay with
  E22 and E28.

- The server no longer stops answering while you type. Every edit asked
  the editor to refresh semantic tokens and waited for its answer while
  holding the update lock; once edits arrived faster than they were
  analyzed, tower-lsp stopped reading input, that answer included, and
  the server hung for good. The editor kept showing the last published
  diagnostics, such as a syntax error of a half-typed `method(`. Refresh
  and watcher registration requests now go out without waiting.

- X01 `syntax-error` states its cause: `x = )` reads "Syntax error:
  unexpected closing delimiter", `f = method(T` "Syntax error: unclosed
  parenthesized expression: expected `)`, found end of input". A failure
  the parser does not locate is reported over its whole cell instead of
  dropped.

- S03 `redundant-control-parentheses` reports a pair only when the cell
  parses the same without it, as the formatter's parentheses removal
  already did. `new T from (k => v)` is no longer flagged: without the
  parentheses it reads `(new T from k) => v`. The fix removes one pair at
  a time, so `if ((x)) then` becomes `if (x) then` first.

- The formatter wraps lines longer than `lines.softWidth` (100) by default:
  `lines.breaks` defaults to `"wrap"` in the `core` profile, as it already
  did in `experimental`. Set `lines.breaks = "keep"` to leave line breaks as
  written.

- Line-end and cell type hints no longer vanish on assignments while
  `inlayHints.types.after.assignment` is off. An assigned value gives its
  hint to the name only when that hint is shown and the assignment binds a
  name, so `h#k = v` and installations such as `f ZZ := …` always keep
  theirs. A line end now competes only with hints on its own line, so a
  holder hint on the closing `)` no longer removes the hint of the line
  inside it.

- S31 `unintroduced-symbol` is removed: a bare name used before any binding
  or `protect` is no longer reported for that alone. Unbound names in
  required slots stay E22, and calls on them T05.

- E27 `single-type-dispatch` is removed: `method(Dispatch => Type)` is no
  longer reported.

- `method(Binary => true, …)` is checked against what a binary method can
  honour. E29 `binary-method-dispatch` warns of a `Dispatch` option, which
  a binary method ignores, or with `Dispatch => Type` turns into lookup of
  the arguments as types themselves. E30 `binary-method-options` reports
  `Options`, with which Macaulay2 spreads a single `Array` argument into the
  call's arguments.

- `Dispatch` is followed when calls are checked. An argument declared `Type`
  is looked up as the type it names rather than by its class, so `g RR` of
  `g = method(Dispatch => Type)` reaches `g RR`, and `h(ZZ, 1)` of
  `h = method(Dispatch => {Type})` reaches `h(ZZ, ZZ)`; the installed
  function's parameter is a type, not an instance of one. E32
  `dispatch-argument-not-type` reports a call passing anything else there,
  `h(1, 1)`, which Macaulay2 refuses. E31 `method-lookup-arity` warns of an
  installation of more types than a method's calls look up: two or more on
  a single-argument method, `Dispatch => Thing` or `Type`, which takes the
  one sequence `(a, b)`, and three or more on a binary method, whose
  pairwise fold never looks them up.

## 2.12.1 - 2026-12-12

- The `modern` formatting profile is renamed `experimental`: it is a layout
  tried out beyond the Core library's, not the style of newer Core files or
  Emacs `M2-mode`. `profile = "modern"` still loads as `experimental`, with
  a deprecation warning.

- A call's result hint is its type alone, as any value's is: `f x` reads
  `T`, no longer `-> T`.

## 2.12.0 - 2026-12-12

- `~/.m2-ls/M2LS.toml` is no longer read: settings for every project come
  from the editor, and `M2LS.toml` is a project's own file only. Move any
  global settings into the editor's configuration of the server.
- Compile-time evaluation is a module of its own: each operation it computes
  is a rule registered with the closure computing it from what is known of
  its arguments, their types and their values. A name keeps the value its
  single assignment gives it, next to its type.
- Values follow from types as well: `instance(x, T)` is decided when the
  classes `x` may have all lie within `T`, or none can.
- S26 `constant-condition` reports every condition with one value, through
  names assigned once included (`DEBUG = false` then `if not DEBUG`); only a
  bare `true` or `false` is left alone. A name a branch or a function may
  assign again is no longer followed.
- New hint S34 `decided-boolean-operand` with the quick fix "Remove decided
  operand": `instance(e, Expression) and f e` becomes `f e` where `e` is an
  `Expression`.
- A call of a library method has its documented type or the codomain one
  of the file's own installations on it declares, as
  `expression Foo := ZZ => x -> 3` does.
- `numgens(QQ[x, y])` and `dim(QQ[a, b, c])` written out in place evaluate.
- A function body runs when it is called, so its calls and operators reach
  the methods installed below it: `h = () -> f 3` before `f ZZ := …` is no
  longer a T05. Top-level `if` and loop clauses, which run where they are
  written, see a name as assigned so far rather than its last assignment.
  Editing a line checks the function bodies above it again.
- T05 `call-domain-mismatch` covers operators as well: `"(" | dir`, with
  `dir` unbound and so a `Symbol`, is reported as no method of `|`
  accepting (`String`, `dir`: `Symbol`). The message names the operands
  that are names, and the warning marks only the operator with the values
  beside it, `"(" | dir` in a long `|` chain. Operand types the interpreter
  evaluates itself without any method, as the numbers of `2 ^ 3`, are known.
- E22 `unresolved-value` keeps to the slots where a symbol is never a
  value: the class after `new`, an installation domain and an indexed
  receiver. An unbound name called or tested is the symbol it spells, which
  T05 (`g 3`: no method applies a `Symbol`) and T02 (`if done then`) judge.
  `L.1` is reported by X03 alone.
- New error E28 `install-domain-refused`: an installation dispatching on a
  value Macaulay2 cannot record a method in, such as a number, a string or
  a module. E01 also warns on a mutable hash table that is no type, which
  takes the method but no call reaches.
- Quick-fix titles say what they remove: "Simplify condition", "Simplify
  redundant branches in `try` expression", "Remove duplicated `try` clause
  applied by `??` operator", "Remove redundant `null` from return
  statement", "Replace redundant closure with composition".
- New commands pasting a skeleton at the cursor: `m2-ls.pastePackageTemplate`,
  `m2-ls.pasteExamplePackage`, `m2-ls.pasteDocExample`,
  `m2-ls.pasteDocTemplate` and `m2-ls.pasteTestExample`, the first named
  after the file. A file with no code yet offers them as code actions.

## 2.11.0 - 2026-11-22

- T03's "Declare `TypicalValue => …`" quick fix inserts the option into the
  `method(...)` call wherever it stands in the file, not at the same offset
  counted from the top of the file.

## 2.10.0 - 2026-11-21

- The formatter lays files out as the Macaulay2 Core library is written:
  each line indented from the one above by the brackets it leaves open, a
  closer keeping its body's indentation, tabs every 8 columns; padding that
  aligns with a neighbouring line stays; line breaks
  are kept unless `lines.breaks` asks for wrapping or the Core layout of
  multi-line constructs. It refuses output that parses differently from its
  input, and formatting a formatted file changes nothing.
- The `formatting` settings are grouped into `indent`, `lines`, `layout`,
  `spacing` and `comments`, each key one fixed rule, with the built-in
  presets `profile = "core"` and `"modern"`. Every flat key of 2.9
  still loads as its replacement, with a deprecation warning;
  `compactFactorOperators` is reported as removed. Formatting no longer
  follows the editor's `tabSize` and `insertSpaces`.

- The membership tests `.?` and `#?` are plain operators, no longer tagged
  `memberAccess`: they select nothing.
- Parentheses spanning lines are never reported as redundant control
  parentheses: without them `new M from (f)` followed by `\ L` on the next
  line would end at the line break.
- When every installation of a method returns the same type, T03 offers
  declaring it once, `method(…, TypicalValue => Boolean)`, as its preferred
  fix, ahead of annotating each installation; **Fix all in file** inserts it
  once.
- `oo`, `ooo`, `oooo` and `oN` are typed as `Core.m2` rotates them: muted
  inputs count, each `;`-ended statement is its own numbered input, a `null`
  value binds no `oN` and only shifts `ooo` and `oooo`, and inside a function
  body they are unknown, as they are read at the call.
- TEST blocks and documentation examples see everything their package
  exports: globals the package file defines, those of the files it loads, and
  symbols only the `export` creates, such as an option name. E22 and S31 no
  longer flag them there.
- S31 counts an earlier `export {"Name"}` as introducing `Name`.
- Add the `boolean` semantic token type for `true`, `false` and other
  `Boolean` values (`variable` under `standardOnly`), so booleans keep their
  colour inside TEST blocks.
- Highlighting a function's exits, from its `->` or a `return`, also lights
  up the values its body ends with: each branch of a final `if`, each
  outcome of a final `try`.
- `ideal`, `monomialIdeal`, `matrix`, `module`, `ring`, `monoid`, `net`,
  `vector` and `complex` are typed as making the type they are named after, whatever
  their argument: `ideal R_*` is an `Ideal`, so `(ideal R_*)^3` is one and
  `R/(ideal R_*)^3` a `QuotientRing`. Before, an argument of unknown type
  left them `Thing`.
- S19, S20 and S21 no longer offer `T X := f` for `new T from X := f`,
  which installs a different method.
- Remove S14 (`forwarding-lambda`): replacing `c -> f c` with `f` looks `f`
  up at once instead of at the call, which breaks a name bound later, and
  changes the class of the function.
- Method dispatch counts only the methods whose domain types are all visible
  in the packages loaded, as an orphan rule would: a method of a package's
  own type, such as `ideal(LieAlgebra)` or `Permutation ^ ZZ`, no longer
  widens results in a file that does not load the package.

## 2.9.0 - 2026-11-20

- Add inline refactors: **Inline "f.m2"** replaces a top-level `load` with
  the file's text, rewriting its relative loads; **Inline this call** and
  **Inline every call** replace calls of a function bound once with its body,
  binding arguments that are not literals and renaming locals that would
  clash. An inline that would change what a name means is offered disabled,
  with the reason.

## 2.8.1 - 2026-11-18

- References and rename include documentation code: `Usage` lines, and the
  `Example` code and TEST blocks of a package exporting the name, also when
  the documentation lives in a separate file the package loads, such as
  `Package/documentation.m2`.
- D05 counts a name the package exports as defined, even when the package's
  code never assigns it.

## 2.8.0 - 2026-11-18

- Add code lenses for the runtime commands: **▶ Run file** on every file and
  **▶ Run tests** on the `newPackage` line of packages registering TESTs,
  shown only when an M2 executable is found. The commands now find `M2` on
  `PATH` the same way and report a missing executable plainly.
- Go to definition on a name without Macaulay2 source, such as the compiled
  `append`, opens its documentation page when the catalog records one.
  Source is always preferred.
- Add S31 `unintroduced-symbol`, E25 `package-rebinding`, E26
  `library-global-value`, T07 `call-arity-mismatch`, and S32
  `error-catching-rewrite` (behind `diagnostics.errorCatchingRewrites`).
  S10 is narrowed to source-owned constructors.
- S08 checks type names only; option names are reported once, by S01.
- Recognize destructuring in every bracket Macaulay2 accepts, `()`, `[]`,
  `{}` and `<|…|>`, nested in any mix, across diagnostics, symbols and hints.
  Prefix and postfix operator installations, `- T := …` and `T ^~ := …`, are
  recognized as installations.
- Installation targets are no longer analyzed as calls, removing false T05
  reports and a formatter spacing conflict. `method(…)` option declarations
  are read correctly by S01.
- Signature help respects which bindings a file's imports make visible.
- Hover on a local inside a function body shows its own statement rather
  than the whole enclosing definition.
- Documentation is a semantic modifier rather than a token type: prose is a
  `string` or `comment`, and everything inside documentation, embedded code
  included, carries `documentation`. String keys are properties: the key an
  entry writes, `{"name" => v}`, carries `declaration`; `h#"name"` reads it.
  String option names are recorded, so `f(x, "Eps" => 2)` is an option of
  `method(Options => {"Eps" => 1})`.
- Formatting gains `formatting.indent` and operator and bracket spacing
  settings; `logging.level` controls server logs. Setting defaults are
  compiled in from one file.
- Suppression directives cover the whole expression below them.
- Ship the repository as a Claude Code plugin marketplace with an `m2-ls`
  plugin.
- Update m2-syn to 0.8 and the user guide for all of the above.

## 2.7.0 - 2026-11-13

- Prevent semantic-token requests from panicking on invalid byte spans or
  UTF-8 boundaries. Map retained parser sources by allocation identity so
  recycled file labels cannot mix coordinates from different snapshots.
- Add SimpleDoc placeholder actions for functions, method installations,
  types, options, and packages, with sections matching each item's role.
- Add S27 `redundant-method-codomain`, S28 `composed-lambda`, S29
  `prefer-for-loop`, and S30 `redundant-for-start`. Remove repeated codomain
  annotations, replace unary forwarding lambdas with composition, and omit
  `from 0` through quick fixes; counted `while` loops receive an advisory hint.
- Extend S04 coalescence fixes to conditional assignment chains and unused
  non-null updates, preserving branch statements, comments, and local scopes.
- Count E19 parameter class tests throughout function bodies, including
  validation guards and compound conditions; report the third test per binding.
- Check D07 documentation coverage for every package export, including package
  fragments and documentation loaded from other files. Require a direct key
  for the public name, or an explicit `undocumented` exemption.
- Navigate to quoted documentation page titles and find their references across
  workspace files, respecting package-qualified titles. Fold SimpleDoc nodes
  and nested sections independently.
- Use a separate `docs` token for documentation prose and add `libraryConst`
  and `libraryConfigParam` modifiers. Keep embedded code's own styles and emit
  string tokens when augmenting syntax highlighting. Standard-only mode maps
  prose to strings and removes the custom library modifiers.
- Keep documentation examples analyzed for highlighting and navigation without
  publishing their lint diagnostics. Ordinary source and TEST blocks retain
  diagnostics.
- Resolve library definitions to actual source bindings rather than catalog
  references, including definitions late in a package's load sequence.
- Discover the catalog as the compatible M2Book release's single `.jsonl`
  asset, regardless of its name, and verify GitHub's recorded SHA-256 digest.
  Preserve panic diagnostics on stderr as well as in operational logs.
- Update the user guide for the new actions, diagnostics, documentation
  navigation, folding, and semantic token classifications.

## 2.6.2 - 2026-11-12

- Show computed values as inline values: exact `ZZ`/`QQ` arithmetic,
  comparisons and logic, `numgens`/`dim`/`char` of polynomial rings over
  `ZZ`, `QQ`, `ZZ/p` and `GF q`, the shapes of matrices written out and the
  generator counts of ideals. Only names assigned exactly once are followed.
- Track which ring an expression lives in through coefficient rings and
  quotients, show it inline (`… in C`), and follow `use R` rebinding the names
  of `R`'s variables in source order.
- Add E23 `matrix-shape-mismatch` and E24 `division-by-zero` errors, the S22
  `predicate-typical-value` warning, and S23 `predicate-function-closure`,
  S24 `inline-null-binding`, S25 `prefer-augmented-assignment` and S26
  `constant-condition` hints; S24 and S25 come with rewrites.
- Report as E01 the installations the interpreter never calls because it
  evaluates the operator itself for those native operands, as `ZZ + QQ := …`.
- Accept `return` inside loop bodies, `if` and `try` at any depth within a
  function; E08 no longer reports it as outside a function body.
- Limit S08 to type names and declared optional arguments, and accept any
  declared typical value for S10.
- Add the `ring`, `module`, `morphism`, `complex`, `functor`, `structure` and
  `space` kind modifiers and the `documentTag` modifier. Codomain annotations
  are `decorator`s and interpreter tables are `struct`s. Rename the `access`
  and `math` modifiers to `memberAccess` and `tex`, split `link` into `url`,
  `file`, `directory` and `wikilink`, and add `injectedCode` and
  `injectedName`. Unprotected option names are parameters.
- Leave a package's exports unprotected inside its own source.
- Load Core for library implementation files, which report syntax errors only
  and get no code actions or formatting. Hover describes the catalog object
  for names the library assigns itself, and go-to-definition falls back to the
  installed source location for objects no assignment defines.
- Stop counting quoted names as references to the binding they spell in
  highlights and renames.
- Highlight documentation keys, `TO2` link text and example option names more
  precisely, and report unresolved documentation references as D05 errors in
  any file.

## 2.6.1 - 2026-11-06

- Refuse to index a repository root holding more than 100,000 entries,
  logging the refusal instead of scanning it. `m2-lint` treated the nearest
  ancestor with a `.git` as the repository, so a `.git` in the home
  directory made it scan everything below and hang on every input.
- Report a framed source slice that parses into more than one cell as a
  parse error at the surplus cell, instead of aborting the process.

## 2.6.0 - 2026-11-06

- Discover repository source files and resolve package fragments through their
  unopened entry points and preceding includes. Keep file locals private and
  preserve distinct contexts when multiple packages include the same file.
- Add E22 `unresolved-value` errors for unbound callable, constructor, Boolean,
  and indexed-receiver names. Standalone fragments must declare or explicitly
  import their dependencies; arbitrary callers no longer supply ambient globals.
  Intentional symbolic uses remain valid.
- Restrict cross-file references and renames to shared visible bindings. Refresh
  source contexts after edits and file operations without restoring deleted
  definitions or publishing duplicate diagnostics.
- Load global `~/.m2-ls/M2LS.toml` and workspace-root `M2LS.toml`, with explicit
  editor settings taking precedence. Reload watched configuration files and
  support the Windows user profile without requiring `HOME`. Standalone tools
  discover the nearest project configuration and accept `--config` overrides.
- Add independent S19 `self-initializing-constructor`, S20 `header-constructor`,
  and S21 `wrapper-constructor` hints and code actions for `new T from value`.
  Header and wrapper shorthand requires List or Sequence input; rewrites retain
  grouping and comments.
- Preserve source object identities during context-only reanalysis and recognize
  the mutable runtime `currentPackage` binding when absent from the catalog.
- Document import visibility, configuration precedence, unresolved-value errors,
  and constructor shorthand in the user guide.

## 2.5.1 - 2026-11-05

- Add simplification hints and code actions for early-return null guards,
  mapped function compositions, strict comparisons of Boolean values with
  `true` or `false`, forwarding callbacks, and fixed-first-argument partial
  applications. Keep rewrites available as refactors when their hints
  are suppressed, and preserve expression grouping.
- Give each expression rewrite its own lint name and code. S05 now identifies
  `unnecessary-null-branch`; use the individual S11–S18 selectors instead of
  the former `simplifiable-expression` selector for other simplifications.
- Add E21 `float-key`, S08 `naming-convention`, S09 `bound-option-key`, and
  S10 `constructor-typical-value`. Exempt function parameters from naming
  checks so type arguments such as `T` remain valid.
- Check option names and unbound symbolic values in declarations and calls;
  keep bound default values and ordinary hash-table entries outside these
  naming checks.
- Refine semantic highlighting for embedded documentation and class roles,
  document custom-token fallbacks, and refresh semantic tokens after loaded
  dependencies are indexed.
- Expand the user guide with lint examples, simplification requirements, and
  the distinction between formatting and expression rewrites.

## 2.5.0 - 2026-11-05

- Add grouped TOML and JSON configuration for hint placement, argument names,
  hide filters, diagnostic severities, catalog selection, source discovery,
  and multiple initialization files. Keep earlier settings as compatibility
  aliases. Use tabs by default when formatting.
- Refine inlay hints with separate sequence and holder settings, explicit
  holder requests, per-parameter name limits, operator argument labels, and
  filtering of consecutive labels.
- Add E19 `manual-type-dispatch` for repeated class tests of a parameter,
  E20 `list-record-shape` for fixed-size list validation, and S07
  `shared-method-codomain` for methods with at least five installations and
  more than 75% sharing an explicit result annotation.
- Keep regex delimiters and ordinary text as strings, highlight only regex
  punctuation as `regexp`, and classify escapes as `escapeSequence`.
  `semanticTokens.standardOnly` falls back to strings for escape sequences.
- Add a user guide covering editor setup, configuration, diagnostics, runtime
  commands, and navigation. Install through Cargo on all supported platforms.
- Record lint results and indexing summaries in local JSONL usage history,
  separate from operational logs, with path overrides and opt-out settings.
  Tests disable both file writers.

## 2.4.0 - 2026-11-05

- Share one workspace hierarchy between type navigation and the new
  `m2-ls.printHierarchies` command. Include source and library objects, packages,
  lexical dictionaries, class relations and inheritance; preserve alias
  identities and distinguish package dependencies from namespace ownership.
- Add explicit `m2-ls.executeFile`, `m2-ls.executeCell` and `m2-ls.runTests`
  commands. Each runs in a fresh Macaulay2 process and returns its exit status,
  standard output and standard error.
- Preserve resolved type identities across aliases, shadowing and independent
  source snapshots, keeping inference and hierarchy navigation consistent.
- Infer constructor installation parameters and return hints using the
  requested type object and constructed class.
- Highlight regular-expression patterns passed to builtin functions using the
  standard `regexp` semantic token type.

## 2.3.0 - 2026-11-03

- Run analysis, diagnostics, editor queries, formatting and folding on one
  typed syntax tree per document revision, with unchanged cells reused between
  edits. Output, settings and idempotence are unchanged.

## 2.2.0 - 2026-10-29

- Keep installed package dependencies out of the workspace index when opening
  their source files. User-package dependencies continue to be indexed.
- Follow the files named by `load`, `needs` and `input`, looked up the way
  `load` looks them up (beside the loading file, then along `path`; `~/`,
  `./`, `../` and absolute names; escapes read; symbolic links resolved by the
  operating system): highlight the names as namespaces, open them as document
  links and with go to definition, and complete `.m2` files and folders inside
  the name, escaped for the string they go into.
- Warn about a load that cannot run (E17 `unloadable-file`): no file where
  `load` looks, a directory, a file or directory without permission, or an
  empty name. Unsaved documents, sockets and pipes are not judged.
- Support workspace folders and file operations: renaming or moving a file or
  folder rewrites the loads that run it, in every known file and every file of
  the workspace folders mentioning it, including the moved files' own relative
  loads, keeping each name's style and delimiters; creating, deleting,
  renaming and changing the permissions of files, in the editor or on disk,
  keeps the workspace index and the E17 warnings current; closing a workspace
  folder drops its closed files from the index.
- Select the init file every document starts with by the new
  `sources.initFile` setting: `true` for the discovered `init.m2`, `false` for
  none, or a file; a file opts out or picks another with
  `-- m2-ls: initFile none` or `-- m2-ls: initFile <path>`. Its globals are
  known only in the documents starting with it, never in TEST blocks or
  documentation examples; it is read again when it changes on disk. A
  configured file that cannot be read is reported by a message, one a
  directive names by E18 `unavailable-init-file`; code in it that does not
  parse is published as the init file's own errors, and its other findings
  only when it lies in a workspace folder.
- Analyze files in the discovered Core sources, and in the directories listed by
  the new `sources.primaryCodePaths` setting, as library implementation code
  (`primaryCode`) without a directive; the setting also covers library
  sources on a machine without Macaulay2. `m2-lint` applies the same rule.
- Offer adding `-- m2-ls: primaryCode` as a quick fix for assignments to
  protected symbols (E13), and name it in the error message.
- Download the builtin catalog from M2Book releases and cache it instead of
  embedding it in the executables or shipping it in the crate. Each download is
  verified against the checksum published with it. First use needs network access;
  `M2_LS_CATALOG` selects an existing file for offline use. Macaulay2 and M2Book
  are not runtime dependencies.
- Add `m2-ls --download-catalog` to prepare the catalog before opening an editor.
- Add `install.sh` to install the tools and automatically prepare the catalog.
  The server checks for a new M2Book release in the background and uses its
  catalog from the next start; server upgrades reuse the cache.
- Report option names a called function does not accept as errors (E16), with
  the closest accepted name as a quick fix, and option values outside the
  documented types or accepted symbols as warnings (T06). Functions declaring a
  literal option list in source are checked now; library functions once the
  catalog records their option tables.
- Add formatting settings `keepLineBreaks` (keep line breaks as written),
  `spaceInBraces` (`{ b }` or `{b}`), and the `leadingKeywords` control-flow
  layout, which starts `then` and `else` on lines under their `if`.
- Report redundant control parentheses (S03) and simplifiable conditionals
  (S05) as hints again, naming the shorter form. Their rewrites are the hints'
  quick fixes; turned off, the rewrites remain available as refactors.
- Declare the server crate under MIT or Apache-2.0. The separately downloaded
  documentation and source excerpts retain their original licenses.

## 2.1.2 - 2026-10-28

- Show inferred argument types in `call-domain-mismatch` (T05) diagnostics,
  including the failing pair in chained binary method calls.
- Add a `Fix all in file` code action for fixes and simplifications throughout
  the document. Overlapping proposals may need another run.
- Avoid duplicate ring subscript diagnostics and inline values for parenthesized
  expressions and function bodies.
- Accept deprecated CLI configuration keys with a warning instead of rejecting
  the configuration.

## 2.1.1 - 2026-10-27

- Document highlights on `new`, `of` or `from` light up all the keywords of
  the `new` expression.

## 2.1.0 - 2026-10-27

- Inlay hint settings are independent keys, each with one name:
  `afterCall`, `afterLineEnd`, `afterCell`, `duringAssignment`, `argNames`,
  `argTypes`, `afterBrackets`, `afterReturn`, `everywhere`, `showLiteral`,
  `showUpperClosure`, `showThing`, `showNothing`, `showRepeated`, `hideTypes`,
  `hideAfterSemicolon`, `maxLabelLength` and `excludedCalls`. The former
  `expressionTypes`, `allKnownTypes`, `calls` and `unknownTypes` keys are
  deprecated and read as their replacements, with a warning.
- Line-end hints show the last expression complete on every line, so `2 +`
  shows `2` and the line completing it the whole sum.
- Parameter hints before arguments, `f(x: Number 2)`, from local method
  installations, local functions and library signatures.
- `afterBrackets` hints only parenthesized values such as `(2)`, which
  evaluate to what they hold, not collections or call arguments.
- Hints giving the type of the same value are shown once: an assignment's
  hint replaces the cell and line-end hints of its value, and a cell's
  replaces its line-end hint.
- Rings the program writes out are known values: inline values show what a
  subscript selects, `S_6 = z`, and new errors report a subscript past a
  ring's variables (`ring-index-out-of-bounds`, E14) and a lookup of a
  missing variable by name (`ring-variable-not-found`, E15).
- Assigning to a protected indexed symbol reports `protected-assignment`
  (E13). The `-- m2-ls: primaryCode` file property analyses library sources
  such as Core without prelude imports.
- Subscripts keep their parts: in `S_1` the ring `S` stays a type, the `_`
  carries the new `access` modifier, as do `.`, `.?`, binary `#` and `#?`,
  and the `1` reads as the generator it selects; a literal selector such as
  the `0` of `L_0` is a property. `1_S` and `RR_53` stay single tokens.

## 2.0.0 - 2026-10-26

- **Breaking:** semantic tokens now use only LSP-standard token types; Macaulay2
  distinctions (commands, ring generators, documentation, examples, tests,
  options, mutable exports) are carried as modifiers, so themes inherit the
  standard styling. `semanticTokens.standardOnly` now only drops the custom
  modifiers.
- **Breaking:** license the server source under MIT or Apache-2.0; the builtin
  catalog stays under GPL-2.0-only or GPL-3.0-only.
- Silence diagnostics in the source with `-- m2-ls: disable` and
  `-- m2-ls: disable-next-line` directives, written by every diagnostic's
  quick fixes.
- Add `inlayHints.calls` and `inlayHints.unknownTypes` settings for call-result
  and uninformative type hints.
- Write structured JSON logs with request errors and operation timings to
  `/tmp/m2-ls.log`; `M2_LS_LOG` enables full tracing or picks the log path.
- Retain the typed syntax tree per document cell and build navigation from it,
  on the `m2-syn` 0.7 parser.
- Fix ring generator tracking and generalize application precedence; improve
  hover, completion, signature help, formatting, and package documentation
  analysis.

## 1.3.0 - 2026-10-20

- Add `m2-lint` and `m2-fmt` command-line tools, including formatter-backed
  quick fixes and stdin support.
- Analyze user package sources and package `TEST` blocks in their package
  session; navigate into indexed library sources.
- Improve diagnostics, name resolution, semantic tokens, formatting, and
  package documentation analysis.
- Rework settings as plain configuration structs and improve server lifecycle,
  indexing, and installation checks.
- License the project under MIT or GPL-2.0-only or GPL-3.0-only terms.
