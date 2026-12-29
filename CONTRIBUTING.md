# Contributing to ASB

Keep ASB focused on local Codex and Claude Desktop Code chats. Use existing patterns and system APIs. ASB is a Rust program; the source is in `rust/`. The JavaScript that ASB ships has no external npm dependencies.

Before a pull request:

1. Keep original session stores read-only. Save ASB settings only in ASB's own files.
2. Keep the server bound to `127.0.0.1`. Do not add credential reads, model calls, telemetry, or external requests to the ASB path.
3. Use synthetic data for examples, tests, screenshots, and demo scenes. Do not include real titles, prompts, paths, logs, databases, keys, cookies, or tokens.
4. Run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` in `rust/` (with `umask 022`), and `npm test` in the root folder. See [rust/README.md](rust/README.md) for the toolchain.
5. Review the diff. Update `SYSTEM_OVERVIEW.md`, `README.md`, and `CHANGELOG.md` when behavior or release details change.

The widget tests of the board need a GTK display and run only with `ASB_TEST_DISPOSABLE_DISPLAY=1`. Run them only when UI testing is in scope, on a display that has no other use, with synthetic fixtures. Do not open real chats during tests.

The exact pixel checks use the installed Cantarell font (`Cantarell 11`) and Adwaita icons. A separate font test checks row packing with larger font metrics. The app keeps the user's system font.

ASB pins and Read/Unread marks are independent of the original apps. Preserve that behavior. Pending remains an attention marker beside the real execution state.

ASB releases use Semantic Versioning. Version `1.0.0` is the first public ASB release. Keep the inherited Agent Mission Control history and original MIT license separate from ASB's version series. Use Conventional Commits for commits.

See [SYSTEM_OVERVIEW.md](SYSTEM_OVERVIEW.md), [SECURITY.md](SECURITY.md), and [Privacy](docs/PRIVACY.md).
