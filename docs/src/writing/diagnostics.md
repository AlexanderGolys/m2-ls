# Diagnostics

Documentation examples (`Example`, `CannedExample`, and hypertext `EXAMPLE` code)
do not publish lint diagnostics. They remain analyzed for highlighting and
navigation. Ordinary source and `TEST` blocks still report diagnostics.

Macaulay2 accepts a lot of code that does not do what it says. A misspelled
name becomes a symbol, a method installed with `=` is rejected only when that
line runs, a non-`Boolean` condition fails deep inside a computation. `m2-ls`
reports these while you type, and its messages say what to write instead.

```m2
R = §type.readonly|QQ§[§variable.declaration.algebraic|x0§, §variable.declaration.algebraic|x1§]
--     ^^ hint[S06]: Ring variable `x0` is a multi-character symbol, not an
--        indexed variable; use `x_0` so the generators form one indexed family

g = §function.readonly|method§()
g §type.readonly|ZZ§ = §parameter.declaration|n§ -> §parameter|n§
-- ^ error[E04]: Installing a method on `g` must use `:=`, not `=`: M2 rejects
--   this ("no method for storing values of function g"). Use `:=`.

sizeLabel = §parameter.declaration|L§ -> (
    §variable.declaration|n§ := #§parameter|L§;
    if §variable|n§ then "nonempty" else "empty"
    -- ^ warning[T02]: if condition must have type `Boolean`, but this
    --   expression has type `ZZ`
    )
```

Many diagnostics come with a [code action](code-actions.md) that applies the
fix. The same checks run outside the editor through
[`m2-lint`](../beyond/command-line.md).

## Codes

Every diagnostic has a stable code and a stable name; settings and suppression
comments accept either. The letter says what kind of problem it is:

`X` — structure
: Source that is malformed, or assignments Macaulay2 cannot carry out.

`E` — runtime
: Runtime concerns and design patterns worth reviewing; some are valid code
  with a more idiomatic alternative.

`T` — types
: Type errors found by inference.

`S` — style
: Hints toward idiomatic Macaulay2.

`D` — documentation
: Package documentation Macaulay2 rejects or warns about when installing.

Codes are never reused: a retired diagnostic's code stays retired, so a
setting written for one release never silently means something else in the
next.

## The catalog { #catalog }

| Code | Name | Severity | Reported for |
| --- | --- | --- | --- |
| `X01` | `syntax-error` | error | source the grammar cannot parse, worded by the parser's cause: `x = )` reads "Syntax error: unexpected closing delimiter" |
| `X02` | `missing-node` | error | a delimiter a recovered parse leaves unclosed, naming its closing token: "Missing `)` closing this delimiter" |
| `X03` | `ambiguous-float-member-access` | warning | `L.1`, which is `L` applied to the float `.1`; fix: `L#1` |
| `X04` | `multiple-assignment-targets` | error | a parallel-assignment target that cannot be assigned: `(a, 1) = (2, 3)` |
| `X05` | `colon-equal-part-assignment` | error | `L#0 := 5`; parts are assigned with `=` |
| `X06` | `parallel-assignment-arity` | error | `(a, b) = (1, 2, 3)` |
| `E01` | `install-no-effect` | warning | an installation nothing dispatches to: on a plain function, on a mutable hash table that is no type, the binary `??`, a `<-` method on anything but one non-symbol type, or an operator the interpreter [evaluates itself](#native-operands) for those operands: `ZZ + QQ := …` |
| `E02` | `operator-not-flexible` | error | an installation on an operator users cannot extend: `ZZ === ZZ := …` |
| `E03` | `install-arity` | error | `g(ZZ, ZZ) := (a, b, c) -> a` |
| `E04` | `install-needs-colon-equals` | error | `g ZZ = n -> n`; installations use `:=` |
| `E06` | `protect-computed-symbol` | warning | `protect getSymbol "x"`, protecting a value known only at run time |
| `E08` | `invalid-control-transfer` | error | `return`, `break` or `continue` outside the function or loop it needs |
| `E09` | `explicit-install-required` | error | `(x <- ZZ) := …`; `<-` is overloaded only through `installMethod` |
| `E11` | `install-option-form` | error | an installed function whose shape does not match how the method passes options |
| `E12` | `install-unreachable-options` | warning | `{Limit => 1} >> o -> …` installed on a method without options, so the defaults always apply |
| `E13` | `protected-assignment` | error | assigning to a protected indexed symbol, such as `ZZ = 7`; local shadows remain assignable, and [library code](../getting-started/inline-directives.md#primary-code) may define them |
| `E14` | `ring-index-out-of-bounds` | error | a subscript past the variables of a ring the program writes out: `A_2` after `A = QQ[a, b_1]` |
| `E15` | `ring-variable-not-found` | error | a lookup by name of a variable the ring lacks: `"b"_A`, `b_2_A`; see [Rings](../reading/rings.md#diagnostics) |
| `E16` | `unknown-option` | error | an option name the called function does not accept, which Macaulay2 rejects: `f(1, Verbos => true)`; fix: the closest accepted name |
| `E17` | `unloadable-file` | warning | a `load`/`needs`/`input` name `load` cannot run: no file where it looks, a directory, a file it may not read, or an empty name: `load "no-such-file.m2"`; see [Workspace files](../navigating/workspace-files.md#unloadable) |
| `E18` | `unavailable-init-file` | warning | an [`initFile` directive](../getting-started/inline-directives.md#init-file) naming a file that cannot be read: `-- m2-ls: initFile no-such-init.m2`; the file starts without an init file |
| `E19` | `manual-type-dispatch` | warning | three or more `instance` tests of the same function parameter anywhere in its body; consider method specializations |
| `E20` | `list-record-shape` | warning | a list-family `instance` check combined with a fixed length above one; consider a hash-table-based record type |
| `E21` | `float-key` | error | a floating-point key or index, including a key inferred to have floating-point type; approximate equality makes lookup unreliable |
| `E22` | `unresolved-value` | error | an unbound installation domain or indexed receiver, slots where a symbol is never a value; declare or explicitly import the value |
| `E23` | `matrix-shape-mismatch` | error | a sum, difference or product of matrices written out whose dimensions cannot combine: `A * A` for a 2×3 `A` |
| `E24` | `division-by-zero` | error | a number divided by an exact zero written out: `1/0`, `1.5/0`; `1/0.` is valid and gives infinity |
| `E25` | `package-rebinding` | error | assigning to a package's name, such as `Core = 3`: Macaulay2 accepts it, after which `package` returns `null` for everything the package defines |
| `E26` | `library-global-value` | error | giving a library setting Macaulay2 lets you rebind a value it cannot hold: another class than it holds, `allowableThreads = matrix {{1}}`, or an integer outside its accepted range, `allowableThreads = 0` |
| `E28` | `install-domain-refused` | error | an installation domain that is no mutable hash table, such as a number, a string or a module; install it for a type |
| `E29` | `binary-method-dispatch` | warning | `method(Binary => true, Dispatch => …)`: a binary method dispatches each pair of arguments on their classes and ignores `Dispatch`, except `Dispatch => Type`, which looks the arguments up as types themselves |
| `E30` | `binary-method-options` | error | `method(Binary => true, Options => …)`: Macaulay2 spreads a single `Array` or other `VisibleList` argument into the call's arguments, so `f [1, 2]` runs `f(1, 2)` and `f []` finds no method, and `methodOptions` reports no options; drop `Binary` or `Options` |
| `E31` | `method-lookup-arity` | warning | an installation of more types than the method's calls look up: `f(ZZ, ZZ) := …` on `f = method(Dispatch => Thing)` or `Dispatch => Type`, which takes the one sequence `(a, b)`, or `f(ZZ, ZZ, ZZ) := …` on a `Binary => true` method, whose calls fold pairwise; declare `Dispatch` as a list, or install for two types |
| `E32` | `dispatch-argument-not-type` | error | `h(1, 1)` with `h = method(Dispatch => {Type})`: an argument the method looks up by itself, rather than by its class, must be a type |
| `E33` | `new-operand-not-hash-table` | error | a class or `of` parent of `new` known to be no hash table, which Macaulay2 refuses: `new 3`, `new Type of "s"`, or `new A of E` with `E` unbound, the symbol it spells |
| `E34` | `unreachable-code` | warning | code after an expression that always leaves: `print n` in `(return n; print n)`, or anything after a `while true do …` holding no `break` |
| `E35` | `abandoned-operation` | warning | an operation whose operand always leaves before its value is used: `total := return n`, `1 + error "no"` |
| `E36` | `loop-never-repeats` | warning | a loop whose body always leaves on its first iteration: `for x in L do return x` |
| `E37` | `export-shadows-prelude` | error | an `export` or `exportMutable` of a name a preloaded package exports, such as Core's `ideal`, which it replaces in every session loading the package |
| `E38` | `export-shadows-package` | warning | an `export` or `exportMutable` of a name a popular package exports, such as Graphs' `graph`; a session loading both reaches only one of them |
| `E39` | `single-letter-export-refused` | error | an `export` or `exportMutable` of an ASCII letter by its own name, `export {"x"}`, which Macaulay2 refuses, stopping the package load |
| `E40` | `method-positional-argument` | error | a `method(...)` call given an argument that is no option, as `method(Dispatch => Thing, a)`; `method` takes options only |
| `T01` | `parallel-assignment-type` | error | `(a, b) = 5` |
| `T02` | `condition-type` | warning | an `if` or `while` condition known not to be `Boolean` |
| `T03` | `install-codomain-missing` | hint | an installation other than `new` without a codomain that inference can deduce; fix: insert `ZZ =>`, or `TypicalValue => ZZ` in the `method(...)` when every installation returns `ZZ` |
| `T04` | `install-codomain-mismatch` | warning | a declared codomain contradicting the inferred result: `g ZZ := String => n -> n + 1` |
| `T05` | `call-domain-mismatch` | warning | no known method of the called function, which it names, can accept the inferred argument types, or no method of an operator its operand types: `"(" \| dir` with an unbound `dir`, a `Symbol`. An unbound name catalog packages export, such as `graph` without Graphs loaded, is said to be imported from them, with an import of each as a quick fix. It marks the operator with the values beside it and names the operands that are names; uncertain matches remain valid. A library method counts the methods the file installs on it like those of its own methods: after `value Foo := x -> x#"value"`, `value` accepts a `Foo`. A method another workspace file declares is not checked, as the files may install further methods on it. A call in a function body runs when the function is called, so it may reach methods installed below it |
| `T07` | `call-arity-mismatch` | warning | a fixed-parameter source lambda called with the wrong argument count; computed sequences of unknown length remain unchecked |
| `T06` | `option-value-mismatch` | warning | an option value of none of the documented types, or a symbol outside the values the option accepts |
| `S01` | `option-key-convention` | hint | an option name or unbound symbol value that does not use PascalCase in an option declaration or a call |
| `S02` | `unused-binding` | warning | a local that is never read |
| `S03` | `redundant-control-parentheses` | hint | parentheses the keyword already delimits: `if (n > 0) then`, but not `new T from (k => v)`, which without them is `(new T from k) => v` |
| `S04` | `prefer-coalescence` | hint | a null test `??` says directly, including conditional chains assigning the same variable |
| `S05` | `unnecessary-null-branch` | hint | an `if` with a removable `null` branch |
| `S06` | `ring-variable-naming` | hint | a multi-character ring variable such as `x0` instead of `x_0` |
| `S07` | `shared-method-codomain` | hint | at least five method installations, with more than 75% explicitly annotating the same result type; consider declaring a shared `TypicalValue` |
| `S08` | `naming-convention` | hint | a type name outside PascalCase or uppercase |
| `S09` | `bound-option-key` | warning | an option key whose existing source binding is evaluated instead of supplying the name as a symbol; bound values are allowed |
| `S10` | `constructor-typical-value` | hint | a source-owned constructor for a source-owned type missing that global typical value, or an installation annotating a result outside that type family |
| `S11` | `null-return-guard` | hint | an unused `if x === null then return y` guard expressible as `x ?? return y` |
| `S12` | `mapped-composition` | hint | `apply(rows, x -> f(g(x)))` expressible as `rows / f @@ g`, and `apply(rows, x -> f x#0)` as `rows / f @@ first` |
| `S13` | `redundant-boolean-comparison` | hint | a known Boolean strictly compared with `true` or `false` |
| `S34` | `decided-boolean-operand` | hint | an `and` or `or` with an operand whose value the program decides, by a value or by a type: `instance(e, Expression) and f e` where `e` is an `Expression` |
| `S15` | `simplifiable-try` | hint | a `try` with a repeated success value or redundant `null` fallback |
| `S33` | `redundant-coalesced-try` | hint | `(try f x) ?? y` expressible as `f x ?? y`, since `??` already turns an error on its left into the fallback |
| `S16` | `simplifiable-if-condition` | hint | an `if` condition with an invertible comparison or cancellable double negation |
| `S17` | `flattenable-if-chain` | hint | nested conditionals that can become an `else if` chain |
| `S18` | `partial-application-lambda` | hint | `y -> f(x, y)` expressible as `f_x`, with a fixed symbol as the first argument |
| `S19` | `self-initializing-constructor` | hint | `new T from value` expressible as `T value` for a known `SelfInitializingType` |
| `S20` | `header-constructor` | hint | `new T from values` expressible as `T values` for a known `HeaderType`, with List or Sequence input |
| `S21` | `wrapper-constructor` | hint | `new T from values` expressible as `T values` for a known `WrapperType`, with List or Sequence input |
| `S22` | `predicate-typical-value` | warning | a predicate (`is` and an uppercase letter, as in `isPrime`) whose `method()` declaration does not set `TypicalValue => Boolean`, or an installation of one that annotates another result type |
| `S23` | `predicate-function-closure` | hint | a predicate defined as a function closure rather than as a method |
| `S24` | `inline-null-binding` | hint | `v := e; if v =!= null then y = v else y = w` expressible as `y = e ?? w`, dropping the local |
| `S32` | `error-catching-rewrite` | hint | a `??` rewrite of `S04`, `S11` or `S24` whose tested value may fail, which `??` would turn into the fallback; only with [`errorCatchingRewrites`](../getting-started/configuration.md#diagnostics) |
| `S25` | `prefer-augmented-assignment` | hint | `prefix = prefix \| "X"` expressible as `prefix \|= "X"`, for a symbol target and an operator with an augmented form |
| `S26` | `constant-condition` | hint | an `if` or `while` condition with one value, as `if 2^10 > 1000` or, in a method on `ZZ`, `if instance(n, Number)`, so one branch never runs; a bare `true` or `false` is left alone |
| `S27` | `redundant-method-codomain` | hint | an installation annotation repeats its method declaration’s `TypicalValue`, or the type the installed composition `f @@ g` returns as `f` does; fix: remove the annotation and inherit the default |
| `S28` | `composed-lambda` | hint | `x -> foo bar x` expressible as `foo @@ bar`, with named unary functions; `x -> foo x#0` as `foo @@ first` |
| `S29` | `prefer-for-loop` | hint | a local counter initialized before a `while`, incremented once per iteration, and unused outside the loop |
| `S30` | `redundant-for-start` | hint | an explicit `from 0` clause, the default start of a numeric `for` loop |
| `S38` | `forwarding-lambda` | hint | `toString T := x -> f x` expressible as `toString T := f`, for a method installation whose function is already bound where the lambda is written |
| `S35` | `prefer-first` | hint | `L#0` expressible as `first L`; a subject the same statement indexes further keeps its index, as in `(a, b) = (y#0, y#1)`, as do an assignment target and a hash table, whose `h#0` looks up the key `0` |
| `S36` | `prefer-import-from` | hint | `precedence := value Core#"private dictionary"#"precedence"` expressible as `importFrom_Core {"precedence"}`, which makes the symbol itself visible; only a statement of its own, since an import inside a function body comes after its names are resolved |
| `S37` | `single-letter-export` | warning | a single-letter export Macaulay2 lets through, a synonym `"t" => "temperature"` or a non-ASCII letter, which takes the name sessions give their ring variables and locals |
| `D01` | `unknown-documentation-section` | error | a SimpleDoc keyword or `document` option that does not exist there |
| `D02` | `malformed-documentation` | error | documentation SimpleDoc or `document` rejects: a repeated section, a multi-line headline, `Inputs` without `Usage`, … |
| `D03` | `missing-documentation-key` | error | a documentation page without a `Key` |
| `D04` | `long-headline` | warning | a headline over 100 characters |
| `D05` | `undefined-documentation-key` | error | a key, `@TO@` link or `SeeAlso` entry nothing defines — `endPackage` would reject it; a name the package exports counts as defined |
| `D06` | `duplicate-documentation` | error | a key documented twice, or both documented and listed in `undocumented` |
| `D07` | `undocumented-export` | warning | a public export without a direct documentation key in its package, including loaded files |
| `D08` | `documentation-outside-package` | error | documentation after `endPackage`, where no package can hold it |
| `D09` | `documentation-before-begin` | error | `doc` before `beginDocumentation()`, which is what loads it |

`S29` suggests a `for` loop for a counter such as:

```m2
scanText = text -> (
    i := 0;
    while i < #text do (print text#i; i += 1)
)
```

Use `for i to #text - 1 do print text#i`, omitting the explicit initializer
and increment. `for` starts at zero by default and its `to` bound is inclusive;
`i <= #text` therefore becomes `for i to #text do`. A nonzero start retains a
`from` clause. The hint accepts literal integer bounds and collection lengths,
and skips loops that directly write to the collection whose length supplies the bound.
This is an advisory hint without an automatic fix. It accepts `i += 1` and
`i = i + 1` as final increments, and skips loops
that otherwise change the counter, use it outside the loop, execute `continue`,
or create closures that could expose the counter beyond its new scope.

`S30` flags an explicit `from 0` in a numeric `for` loop. Its **Omit `from 0`**
quick fix turns `for i from 0 to #text - 1 do …` into
`for i to #text - 1 do …`, preserving header comments, bounds, and conditions.

`D07` checks every `export` and `exportMutable` item, including exports in
package fragments, even before you call `beginDocumentation()`. A direct `Key`
for the public name in `document` or SimpleDoc satisfies the check; a method key
such as `(f, ZZ)` or an option key such as `[f, Limit]` does not document `f`
itself. Documentation in files loaded by the package counts, while pages in
unrelated files or other packages do not. Use `undocumented {name}` in the
package or its loaded documentation to exempt an intentionally undocumented item.

`E37`, `E38`, `E39` and `S37` check the names the same items make public. `export "f"`
creates a new symbol `f` in the package, and every session loading the package
finds it before the symbols of the packages loaded earlier, so a name another
package exports is taken from that package. Forwarding another package's
symbol is the work of `exportFrom`, so such an export is always a mistake:

```m2
newPackage "P"
export {"ideal", "graph", "x"}   -- E37: Core's ideal; E38: Graphs' graph; E39
exportMutable {"t" => "temperature"}   -- S37: a synonym takes the letter too
```

To add methods to a preloaded function, install them on it without exporting
its name. `E37` checks against the packages a session preloads, `E38` against a
fixed list of widely used packages, such as Graphs, Posets, Schubert2 and
NormalToricVarieties. A package is never checked against its own catalog
entry, so the source of a distributed package raises nothing for its own names.
Macaulay2 itself refuses an ASCII letter exported by its own name, so `E39` is an
error; the synonym form and other letters load, and `S37` warns about them.

Unused bindings are also tagged *unnecessary*, which most editors render by
fading the name rather than underlining it.

## The installation checks { #installations }

The `E` rules around method installation are the ones that save the most
debugging, because Macaulay2 itself fails late or not at all:

```m2
f = §parameter.declaration|x§ -> §parameter|x§
f §typeParameter.readonly|ZZ§ := §parameter.declaration|n§ -> §parameter|n§
-- E01: Installing a method on `f` has no effect: `f` is not a method function.
--      Define it with `f = method()` to make method installations take effect.

opts = §function.readonly|method§(§enumMember.option.readonly|Options§ => {§enumMember.option.readonly|Limit§ => 1})
opts §typeParameter.readonly|QQ§ := {} >> §parameter.declaration|o§ -> §parameter.declaration|x§ -> §parameter|x§
-- E11: `opts` passes its options as a table to the installed function, so a
--      function declaring options with `>>` never receives them and the call
--      fails. Install `o -> x -> …`.

plain = §function.readonly|method§()
plain §typeParameter.readonly|ZZ§ := {§enumMember.option.readonly|Limit§ => 1} >> §parameter.declaration|o§ -> §parameter.declaration|n§ -> §parameter|n§
-- E12: `plain` has no options, so calls cannot pass any and the defaults
--      declared with `>>` always apply.
```

### Operators the interpreter evaluates itself { #native-operands }

`E01` also covers installations that Macaulay2 accepts, lists in `methods`, and
never calls. Before it looks up any method, the interpreter computes some
operator calls on native values directly, so a method installed for exactly
those operand classes is dead:

| Operator | Operand classes the interpreter handles itself |
| --- | --- |
| `+ - * /` | any two of `ZZ QQ RR RRi CC CCi` |
| `^` | the same pairs, except `CC ^ RRi` |
| `==` | the same pairs, except `CC == RRi`; any real interval on the left; two Booleans, symbols, strings or nets |
| `?` | most number pairs (`CCi` never on the left), any real interval on the left; strings and nets, symbols, `null` |
| `//` `..` `..<` | two integers |
| `and` `or` | two Booleans |
| unary `-` `+` | a native number |
| `not`, prefix `??` | a Boolean, `null` |

The binary `??` and `<-` are the other two dead installations, with their own
messages. Everything else dispatches normally: ring elements of polynomial
rings, matrices, ideals, lists, your own types, and every other operator
(`**`, `%`, `|`, `<<`, `_`, …). Installing for `Number` or another ancestor
works too, since only the exact native pair is answered first. The fix is a
type of your own, for example a wrapper around the value. The table is checked
against the real interpreter by the probe in `tests/native_dispatch`.

`S24` is the neighbour of `S04` for the pattern with an intermediate local. It
reports the binding and the conditional together and is not reported twice by
`S04`.

### Rewrites that catch errors { #error-catching }

`??` also falls back when its left side raises an error. `S04`, `S11` and
`S24` are therefore reported only where the tested value cannot fail: a
symbol, or a value under a bare `try`. Any other value, such as `h.Text` or
`f x`, is reported as `S32` instead, and only when
[`diagnostics.errorCatchingRewrites`](../getting-started/configuration.md#diagnostics)
is on:

```m2
render = h -> if h.Text =!= null then h.Text else "..."
```

With the setting on, the hint offers `h.Text ?? "..."`. The original fails
when `h` has no key `Text`, while the rewrite yields `"..."`. That is fine
when every `h` carries the key (with `null` meaning absent), but it can hide
a bug otherwise.

Where a finding points at another place — `f` defined as a plain function on
an earlier line — the diagnostic carries it as related information, which
editors show as a clickable note.

## Naming, options, and constructors { #naming }

`S08` checks that type names use PascalCase or uppercase. Function and local names are free, since rings, modules and
other mathematical objects keep the names their notation gives them. Function
parameters, ring generators and ordinary global values are also outside this
check. Leading underscores are allowed, and so are the primes and `$` that
Macaulay2 lets a name continue with: `Token'` is PascalCase.

```m2
convert = §parameter.declaration|T§ -> §parameter.declaration|value§ -> new §parameter|T§ from §parameter|value§
```

Option names and unbound symbolic defaults use PascalCase (`S01`), both where
options are declared and where they are passed to a call:

```m2
render = §function.readonly|method§(§enumMember.option.readonly|Options§ => {§property.option.readonly|Layout§ => §variable|Compact§})
```

A source-bound option key produces `S09`: its value would be evaluated instead
of supplying the key as a symbol. A bound default value is allowed:

```m2
defaultLimit = 10
render = §function.readonly|method§(§enumMember.option.readonly|Options§ => {§enumMember.option.readonly|Limit§ => §variable|defaultLimit§})
```

Ordinary hash-table entries are not option declarations. `S01` leaves known
library symbols and bound values alone.

`S10` checks constructors and conversions you declare for your own types:
`widget` and `toWidget` for `Widget`. Declare `TypicalValue => Widget`
globally on `method(...)`. Individual installations may narrow that result
to a subtype of `Widget`; unrelated result types are reported. Calling an
existing constructor does not trigger this rule:

```m2
Widget = new §type.readonly|Type§ of §type.readonly|HashTable§
toWidget = §function.readonly|method§(§enumMember.option.readonly|TypicalValue§ => §type|Widget§)
toWidget §typeParameter.readonly|ZZ§ := §parameter.declaration|n§ -> new §type|Widget§ from {§property.option|"value"§ => §parameter|n§}
```

## Floating-point keys { #float-keys }

`E21` reports floating-point keys in pairs and indexed access with `#` or
`#?`. This includes a key whose inferred type is floating point, even when
the literal is assigned on another line:

```m2
key = 1.5
table#§variable|key§
```

Use exact values or another stable identifier for keys. A floating-point value
stored under a key is allowed, as in `hashTable {Weight => 1.5}`.

## Code that never runs { #divergence }

An expression *diverges* when it can never hand its value on: `return`,
`break`, `continue` and `throw` always leave, a call of `error` or `exit`
never comes back, and a loop without end never finishes. An `if` diverges
when both branches do. Three diagnostics report what a diverging expression
keeps from running.

```m2
f = n -> (
    if n < 0 then error "negative" else return n;
    print n;                 -- E34: never runs
    )
g = n -> (total := return n; total)      -- E35: the assignment never happens
h = L -> for x in L do return x          -- E36: the loop never repeats
```

`E34` fades the statements after the diverging one. `E35` marks an operation
waiting for a value that never arrives, which usually means a misplaced
keyword, as in `message = (false, error "…")`. `E36` marks a loop whose body
always leaves on the first iteration, unless a `continue` inside it starts
another one. Each points at the expression that leaves.

Only exits written in the code count. The fallback of a `try` stays reachable
because anything may fail, `x or error "…"` is left alone because `or` may
skip its right side, and `catch` and `trap` receive what they are for. A loop
counts as endless when it is `while true` or a `for` without an upper bound
or `when`, and no `break` is written anywhere inside it.

## Silencing a diagnostic { #suppression }

Settings turn rules off everywhere
([`diagnostics.disabled`](../getting-started/configuration.md#diagnostics)).
For one place, write a directive comment in the file:

```m2
-- m2-ls: disable S04 unused-binding
-- m2-ls: disable-next-line ring-variable-naming
R = §type.readonly|QQ§[§variable.declaration.algebraic|x0§, §variable.declaration.algebraic|x1§]
```

`-- m2-ls: disable …`
: Silences the listed rules in the whole file, wherever the comment stands.

`-- m2-ls: disable-next-line …`
: Silences them in the expression on the following line, on every line it
  spans; stacked directives all apply to the expression below the stack.

Rules are named by code or name, as in the settings; a directive that names
none silences every rule. You rarely need to type these:
every diagnostic offers **Disable … on this line** and **Disable … in this
file** as [code actions](code-actions.md#suppression).

See the [complete inline directive reference](../getting-started/inline-directives.md)
for separators, unknown selectors, blank lines, cumulative scope, limitations,
and the separate `primaryCode` analysis property.

## Fine print

- Diagnostics are recomputed on every change and published for the version of
  the document they were computed from.
- Type diagnostics fire only on what inference can prove. A condition whose
  type is unknown is not reported; one known to be `ZZ` is.
- Documentation rules (`D`) apply to `doc ///…///` strings and `document {…}`
  calls in package files.

### Prefer method dispatch for class-specific behavior

`E19` highlights the third `instance` test of the same function parameter
anywhere in its body. Checks in compound conditions, nested expressions, and
separate statements all count:

```m2
renderLabel = §parameter.declaration|x§ -> if §function.defaultLibrary.readonly|instance§(§parameter|x§, §type.readonly|String§) then §parameter|x§
    else if instance(x, ZZ) then toString x
    else if instance(x, List) then toString x
    else "other"
```

Separate method specializations keep each class's behavior together and let new
classes extend the operation:

```m2
renderLabel = §function.readonly|method§()
renderLabel §typeParameter.readonly|String§ := §decorator.readonly|String§ => §parameter.declaration|x§ -> §parameter|x§
renderLabel §typeParameter.readonly|ZZ§ := §decorator.readonly|String§ => §parameter.declaration|x§ -> §method.readonly|toString§ §parameter|x§
renderLabel §typeParameter.readonly|List§ := §decorator.readonly|String§ => §parameter.declaration|x§ -> §method.readonly|toString§ §parameter|x§
renderLabel §typeParameter.readonly|Thing§ := §decorator.readonly|String§ => §parameter.declaration|x§ -> "other"
```

This warning is advisory. Review inheritance and branch order before changing a
chain: methods choose the most specific domain, whereas a chain chooses the first
matching test. Repeated tests of the same class, negated tests, and validation
guards count toward the threshold, as do tests with computed class expressions.
Only a direct reference to a function parameter as the first argument counts;
tests of globals, locally derived values, or computed subjects such as `x#0`
do not. Shadowed `instance` functions are excluded. Each parameter is counted
independently using its binding, so parameters with the same name in separate
functions do not combine. A closure testing an enclosing function's parameter
contributes to that parameter's count. Each parameter receives at most one warning.

### Prefer named fields for records

`E20` suggests a hash-table-based type when a condition checks both list
membership and a fixed multi-field length:

```m2
if not §function.defaultLibrary.readonly|instance§(§variable|task§, §type.readonly|VisibleList§) or #§variable|task§ != 2 then
    §function.defaultLibrary.readonly|error§ "task needs two fields"
```

A fixed number of positional entries can indicate a record whose fields would
be clearer with names. Consider making a struct-like type based on hash tables
instead of a list. This is advisory: fixed-length lists can also represent
legitimate mathematical or external data formats.

The check recognizes `List`, `BasicList`, and `VisibleList`, combined through
`and` or `or`, including negated tests. Length comparisons must use `==` or `!=`
and an integer literal greater than one, in either operand order. Both tests
must refer to the same written subject. Subjects can be parameters, local or
global values, or expressions such as `task#0`. Tests of lengths zero or one,
variable lengths, ordering comparisons, and unrelated subjects stay quiet.

### Share a method's usual result type

`S07` suggests setting `TypicalValue` in a locally created method's declaration
when at least five effective installations exist and more than three quarters
explicitly annotate the same codomain. For example, four `String` annotations
out of five installations qualify; six out of eight do not.

```m2
renderLabel = §function.readonly|method§(§enumMember.option.readonly|TypicalValue§ => §type.readonly|String§, §enumMember.option.readonly|Options§ => {§property.option|Width§ => 80})
```

Its quick fix writes the option into a bracketed `method(...)` call, keeping
the declaration's existing options; `S27` then offers to remove each
annotation the option has made redundant. Keep differing per-method codomain
annotations. Those annotations override the shared typical value. Unannotated
installations count toward the total but not toward the annotated majority.
Inferred codomains do not count as explicit annotations. Reinstalling a domain
counts only its effective installation. A declaration already specifying a
`TypicalValue` receives no hint. This whole-document hint is refreshed on save.

## Resolved values and symbolic names

`E22` requires a definition where no symbol can stand: the receiver of indexed
access, or a domain an installation dispatches on. The class and the `of` parent
of `new` must be hash tables, so `E33` reports an unbound name there, the
symbol it spells, as it reports `new 3` or `new Type of "s"`.
Elsewhere an unbound name is the symbol it spells, which the type checks judge:
`g 3` applies a symbol, for which `T05` finds no method, and `if done then`
tests one, which `T02` reports as no `Boolean`. A
misspelled domain, as in `net Mistyped := x -> x` or `Mistyped + ZZ := …`,
evaluates to the symbol it spells, on which Macaulay2 refuses to install
anything. Parameters and declared values remain valid even when their types are
unknown. Option keys, enum-like symbols, and quoted symbols do not become
missing-value errors.

A bound domain must be a type. Macaulay2 records the method in each domain, so
it refuses with `E28` anything but a mutable hash table: a number, a string, or
an immutable table such as a module, which is an instance of `ImmutableType`.
A mutable table that is no type takes the method, but `E01` warns that no call
ever reaches it: a call looks in the class of each argument, and `new` makes
instances of types only.

```m2
f = method()
M = ZZ^2
f M := v -> v                 -- E28: a Module is an immutable table
f Module := v -> v            -- the type Module takes it
m = new MutableHashTable
f m := v -> v                 -- E01: no value has m as its class
```

Package fragments use their declared package's include order, rather than an
arbitrary caller's globals. See [package context](../navigating/workspace-files.md#package-context).
An unresolved use is an error even though the runtime can initially represent
an unknown name as a Symbol.

`S27` removes a repeated installation annotation. For example, after
`specNet = method(Dispatch => Thing, TypicalValue => SpecNet)`, the installation
`specNet SpecNet := SpecNet => identity` can be simplified to
`specNet SpecNet := identity`. Differing annotations remain as overrides.
The same hint fires on `net Rod := Net => net @@ rodOutline`, whose composition
already returns what `net` does. The removal fix preserves the implementation and retains annotations containing comments.
