# Development

```sh
nix develop
cargo test                      # unit tests, including the spec check
cargo clippy --all-targets -- -D warnings
cargo fmt --check
cargo deny check
node --test tests/web/*.test.mjs        # web console unit tests, no npm packages
nix flake check --option allow-import-from-derivation true   # package, inventory API, MCP test (on a build host)
```

The `hydraJobs` output imports from a derivation, so a plain `nix flake check`
stops before it builds the checks; the option lets it continue. Run it on a
build host, not on a laptop.

## The web console

`src/web/app.js` is the entry module; the rest of the console is in
`src/web/modules/` (`state`, `dom`, `format`, `channel`, `rowcache`, `views`, `detail`,
`logs`, `forms`, `palette`, `term`, `net`) and is served as `/assets/modules/`.
A new module goes into the `MODULES` table in `src/server/web.rs` and the
service worker's cache list. `format.js`, `channel.js` and `rowcache.js` stay free of the
DOM so `tests/web/` can import them under Node.

## The command spec

`src/text/spec.txt` lists every action, flag and value set; the shell
completions read it through `rworker __spec`. Value sets named on its
`dynamic` line (topics, agents, agent ids) are completed from the cached
worker list through `rworker __values SET`; the `-re` sets are regex
filters and get escaped values.

The completion scripts (`src/completions/`) are compiled into the binary
and printed by `rworker completions zsh|bash`; the Nix package installs
what the built binary prints. A unit test checks every flag they name
against the spec. A unit test checks that the
spec, the dispatch and the per-action help (`src/text/help-*.txt`) list the
same actions and flags, so a new flag needs all three.

## Inventory API smoke test

The flake checks shared inventory refreshes, ETags and snapshot age against
fake providers. Run the same test against a development build with:

```sh
cargo build
python3 tests/server-parity/inventory-cache.py target/debug/rworker
```
