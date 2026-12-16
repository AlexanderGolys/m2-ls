# Known limitations

The server is useful precisely because it does not need to execute a file, but
that also sets its boundary.

- **Dynamic results may stay unknown.** Code that constructs names, methods, or
  values at runtime can escape what an editor can prove from the source.
- **Completion is intentionally sparse.** A broad expression position produces
  no giant global list. Type a narrowing prefix or use a context such as
  `new`, a package import, or an option argument.
- **The library catalog is a snapshot.** Custom packages and objects from a
  different Macaulay2 installation may have less complete documentation,
  signatures, types, or completion.
- **Library source is optional.** Jumps into Core and package files need their
  source, found next to `M2` or configured in `sources.packagePaths`; without it, the
  rest of the package knowledge remains available. Functions compiled into
  Macaulay2 have no source definition, so jumps to them return nothing.
  A documentation link into the library reaches a page only within the first
  128 files of the package's load sequence: most of `Macaulay2Doc`, which
  documents Core, lies beyond them.
- **Discovery and visibility differ.** The server indexes the repository `.m2`
  files below the editor's workspace roots nearest to the files you open (up
  to `workspace.indexFileLimit`), alongside explicit dependencies and
  initialization files. A definition in an unrelated file does not enter your
  environment. Package fragments inherit earlier loader bindings and the
  packages their loaders import before the `load`, so a documentation file
  loaded after `beginDocumentation()` knows `TO`, `UL` and the rest of `Text`;
  ordinary fragments need explicit dependencies. The sources of an installed
  package, such as Macaulay2's own `Macaulay2Doc`, are analyzed without their
  package's environment. Computed imports and contradictory package contexts
  may leave a value unresolved.
- **Other files see an edit when it is saved.** While you type, only the
  edited statement and the statements after it are analyzed again; the
  statements above it, function bodies included, and the files linked with
  the buffer pick the edit up on save. See
  [when other files see an edit](navigating/workspace-files.md#updates).
- **Incomplete syntax reduces context.** While a construct is half typed, some
  semantic features may temporarily disappear and return when its shape is
  recognizable again.
- **Uncommon method forms are still uneven.** Very elaborate installation and
  assignment patterns may receive only partial analysis.
- **Formatting is document-wide.** Review the result in files that intentionally
  use highly unusual visual layout. A multi-line `else if` chain on the right
  of `:=` inside a block is currently indented unevenly.

These are conservative failures: the usual outcome is missing information, not
a fabricated destination or type.
