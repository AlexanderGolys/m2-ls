# Go to definition and friends

Four jumps, four different questions. In Macaulay2 they genuinely differ: a
name can be assigned many times, and a method function's behavior lives in
installations scattered across files.

```m2
area = §function.readonly|method§()                 -- ① declaration and definition of `area`
area §typeParameter.readonly|Matrix§ := §parameter.declaration|m§ -> §method.readonly|rank§ §parameter|m§
area §typeParameter.readonly|ZZ§ := §parameter.declaration|n§ -> §parameter|n§               -- ③ what `area 3` dispatches to
counter = 0                     -- ② declaration of `counter`
counter = §variable|counter§ + 1           -- ② another definition
r = §method|area§ 3
```

Go to declaration
: Where the name was first bound — for `counter`, the line `counter = 0`. A
  name nothing defines is declared where Macaulay2 first reads it, as it
  becomes a global symbol there.

Go to definition
: Every assignment that defines it: both `counter` lines. For a library name,
  the line in the package source that defines it.

Go to implementation
: The installations a method function dispatches to. On `area` in `area 3`
  it is `area ZZ := …` — the installation for the argument's type — and on
  `area` alone, every installation. Library methods jump to their
  installations in Core and the loaded packages.

Go to type definition
: The definition of the value's type: on `M` after `M = matrix {{1}}`, the
  definition of `Matrix`; on an instance of your own `T = new Type of List`,
  the line defining `T`.

## Across files { #workspace }

The jumps cross into every file the workspace knows: the files open in the
editor, every file they load with `load`, `needs` or `input`, every user
package they import, transitively, and your `init.m2`. Files loaded this way
need not be open. Unsaved buffers take precedence over their file on disk, and
changes made outside the editor are picked up by the file watcher.

On the file name of a `load`, `needs` or `input` call, go to definition opens
the file, found the way `load` finds it; see
[workspace files](workspace-files.md).

Packages follow Macaulay2's visibility rules: a global defined inside a
`newPackage` section belongs to the package; other files see it only if it is
exported.

## Into the Macaulay2 library { #library }

When the library source is available ([setup](../getting-started/installation.md#library-sources-optional)),
definition, declaration, type definition and implementation continue into it:
`gb` jumps to where Core defines it, `Matrix` to its type definition, and
implementation on `det` lists its installations across the loaded packages.
Inside a library file, the package's private names resolve too. A package's
files are read the first time a jump needs them.

A name `importFrom` brings in resolves the same way, exported or not: after
`importFrom_Core {"lprec"}`, definition on `lprec`, or on the `"lprec"` string
itself, jumps to where Core's sources assign it. `exportFrom` imports alike.
The import binds the name, so it is no longer an unbound symbol; its type is
unknown when the catalog does not record it, as for Core's private names.

Definition lookup searches through the package's source files for a binding.
For example, `findSynonyms` resolves to its declaration in `document.m2`;
the call in `syns := findSynonyms s` does not define it. Catalog locations
serve as file hints and are checked against the installed source.

> [!NOTE]
> Functions compiled into the interpreter, such as `apply`, have no Macaulay2
> source. **Go to definition** opens their documentation page instead, at its
> `doc ///` line, when the catalog records one and the documentation sources
> are installed; otherwise it returns nothing rather than a guessed location.
> Source always wins: a name with Macaulay2 code never jumps to its docs.

## Documentation tags

A documentation tag names a help page: a `Key` the page documents, or what a
`TO`, `TOH` or `TO2` link, a `SeeAlso` entry or a `Subnodes` entry points to.
**Go to definition** and **Go to declaration** on a link jump to the `Key` of
the page it links to, in SimpleDoc or hypertext documentation:

```m2
doc ///
Key
  (area, ZZ)
  [area, Scale]
  "Using areas"
Description
  Text
    See @TO (area, ZZ)@, @TO [area, Scale]@ and @TO "Using areas"@.
///
```

Each of the three links jumps to its key above. Pages match by the tag
Macaulay2 files them under, so `TO (area, ZZ)` and `TO (area,ZZ)` name the
same page, and so do `TO area` and `TO "area"`. A tag names a page of the
current package; `"Complexes :: Complexes"` selects a package explicitly.
When no page of the workspace matches, the jump goes to the page in the
library package documenting the tag, when its sources are installed: the
package its qualifier names, or the one defining the documented name. Core
is documented by `Macaulay2Doc`, whose pages lie deeper than the library
index searches, so Core's own pages are usually out of reach.

A name inside a tag keeps navigating as that name: on `area` in
`@TO (area, ZZ)@`, or on a string naming a symbol such as `TO "area"`, the
jump goes to the code defining `area`. The brackets and commas of a method or
option key, a page title, and a name nothing defines navigate as the tag.

## Fine print

- Without library source, jumps into the library return no location; hover,
  signatures and types keep working from the downloaded and cached catalog.
- [`sources.enabled = false`](../getting-started/configuration.md#sources)
  keeps navigation inside your own files.
