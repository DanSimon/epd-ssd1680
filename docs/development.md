<!-- Working on the crate: the checks and CI, the generated blocking driver, the tests, the icon set and releasing. -->

# Development

Working on the crate itself: the checks CI runs, how the blocking driver is
generated, how the tests are laid out, how to regenerate the icon set, and how
to make a release.

## Checks

[CONTRIBUTING.md](../CONTRIBUTING.md#checks) lists every command CI runs.
What they cover:

- `build`, `test`, `clippy --all-targets -- -D warnings` and
  `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps` run once per feature set:
  default (`async` + `text`), `--no-default-features`, and each feature on
  its own (`--no-default-features --features async`, `... text`).
- `cargo fmt --check`, `tools/unasync.py --check`, `tools/pbm2icon.py --check`
  and `cargo package --allow-dirty` run once. The package check builds the
  crate from the files that would be published (see "Package contents"), so
  a file the build needs but `include` leaves out fails it. `--allow-dirty`
  lets it run on a working tree with uncommitted changes.
- The crate has `#![warn(missing_docs)]`, so with `-D warnings` an
  undocumented pub item fails clippy.
- MSRV is Rust 1.88 (`rust-version` in `Cargo.toml`).
- `pre-commit install` (once, after cloning) runs `cargo fmt --check`,
  `tools/unasync.py --check` and `tools/pbm2icon.py --check` on each commit.
  They block the commit; they don't reformat or regenerate. Formatting is
  default `rustfmt`.

CI (`.github/workflows/ci.yml`, on pushes and PRs to `master`) runs each
check as its own step:

- **Stable**: the formatting check and the two generated-file checks, then
  build, test, clippy and rustdoc on each feature set, then the package
  check.
- **Embedded**: a build of each feature set with
  `--target thumbv7em-none-eabihf`, to prove every feature set's dependency
  tree is `no_std`.
- **MSRV**: build and test of each feature set with `cargo +1.88`.

A second workflow (`.github/workflows/audit.yml`) runs `cargo audit` on the
tracked `Cargo.lock` on the same pushes and PRs, and weekly, since new
advisories don't need a change to the repository. A known vulnerability fails
it; warnings (unsound or unmaintained crates) only print. To run it locally:
`cargo install cargo-audit`, then `cargo audit`.

The jobs get a read-only token (`contents: read`), checkouts don't keep it,
and a newer push to the same branch or PR cancels the run it supersedes.
Actions are pinned by commit SHA, with the release (or branch) in a comment.

## Generated blocking driver

The drivers' command sequences are written once, in
`src/epd_async/driver.rs`. `tools/unasync.py` (Python 3 stdlib + `rustfmt`)
generates the blocking copy, `src/epd/driver.rs`:

- drops `.await`, turns `async fn` into `fn` and `EpdAsync` into `Epd`;
- maps `embedded_hal_async::{spi,delay}` to `embedded_hal::`, and drops the
  `Wait` import and `+ Wait`;
- formats the result, and fails if anything async is left.

Edit only the async source, then run `python3 tools/unasync.py`. Docs in it
are written for both drivers (no "blocks" / "awaits"). Each struct and its
`wait_idle` stay hand-written in `src/epd.rs` / `src/epd_async.rs`; the
child `driver` modules use the struct's private fields and `wait_idle`.

## Tests

Host-only, no dev-dependencies: `lib.rs` is `no_std` except under
`cfg(test)`.

- `#[cfg(test)] mod tests` in `src/epd.rs`, `src/lib.rs`, `src/graphics.rs`
  and `src/text_renderer.rs` cover pure logic: register encodings,
  `LandscapeTarget` rotation and `portrait_rect`, window clipping,
  `epd_framebuffer!` sizing, text measurement and alignment.
- `src/driver_tests/` covers the drivers' command streams:
  - `mock.rs` has recording `SpiDevice` / `OutputPin` / BUSY / `DelayNs`
    mocks (blocking and async) sharing one event log, a decoder that turns
    the log into `Cmd` / `Data` / `Rst` / `WaitIdle` ops from the DC/CS
    levels, and a no-op-waker `block_on`.
  - `mod.rs` runs each test against both `Epd` and `EpdAsync` and asserts the
    exact op stream. Per-panel `init` geometry is a literal table (`PANELS`).
  - The mocks can fail: a shared `Fault` switch makes a named mock's next (or
    a later, with `fail_after`) call return `MockError`, and BUSY can be stuck
    high. `Harness` has a `try_*` form of each operation.
  - `MockDelay` totals the time asked of it, which the BUSY-timeout tests
    check. Async delays count only when polled.
  - Tests that consume the driver (`release`, the `DriverState` round trip)
    go through the `Owned` trait rather than the `Harness` trait object.
- Real panel behavior still needs hardware.

## Icons

Source art is plain PBM (P1) in `icons/`. Regenerate the built-in set,
`src/graphics/icons.rs`, after editing or adding one:

```bash
python3 tools/pbm2icon.py
```

It reads every PBM in `icons/` in file-name order and formats the result with
`rustfmt`; `--check` writes nothing and fails with a diff if the file is
stale. The generated file has the packed bytes and an ASCII-art preview of
each icon in its doc comment.

## Releasing

Every user-visible change adds a line to `CHANGELOG.md` under
`## [Unreleased]` ([Keep a Changelog](https://keepachangelog.com/en/1.1.0/)
sections: Added, Changed, Deprecated, Removed, Fixed, Security). Releases are
published to crates.io by hand, with a `vX.Y.Z` tag and a GitHub release.

1. Choose the version. While the crate is `0.x`, a breaking change or an
   MSRV rise is a minor release (`0.x.0`); anything else is a patch.
2. Set `version` in `Cargo.toml` (the next build updates `Cargo.lock`), and
   the README's dependency line if the minor version changed.
3. In `CHANGELOG.md`, rename `## [Unreleased]` to `## [X.Y.Z] - YYYY-MM-DD`,
   add an empty `## [Unreleased]` above it, and update the link references
   at the bottom (`[Unreleased]` compares `vX.Y.Z...HEAD`; `[X.Y.Z]` points
   at the tag, or compares with the previous tag).
4. Run the checks in `CONTRIBUTING.md`, then merge to `master`.
5. On the merged commit, in a clean checkout:

   ```bash
   cargo publish --dry-run
   git tag -a vX.Y.Z -m vX.Y.Z
   cargo publish
   git push origin vX.Y.Z
   ```

   The tag is pushed after the publish, so a failed publish leaves no public
   tag.
6. Create the GitHub release from the tag, with the version's changelog
   section as its notes:
   `gh release create vX.Y.Z --title vX.Y.Z --notes-file notes.md`.
7. Check the crates.io page and that the docs.rs build succeeded.

### Package contents

`include` in `Cargo.toml` limits the published crate to `src/`, `docs/`,
`README.md`, `CHANGELOG.md` and the two license files; cargo adds
`Cargo.toml`, `Cargo.toml.orig`, `Cargo.lock` and `.cargo_vcs_info.json`. CI config, `tools/`,
`icons/` and the contributor docs stay in the repository. `cargo package
--list` shows what would ship.

- `docs/` ships because the README links into it. The README links files
  that don't ship, such as `CONTRIBUTING.md`, by absolute URL, so those
  links work from crates.io and from the unpacked crate.
- `src/testdata/` ships with `src/`: the `epd_waveform!` tests read it.
- docs.rs builds with all features (`[package.metadata.docs.rs]`); the
  default feature set is all features, so the default-features docs check
  covers the same build.
