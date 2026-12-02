<!-- How to contribute to epd-ssd1680: setup, the checks CI runs, what a change updates, and the commit, pull request and license rules. -->

# Contributing

Issues and pull requests are welcome. To report a security issue, don't open
an issue: see [SECURITY.md](SECURITY.md).

## Setup

You need Rust 1.88 or later with `rustfmt` and `clippy`, Python 3.9 or later
(standard library only) for the generators in `tools/`, and
[pre-commit](https://pre-commit.com). Build with `cargo build`.
[docs/development.md](docs/development.md) covers the feature sets, the
generated blocking driver, the tests and the icon set.

## Checks

Run `pre-commit install` once after cloning: each commit then checks the
formatting, and that the generated blocking driver and icon set are current.

CI runs these on every pull request; run them before you open one:

```bash
cargo fmt --check
python3 tools/unasync.py --check
python3 tools/pbm2icon.py --check

cargo build
cargo build --no-default-features
cargo build --no-default-features --features async
cargo build --no-default-features --features text
cargo test
cargo test --no-default-features
cargo test --no-default-features --features async
cargo test --no-default-features --features text
cargo clippy --all-targets -- -D warnings
cargo clippy --all-targets --no-default-features -- -D warnings
cargo clippy --all-targets --no-default-features --features async -- -D warnings
cargo clippy --all-targets --no-default-features --features text -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --no-default-features
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --no-default-features --features async
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --no-default-features --features text
cargo package --allow-dirty

# no_std build for an embedded target
cargo build --target thumbv7em-none-eabihf
cargo build --target thumbv7em-none-eabihf --no-default-features
cargo build --target thumbv7em-none-eabihf --no-default-features --features async
cargo build --target thumbv7em-none-eabihf --no-default-features --features text

# Minimum supported Rust version
cargo +1.88 build
cargo +1.88 build --no-default-features
cargo +1.88 build --no-default-features --features async
cargo +1.88 build --no-default-features --features text
cargo +1.88 test
cargo +1.88 test --no-default-features
cargo +1.88 test --no-default-features --features async
cargo +1.88 test --no-default-features --features text

# Dependency audit
cargo audit
```

The embedded builds need the target
(`rustup target add thumbv7em-none-eabihf`), and the MSRV ones the toolchain
(`rustup toolchain install 1.88`). `cargo audit` needs the tool
(`cargo install cargo-audit --locked --version 0.23.0`) and network access; CI
also runs it weekly.

## What a change updates

- A user-visible change adds a line under `## [Unreleased]` in
  `CHANGELOG.md`.
- The docs the change affects, in the same pull request: the README for the
  overview, `docs/` for detail, rustdoc for each item.
- `src/epd/driver.rs` is generated: edit `src/epd_async/driver.rs`, then run
  `python3 tools/unasync.py`.
- `src/graphics/icons.rs` is generated: edit or add a plain-PBM file in
  `icons/`, then run `python3 tools/pbm2icon.py`.

## Conventions

- Every public item has a doc comment: the crate sets `#![warn(missing_docs)]`,
  and clippy runs with `-D warnings`.
- Docs in `src/epd_async/driver.rs` are written for both drivers: no "blocks"
  or "awaits".
- A change to what the driver sends gets a test in `src/driver_tests/` that
  asserts the exact command stream; each test runs against both drivers.

## Hardware

The tests check what the driver sends, not what a panel does with it, and CI
runs no hardware. A pull request that changes the command stream says which
panel it ran on (the model, and the board driving it), or that it is untested
on hardware.

## Commits and pull requests

Commit messages and pull requests describe the change in the project's own
terms. Don't reference private trackers or documents. Keep each pull request to
one change, with a message that says what it does and why.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
