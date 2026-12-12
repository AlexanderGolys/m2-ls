# Formatting profiles

A profile is a fixed preset of [formatting](formatting.md) settings, chosen
with `formatting.profile`. There are two, and settings files cannot add
more. Every key a profile leaves alone keeps its default, and every key your
configuration sets wins over the profile.

## `core` { #core }

The default: the layout of the Macaulay2 Core library. Its values are the
`[formatting]` defaults themselves, which this is, verbatim:

```toml
{{#include ../../../src/settings/defaults.toml:formatting}}
```

## `experimental` { #experimental }

A layout tried out beyond the Core library's; its rules may still change
between releases. It sets these keys and keeps every other one from `core`:

```toml
{{#include ../../../src/settings/profiles/experimental.toml}}
```

`profile = "modern"`, its name before 2.13.0, still loads as `experimental`
with a deprecation warning.

A `profile = "experimental"` file thus indents a bracket by four spaces, wraps
lines longer than 100 columns, and spaces lambda parameters like other
commas, `(x, y) ->`.
