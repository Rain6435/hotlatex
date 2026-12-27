# Contributing to hotlatex

## Report a bug

Open an issue with the smallest LaTeX document that shows the problem, the backend you used and the version from `hlx --version`. If the output looks wrong, add a picture of what `pdflatex` or `xelatex` makes of it. Report security problems as described in [SECURITY.md](SECURITY.md), not in an issue.

## Send a change

For anything bigger than a small fix, open an issue first, so we can agree on the approach. Then send a pull request against `main`.

[ARCHITECTURE.md](ARCHITECTURE.md) explains how the crates fit together. [AGENTS.md](AGENTS.md) has the rules the code follows, for people as well as for coding agents: which crate may depend on which, no panics on bad input, and identical output for identical input.

`rustup` installs the right toolchain by itself. Before you open the pull request, run:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Some tests check PDFs with `qpdf` and `pdftotext`, so install `qpdf` and `poppler-utils`. The tests against a real TeX engine are optional; [tests/corpus/README.md](tests/corpus/README.md) explains how to run them.

For changes in `web/`, build the engine as shown in the [README](README.md), then run `npm run test` and `npm run build` there.

If you change the C API, run `HLX_GENERATE_HEADER=1 cargo build -p hlx-ffi` and commit the new `include/hotlatex.h`.

A new dependency needs a license that [about.toml](about.toml) accepts.

## License

Contributions are dual licensed under MIT and Apache-2.0, as described in the [README](README.md#license).
