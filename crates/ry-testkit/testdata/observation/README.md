# Observed-profile fixtures (#843)

`observed.json` is an observed profile (schema in `docs/facts.md`) for the
R files here. It is written by hand. The non-obvious values (the active
binding in `active.R`, `i` and `acc` in `lengths.R`) were checked in
GNU R 4.6.2. `crates/ry-cli/tests/e2e/observation_fixtures.rs` compares it
with a fresh `ry dump-facts .` export from this directory.

Each file covers one join or vocabulary case:

- `unicode.R`: a two-byte `é` before `function`, so byte offset 15 differs
  from character column 14.
- `same_a/pos.R`, `same_b/pos.R`: the same scope span in two files, with
  different types.
- `null.R`: `NULL` is spelled `null`.
- `exits.R`: an early `return()` (union membership) and an error exit
  (`unmodelled_path`).
- `active.R`: an active binding (`artefact`).
- `lengths.R`: a `nonempty` length and opaque loop variables (`opportunity`).

After editing an R file, update its `source_hash` in `observed.json`.
