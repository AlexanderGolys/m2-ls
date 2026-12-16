# Hover

Rest the cursor on a name and ask "what is this?". Hover answers with the code
the name stands for, a line of tags saying what kind of object it is,
everything known about it, and its documentation — for a library function,
the whole Macaulay2 help page.

Hovering `gb` in `G = gb ideal(x^2, y)` shows:

````markdown
```macaulay2
gb(Ideal) -> GroebnerBasis
```
protected · method function
- **class** `MethodFunctionWithOptions`
- **package** `Core`
- **source** `modules.m2:312`
- **option passing** as a table, methods are `o -> x -> …`
- **options** `Algorithm => …`, `DegreeLimit => …`, `Strategy => …`, …

---

Compute a Gröbner basis

## Description
See Gröbner bases for more information and examples.
…
## Methods
- `gb(Ideal)`
- `gb(Module)`
- `gb(Matrix)`

## Examples
…
````

## What hover knows

The tags say what the object is, in the words
[semantic highlighting](semantic-highlighting.md) colours it by: `type`,
`function`, `method function`, `variable`, `parameter`, `symbol`,
`operator`, `package`, with its algebraic family (`ring`, `module`,
`morphism`, …) and `protected` where that applies. A name your file binds
also says whether it is `local` or `global`, and whether it is a `ring
generator`.

Below them, each known fact on a line of its own, and only those known:

| Field | What it says |
| --- | --- |
| **class** | the class, or the classes the value may have; `↑Ideal` is `Ideal` or a subclass |
| **parent** | the ancestors of a type, its parent first: `HashTable` → `Thing` |
| **package** | the package defining a library object |
| **aliases** | other names of the same object: `json` for `toJSON` |
| **exports** | the packages a package exports |
| **source** | the library file and line defining it |
| **value** | what the program determines it to be: `1024`, `ideal with 2 generators` |
| **ring** | the ring an element lives in, and those it is built over: `R` → `QQ` |
| **same object as** | the object an alias names, as `f = det` makes `f` the library's `det` |
| **assignments** | how many times the file assigns the name |
| **typical value** | what a function returns, unless a method says otherwise |
| **arity** | how many arguments a function takes: `2`, or `any` |
| **dispatch** | what a method function looks its methods up by, as its `Dispatch` option says: `Thing`, `Type`, `{Type, Thing}` |
| **option passing** | how a method function hands options to its methods |
| **options** | the options it takes, with the types or values each accepts: `Strategy => Linear \| Quadratic` |
| **operator forms** | an operator's forms, with the attributes the interpreter gives them: `Binary (Flexible)` |
| **option of**, **option value of** | the functions a symbol is an option, or an option value, of |

Then come the methods of a function, with their codomains: all of them, or,
at a call, those the call may reach.

## The signature your call uses

The first block is not the first method in the documentation — it is the one
*this call* dispatches to. `gb` has methods for `Ideal`, `Module` and `Matrix`;
the argument here is an `Ideal`, so that signature leads. When the argument's
type is only partly known, the remaining candidates follow under
**Also possible for this call**.

The same works for operators. Hovering the `+` of `s = 1 + 2` shows
`ZZ + ZZ -> ZZ`, the operator's documentation, and its forms with whether a
program may install methods on them: `Binary (Flexible)`, `Prefix (Flexible)`.

## Your own code

Local names hover with their defining code and everything the analysis knows
of them:

```m2
R = QQ[x, y]
f = x^2 + y        -- hover f: algebraic · variable · global, class ↑RingElement, ring R → QQ
I = ideal(x, y)    -- hover I: module · variable · global, class ↑Ideal, value ideal with 2 generators
Foo = new Type of HashTable    -- hover Foo: type · global, parent HashTable → Thing
```

A constructor named after a type makes that type whatever it is given, even
when the argument's own type is unknown: `ideal`, `monomialIdeal`,
`matrix`, `module`, `ring`, `monoid`, `net`, `vector` and `complex`. So the
whole chain below is typed:

```m2
R = QQ[x, y, z]
I1 = ideal R_*    -- Ideal
I = I1^3          -- Ideal
Q := R/I          -- QuotientRing
```

The output variables `oo`, `ooo`, `oooo` and `o1`, `o2`, … are typed as the
Macaulay2 REPL would leave them when running the file line by line. Every
top-level input is an output, even when a `;` mutes it, and each `;`-ended
statement takes its own number. A `null` value binds no `oN`. It also leaves
`oo` as it was, though it still moves `oo` to `ooo` and `ooo` to `oooo`:

```m2
1
"a";
null
c = oooo    -- ZZ: null moved 1 from ooo to oooo, and left "a" in oo
d = o3      -- Symbol: null bound nothing to o3
e = o2      -- String: the muted "a" is output 2
f = () -> oo    -- Thing: a function reads oo when it is called
```

Where the inputs determine it, the variables also have a value, which
[inline values](rings.md#computed-values) show: after `3`, `oo + 1` is `4`.

A method function you wrote lists all its installations, with the codomains
they declare or that inference deduces:

```m2
-- Rank of the matrix, or the integer itself.
area = §function.readonly|method§()
area §typeParameter.readonly|Matrix§ := §decorator.readonly|ZZ§ => §parameter.declaration|m§ -> §method.readonly|rank§ §parameter|m§
area §typeParameter.readonly|ZZ§ := §decorator.readonly|ZZ§ => §parameter.declaration|n§ -> §parameter|n§
```

Hovering `area` anywhere shows `area = method()`, its class, `dispatch` and
`option passing`, then **Methods** `area(Matrix) -> ZZ` and
`area(ZZ) -> ZZ`, and below a rule the comment above
the definition, rendered as Markdown — see
[Documentation comments](../beyond/documentation-comments.md). Hovering an
installation line itself pins that installation and lists the others.

Names defined in another file of the workspace hover with the code that
defines them there, what they are there, and their documentation page.

## Fine print

- What is in scope follows source order: a package's names gain hover
  information from the line that imports it on.
- A key such as the `value` in `output.value` is the symbol `value`, not the
  function or a local of that name, so it has no hover.
- Library documentation comes from the downloaded and cached catalog, so it matches the
  Macaulay2 release the catalog was generated from, not necessarily the one you
  have installed.
