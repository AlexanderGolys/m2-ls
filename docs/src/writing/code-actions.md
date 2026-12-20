# Code actions

Code actions turn a diagnostic into a one-keystroke fix, and offer a handful of
rewrites that make Macaulay2 code shorter or clearer. Ask for them with the
cursor on the code (`gra` in Neovim).

```m2,pane="Before"
value = if §variable.readonly|value§ =!= §variable.readonly|null§ then §variable.readonly|value§ else §variable|fallback§
```

```m2,pane="After"
value = §variable.readonly|value§ ?? §variable|fallback§
```

Every rewrite is formatted with your
[formatting settings](../getting-started/configuration.md#formatting) at the
indentation of its surroundings, so accepting one never leaves a line for the
formatter to clean up.

## Quick fixes { #quick-fixes }

Each of these fixes the diagnostic it is attached to:

**Use `:=` for method installation** — [`E04`](diagnostics.md#catalog)
: `g ZZ = n -> n` becomes `g ZZ := n -> n`.

**Use `=` for part assignment** — `X05`
: `L#0 := 5` becomes `L#0 = 5`.

**Add codomain annotation** — `T03`
: `f ZZ := n -> n + 1` becomes `f ZZ := ZZ => n -> n + 1`, with the type
  inference deduced. `new` installations do not need this annotation:
  construction sets the result class to the requested type.

**Declare `TypicalValue => T` on `f`** — `T03`, `S07`
: Offered first by `T03`, and applied by **Fix all in file**, when every
  installation of a method the file declares returns the same type, annotated
  or deduced, and there are at least two. `S07` offers it on the declaration
  when most of the installations annotate one type. One option in the
  declaration then covers them all:

  ```m2
  f = method(Dispatch => Type)
  f ZZ := T -> true
  f QQ := T -> false
  ```

  becomes `f = method(Dispatch => Type, TypicalValue => Boolean)`, with the
  installations left as they are.

**Import `P`** — `T05`, `E33`
: Offered when a type error comes from a name with no binding that catalog
  packages export, one action per package, the widely used packages first;
  the first is the one **Fix all in file** applies. `G = graph({{1, 2}})`
  without Graphs loaded is a call of the symbol `graph`, which Graphs,
  EdgeIdeals and Cremona export. In a script the import is a line
  `needsPackage "Graphs"` after the imports above the use, or before the first
  statement; in a package section `"Graphs"` joins the `PackageImports` of its
  `newPackage` call, which the action adds when the call has none:

  ```m2
  newPackage("P", PackageImports => {"Posets"})
  G = graph({{1, 2}})
  ```

  becomes `newPackage("P", PackageImports => {"Posets", "Graphs"})`.

**Capitalize option key** — `S01`
: Changes `verbose` to `Verbose` in an option declaration or call, when
  capitalizing the first letter is enough to produce a PascalCase name.

**Use `??` coalescence**, **Use `??=` coalescing assignment** — `S04`, `S32`
: `if x === null then 0 else x` becomes `x ?? 0`; an `if` that only assigns a
  fallback, `if t === null then t = v`, becomes `t ??= v`.
  A conditional update, `if stop =!= null then i = stop`, becomes
  `i = stop ?? i`. The forms without an `else` are offered only when the
  conditional's result is unused, preserving its missing-branch behavior.
  When every fallback path assigns the same existing variable, the assignment
  moves outside the chain: `if stop =!= null then i = stop else if ready then
  i = next else i = i + 1` becomes `i = stop ?? (if ready then next else i + 1)`.
  Statements before a branch's final assignment stay in that branch's block,
  so collecting a match or updating a table still happens only on that path.
  A branch declaring its own local target or lacking a final value keeps the
  original conditional. A null test on a value that may fail, such as `h.k`,
  is rewritten only under `S32`, which
  [`diagnostics.errorCatchingRewrites`](../getting-started/configuration.md#diagnostics)
  enables.

**Omit `from 0`** — `S30`
: Removes a numeric `for` loop's explicit zero start: `for i from 0 to n do …`
  becomes `for i to n do …`. Comments in the removed clause are preserved.

**Inline null-tested local with `??`** — `S24`
: `v := g x; if v =!= null then y = v else y = 0` becomes `y = g x ?? 0`,
  folding the local into the statement. Offered over the binding and the
  conditional together, and only when nothing else uses the local.

**Use augmented assignment** — `S25`
: `prefix = prefix | "X"` becomes `prefix |= "X"`, for a symbol target and an
  operator that has an augmented form (`+ - * / // % ^ | & ++ ** …`).

**Rewrite as member access** — `X03`
: `L.1` becomes `L#1`.

## Rewrites { #rewrites }

These appear when the cursor is on code they can improve. Expression
simplifications each have their own diagnostic name and code. Each offers a
preferred quick fix; disabling its hint leaves the rewrite available as a
refactor. Redundant control parentheses have their own hint, `S03`. Raw-string
conversion is a refactor without a diagnostic.

**Remove redundant `null` from return statement** — `S11`
: An early-return guard, `if x === null then return y;`, becomes
  `x ?? return y;` when the conditional's result is unused and it has no
  `else` branch. For example, inside a function:

```m2,pane="Before"
if §variable|x§ === §variable.readonly|null§ then
    return §variable|y§;
```

```m2,pane="After"
x ?? return §variable|y§;
```

The return guard must test a symbol or an expression wrapped in `try`, since
`??` also catches errors while evaluating its left operand. A conditional
whose result is used stays unchanged: when `x` is non-null, the original
returns `null` while the shorter expression yields `x`.

**Simplify unnecessary null branch** — `S05`
: `if ready then value else null` → `if ready then value`, and
  `if linkStyles#?style then null else error(…)` →
  `if not linkStyles#?style then error(…)`.

**Simplify mapped composition** — `S12`
: `apply(rows, r -> blocksOf(contents r))` → `rows / blocksOf @@ contents`.
  The callback must forward its sole parameter through two unary calls.
  `/` maps over the input, and `@@` composes the functions in the same order.
  Composition binds more tightly, so the result means
  `rows / (blocksOf @@ contents)`.

Lowercase function names are eligible even when their types are unknown.
PascalCase callees are excluded as type constructors by convention, including
`SelfInitializingType` constructors. An inferred `Thing` does not suppress this
hint; the rewrite does not require proof of a `Function` type.
Shadowed `apply`, computed callees, extra arguments, and integer-count inputs
stay unchanged. Parentheses preserve grouping when the rewritten call is part
of a larger expression.

**Simplify Boolean comparison** — `S13`
: `linked === true or ready` → `linked or ready`, when `linked` is known to
  be Boolean. `linked === false` and `linked =!= true` become `not linked`;
  `linked =!= false` becomes `linked`. The literal may appear on either side.

Unknown and non-Boolean subjects keep their strict test. For example,
`null === true` is `false`, while a bare `null` is not a valid Boolean
condition. Comparisons using `==` or `!=` are left unchanged.

**Remove decided operand** — `S34`
: `instance(e, Expression) and leadsWithNumber e` → `leadsWithNumber e`,
  when `e` is known to be an `Expression`. An operand that
  [compile-time evaluation](../reading/rings.md#computed-values) decides
  leaves `and` and `or` to the other operand, or decides them: `true and x`
  and `false or x` are `x`, `false and x` is `false`, `true or x` is `true`.

An operand is dropped only when evaluating it has no effect: it reads names
and literals and applies library functions the evaluation knows. `ready() and
true` becomes `ready()`, while `ready() and false` keeps its call.

**Replace redundant closure with composition** — `S28`
: `x -> foo bar x` → `foo @@ bar`; `x -> foo(bar(x))` has the same rewrite.
  Both calls must be unary and use lowercase function names independent of
  the parameter. Parentheses are preserved where an enclosing call or operator
  needs them. Fixed parameter lists, extra statements or arguments, computed
  callees, and comments that would be removed keep their lambda wrappers.
  Disable `composed-lambda` to hide the hint while retaining the refactor.

**Replace lambda with partial application** — `S18`
: `y -> f(x, y)` → `f_x`. The callback passes its sole parameter as the second
  argument after a fixed symbol. PascalCase callees, computed fixed arguments,
  reordered or repeated parameters, and extra statements keep their wrappers.

Each rule can be disabled independently. For example,
`-- m2-ls: disable composed-lambda` silences `S28` while keeping
`partial-application-lambda` (`S18`) enabled.

**Replace forwarding closure with the function** — `S38`
: `toString T := x -> f x` → `toString T := f`. Only the value of a method
  installation qualifies, which takes any function whatever its class, and
  only a lowercase `f` bound above the lambda, by the source or a library.

Elsewhere a bare forward such as `c -> inlineOf c` is left alone: `inlineOf`
in its place would be looked up when the line runs rather than when the
callback is called, which breaks a name bound later, and would be a function
of another class, which checks of the callback's class notice.

**Use self-initializing constructor call** — `S19`
: `new T from value` → `T value`, when the metaclass is known to inherit from
  `SelfInitializingType`, including source-defined metaclasses. An
  installation keeps its form: `new T from String := f` installs what `new`
  does, while `T String := f` would install what calling `T` does.

**Use header constructor call** — `S20`
: The same shorthand for a known `HeaderType`, with List or Sequence input.

**Use wrapper constructor call** — `S21`
: The same shorthand for a known `WrapperType`, with List or Sequence input.
  Scalar input keeps `new`: calling a wrapper with a scalar introduces a list
  around it and can change its contents.

These are three independent hints. Parentheses preserve the argument and the
surrounding expression's precedence. Constructions with an explicit `of`
clause keep their original form. Review custom call-method overrides: a custom
metaclass can normalize the argument differently from direct `new` construction.

**Simplify redundant branches in `try` expression** — `S15`
: `try value then value` → `try value`;
  `try value then result else null` → `try value then result`.

**Remove duplicated `try` clause applied by `??` operator** — `S33`
: `(try f x) ?? y` → `f x ?? y`. An error in `f x` yields `y` in both forms:
  the `try` turns it into `null`, and `??` itself catches it. A left side
  looser than `??` keeps its parentheses: `(try (a or b)) ?? 0` →
  `(a or b) ?? 0`.

**Simplify condition** — `S16`
: `if not (left == right) then …` → `if left != right then …`. A negation is
  only pushed inward when the result is genuinely simpler:
  `not linkStyles#?style` is left alone.

**Remove redundant parentheses**
: `if (ready) then value` → `if ready then value`. For every redundant pair
  in the file, not only those of control expressions, see
  [below](#redundant-parentheses).

**Flatten nested if into else-if chain** — `S17`
: `if a then x else (if b then y else z)` → `if a then x else if b then y else z`.

**Convert to raw string**
: `"C:\\path\\to\\file"` → `///C:\path\to\file///`, whenever the value
  survives verbatim.

```m2,pane="Before"
label = §parameter.declaration|n§ -> if §parameter|n§ < 0 then "negative" else (if §parameter|n§ == 0 then "zero" else "positive")
```

```m2,pane="After"
label = §parameter.declaration|n§ -> if §parameter|n§ < 0 then "negative" else if §parameter|n§ == 0 then "zero" else "positive"
```

## Redundant parentheses in the file { #redundant-parentheses }

**Remove redundant parentheses in file** is a source action
(`source.removeRedundantParentheses`) removing every pair of parentheses the
file parses the same without: `x = (a*b) + c` becomes `x = a*b + c` and
`f(x)` becomes `f x`, while `(a + b)*c` keeps them. Only the parentheses and the
whitespace inside them go; the rest of the line is left as written. How a pair
is judged redundant is described under
[formatting](formatting.md#parentheses), which can also remove them on every
format. [`formatting.redundantParentheses`](../getting-started/configuration.md#formatting)
set to `"off"` hides the action.

## Inlining { #inlining }

Two refactors (`refactor.inline`) replace a name with what it stands for.

**Inline "f.m2"**, on a top-level `load "f.m2"`, replaces that statement with
the text of the file it runs, the unsaved buffer when the file is open. Nothing
else changes: the file stays, unformatted text and all. When the file lives in
another directory, the loads inside it are rewritten to reach the same files
from here: `load "inner.m2"` in `sub/lib.m2` becomes `load "sub/inner.m2"`.

**Inline this call of `f`** and **Inline every call of `f`** replace calls of
a function bound once to a function written in place, `f = (a, b) -> …`. Ask
on a call for either, or on any other mention of `f`, the definition included,
for every call. The definition stays, as other files may still call it.

```m2,pane="Before"
helper = (a, b) -> a*b + 1
r = helper(2, n + 1)
```

```m2,pane="After"
helper = (a, b) -> a*b + 1
r = (b := n + 1; 2*b + 1)
```

A literal argument, or a name the body never mentions, is written in place of
the parameter; any other is bound to a local first, so it is still evaluated
exactly once, before the body. A parameter the body assigns is always bound.
The body's own locals, and the bound parameters, become locals where the call
is. One whose name is already used there gets a fresh one, `y'`, `y''`, …, so
it cannot hide a name the surrounding code uses. A call in the argument of
another call is inlined inside it.

### When an inline is unsafe

An inline is offered only when the result reads every name as the original
did. Otherwise the action is shown disabled, with the reason:

| Reason | Example |
|---|---|
| A name in the body means another binding at the call | `mul = x -> scale*x` called where a local `scale` hides the global |
| `return` would return from the caller | `k = a -> (return a; 0)` |
| The body quotes its own parameter or local | `q = x -> symbol x` |
| The call passes another number of arguments | `helper 5` for a function of two |
| The loaded file asks which file it is in | `currentFileDirectory`, `currentFileName`, `currentLineNumber` |
| A `:=` local of the loaded file shares a name used here | `libLocal := 5` in the file, `libLocal` in the loader |
| The loaded file uses a global a local hides at the load | `innerValue = 1` in the file after `innerValue := 0` here |
| A relative load in the file cannot be written from here | no name reaches the same file |

"Inline every call" is all or nothing: the reason names the line of the first
call it cannot inline. Clients that cannot show disabled actions just don't
see them.

## Declaring library code { #primary-code }

Assigning to a protected name, `ZZ = 7` (`E13`), is a mistake in ordinary code
but exactly what the library's own source does. That error also offers:

**Analyze this file as library implementation code**
: Inserts `-- m2-ls: primaryCode` at the top of the file, which analyzes it
  [as the library](../getting-started/inline-directives.md#primary-code)
  rather than hiding the error. Whole directories are declared with
  [`sources.primaryCodePaths`](../getting-started/configuration.md#primary-code-paths).

Like the suppressions below, it is never part of **Fix all in file**.

## Silencing a diagnostic { #suppression }

Every `m2-ls` diagnostic under the cursor also offers two actions that write a
[suppression comment](diagnostics.md#suppression), listed after the real fixes:

**Disable S04 on this line**
: Inserts `-- m2-ls: disable-next-line S04` above the line, at its
  indentation.

**Disable S04 in this file**
: Inserts `-- m2-ls: disable S04` at the top of the file.

**Remove redundant codomain annotation** — `S27`

Removes an installation’s `Type =>` annotation when it repeats the method’s
explicit `TypicalValue`, or the type its installed composition `f @@ g` returns as `f` does, allowing the installation to inherit that value.

## SimpleDoc documentation placeholders

Place the cursor on a declaration and choose **Generate SimpleDoc documentation
for …** to insert a `doc /// … ///` placeholder immediately above it.
The action fills the documentation key and adds explanatory text for sections
that need your input.

Documentation only has readers when a package exports what it describes, so the
action is offered for the package itself on its `newPackage` line and for the
declarations the package exports, under their own name or a synonym, and never
in a plain script. A file the package `load`s counts its exports from the
package's own file. An installation is offered when its method is exported or,
for a method the package does not define, such as an operator or `net`, when
one of the types it is installed on is:

```m2
newPackage "Shapes"
export {"Square", "area"}
Square = new Type of HashTable  -- offered: Square
area = method()                 -- offered: area
area Square := s -> s.side^2    -- offered: (area, Square)
net Square := s -> "square"     -- offered: (net, Square)
helper = s -> s.side            -- not offered: helper is private
```

The full templates translate Macaulay2's
[function](https://macaulay2.com/doc/Macaulay2/share/doc/Macaulay2/Macaulay2Doc/html/_function_spdocumentation_sptemplate.html),
[optional argument](https://macaulay2.com/doc/Macaulay2/share/doc/Macaulay2/Macaulay2Doc/html/_optional_spargument_spdocumentation_sptemplate.html),
[package](https://macaulay2.com/doc/Macaulay2/share/doc/Macaulay2/Macaulay2Doc/html/_package_spdocumentation_sptemplate.html), and
[overview](https://macaulay2.com/doc/Macaulay2/share/doc/Macaulay2/Macaulay2Doc/html/_overview_spdocumentation_sptemplate.html)
documentation templates into SimpleDoc syntax, preserving their section order.
The sections follow the item's role: types and method functions receive overview
nodes; ordinary functions and installed signatures receive usage, inputs, and
outputs; option nodes describe the option's input rather than a return value.
Only package pages include acknowledgements, contributors, references, and
subnodes. Function and method declarations with literal option tables also offer
separate actions using `[function, Option]`. Installations use signature keys
such as `(f, ZZ)`, parameter names from source, their declared domain types, and
the known codomain. Unknown types stay unspecified instead of being invented.

Each item has one template action. It includes explanatory prose, an example,
and a caveat, with consequences for callables and additional overview fields for
packages. Fill in or remove the guidance text before publishing documentation.

Load SimpleDoc in the package as usual, and move completed documentation to the
package's documentation section when needed: executable documentation references
may require their objects to have been defined first. These actions insert text
without loading packages or rearranging declarations, and require no diagnostic.

## Converting `document` pages to SimpleDoc { #simple-doc-conversion }

Pages written in the older hypertext format, `document {…}`, can be rewritten
as the SimpleDoc `doc ///…///` that builds the same page: put the cursor
anywhere in the call and choose **Convert to SimpleDoc `doc`**.

```m2,pane="Before"
document {
    Key => {twice, (twice, ZZ)},
    Headline => "doubles",
    Usage => "twice n",
    Inputs => {"n" => ZZ, Limit => ZZ => {"a bound"}},
    Outputs => {"r" => ZZ => {"its double"}},
    "Doubles ", TT "n", ", see ", TO same, ".", -- keep this
    EXAMPLE {"twice 3"},
    SeeAlso => {same}
    }
```

```m2,pane="After"
doc ///
  Key
    twice
    (twice, ZZ)
  Headline
    doubles
  Usage
    twice n
  Inputs
    n:ZZ
    Limit => ZZ
      a bound
  Outputs
    r:ZZ
      its double
  Description
    Text
      Doubles @TT "n"@, see @TO same@.
      -- keep this
    Example
      twice 3
  SeeAlso
    same
///
```

Sections keep the order of the list, and the description stands where its
first element did. Strings become text and every other piece of hypertext
becomes an `@…@` expression; `PARA` starts a paragraph, and block markup such
as `UL` gets a paragraph of its own. Prose keeps the source's line breaks
wherever whitespace allows one. Each `SYNOPSIS` becomes a `Synopsis` section,
and `Subnodes` entries become their keys, with strings as `:headings`.
Comments are kept as SimpleDoc comment lines after the code they followed, and
a raw string inside code is re-spelled as a quoted string, so it cannot close
the new `///`.

The action is offered only when SimpleDoc can say everything the list does. It
is not offered for a page with a `BaseFunction` outside a `SYNOPSIS`, a headline
or usage that is not a string literal, a `Key`, `SeeAlso` or `Subnodes` list
computed by a function such as `apply`, an item name holding `:` or `=>`, or text
that contains `///` or starts a line with `--`.

## Pasting package skeletons { #paste-commands }

Five commands paste the skeletons a new package starts from. They are
commands rather than code actions, so they stay out of the way while you
edit; a file holding nothing but whitespace and comments offers all five as
code actions too, each invoking its command at the cursor.

| Action | Command | Pastes |
| --- | --- | --- |
| **Paste packageTemplate** | `m2-ls.pastePackageTemplate` | SimpleDoc's `packageTemplate`: a whole package with empty fields, named after the file |
| **Paste example package** | `m2-ls.pasteExamplePackage` | `FirstPackage`, the small complete package Macaulay2 ships as its example |
| **Paste docExample** | `m2-ls.pasteDocExample` | SimpleDoc's `docExample`: a filled-in `doc` node using every section |
| **Paste docTemplate** | `m2-ls.pasteDocTemplate` | SimpleDoc's `docTemplate`: a `doc` node with every section left empty |
| **Paste testExample** | `m2-ls.pasteTestExample` | SimpleDoc's `testExample`: a `TEST` holding one assertion |

Send `workspace/executeCommand` with one argument, the cursor receiving the
text in the shape of a `TextDocumentPositionParams`:

```json
{
  "command": "m2-ls.pasteDocTemplate",
  "arguments": [{
    "textDocument": {"uri": "file:///home/user/projects/MyPackage/MyPackage.m2"},
    "position": {"line": 12, "character": 0}
  }]
}
```

The server inserts the text through `workspace/applyEdit` and returns the
client's answer, `{"applied": true}` once the edit is in the buffer. In Neovim
the argument is what `vim.lsp.util.make_position_params` builds:

```lua
vim.lsp.get_clients({ name = "m2-ls", bufnr = 0 })[1]:exec_cmd({
  title = "Paste docTemplate",
  command = "m2-ls.pasteDocTemplate",
  arguments = { vim.lsp.util.make_position_params(0, "utf-16") },
})
```

The skeletons are compiled into the server, so no Macaulay2 installation is
needed. Pasted into `Foo.m2`, the package template reads `newPackage("Foo", …)`,
as a package has to be named after its file.
