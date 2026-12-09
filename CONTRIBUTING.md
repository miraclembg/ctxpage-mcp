# Contributing

Keep changes small, tested, and free of unnecessary dependencies.

## Ground rules

- Keep `#![forbid(unsafe_code)]` passing.
- Do not add C library or external runtime dependencies.
- Preserve raw input bytes losslessly in the page store.
- Update or add tests in `tests/integration.rs` for any format analyzer, index, or MCP protocol change.

## Checks

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo build --release && ./target/release/ctxpage-mcp bench
```
