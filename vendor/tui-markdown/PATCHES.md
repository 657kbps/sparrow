# Local Patches

This directory is a vendored copy of `tui-markdown` 0.3.10 (upstream: <https://github.com/joshka/tui-markdown>, dual-licensed under `MIT OR Apache-2.0`; see `LICENSE-MIT` and `LICENSE-APACHE`), referenced from the root `Cargo.toml` via `[patch.crates-io]`. Upstream hardcodes syntect's built-in 75-syntax set with no injection hook, so this fork carries two minimal local patches: `Options::syntax_set` and table body row separators.

## Upstream Status

- **Upstream PRs**: Neither patch has been submitted upstream yet; both are maintained locally in this repository.
- **Upgrade impact**: `tui-markdown` version bumps must be synchronized manually against `vendor/tui-markdown/` until equivalent syntax-set injection and table row separator options are available upstream.

## `Options::syntax_set`

- `src/options.rs`: Adds `syntax_set: Option<&'static SyntaxSet>`, `Options::syntax_set`, and `Options::selected_syntax_set`.
- `src/renderer/mod.rs`: Passes the configured syntax set through to `TextWriter`.
- `src/renderer/code.rs`: Uses the configured syntax set in `set_code_highlighter` and `push_highlighted_text`, falling back to syntect's built-in `SYNTAX_SET` when `None`.

Sparrow constructs its syntax set once at startup and shares it for the process lifetime, so `&'static SyntaxSet` avoids extra lifetimes or allocations. Supporting caller-owned temporary syntax sets later would require borrowing or owning the set on `Options`.

## Table Body Row Separators

- `src/renderer/table.rs`: Updates `TableBuilder::render` to insert a `SEPARATOR` line (`├┼┤`, formerly `HEADER_SEPARATOR`) after each logical body row while ending the final row with the bottom border without duplicate lines. Wrapped lines within the same logical row remain in one block.
- Separators reuse `StyleSheet::table_border`, matching the header separator and outer table borders.

## Re-syncing Upstream

When upgrading `tui-markdown`, overlay the published crate over this directory and re-apply the two patches above:

```bash
version=0.3.10
curl -L "https://static.crates.io/crates/tui-markdown/tui-markdown-$version.crate" | tar -xz
cp -r "tui-markdown-$version/src" vendor/tui-markdown/
cp "tui-markdown-$version/README.md" "tui-markdown-$version/CHANGELOG.md" vendor/tui-markdown/
sed '1,10d' "tui-markdown-$version/Cargo.toml" > vendor/tui-markdown/Cargo.toml
```

The published `.crate` tarball prepends a 10-line Cargo-generated header to `Cargo.toml`, which `sed` strips above. Fetch `LICENSE-MIT` and `LICENSE-APACHE` from the upstream repository if they change, update the version in the root `Cargo.toml`, and run `cargo test --locked`.
