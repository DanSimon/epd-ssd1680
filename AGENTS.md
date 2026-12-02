- Follow the repo's `CONTRIBUTING.md`.
- See `README.md` for an overview.
- Use `docs/` to understand concepts, but only rely on the code itself.

## Layout

- `docs/`: the driver reference, the text layout guide and the development guide
- `icons/`: plain-PBM sources of the built-in icon set (`tools/pbm2icon.py` generates `src/graphics/icons.rs`)
- `src/`: the crate; `src/epd/driver.rs` is generated from `src/epd_async/driver.rs`
- `tools/`: the blocking-driver generator and the icon converter

## Notes

- Real panel behavior can't be tested here: the tests check only the command stream, so say what a change needs checked on a panel instead of claiming it works.
