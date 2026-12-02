<!-- How text_renderer places text, rows, icons and widgets, and the 1-bpp drawing conventions of the graphics module. -->

# Text layout and graphics

How `text_renderer` places text, rows, icons and widgets, and the 1-bpp
drawing conventions in `graphics`. None of this touches the controller; it
draws into any `DrawTarget<Color = BinaryColor>`.

`text_renderer` needs the `text` feature (on by default), which brings in
`u8g2-fonts` and `heapless`. `graphics` is always available.

## Colors

`BinaryColor::Off` is a black pixel on these panels (RAM stores 0 for black),
so `graphics` names the two colors:

- `INK` = `BinaryColor::Off` (black)
- `PAPER` = `BinaryColor::On` (white)

A new `Framebuffer` is zero-filled, i.e. all `INK`. Clear it to `PAPER`
before drawing.

## Fonts

`Font` wraps either a `u8g2-fonts` font or an embedded-graphics `MonoFont`.
Only fonts the application names are linked. The crate has no preset fonts:
declare the ones you use as consts.

```rust
use epd_ssd1680::text_renderer::{Font, fonts};

const BODY: Font = Font::u8g2::<fonts::u8g2_font_helvR14_tr>();
const CLOCK: Font = Font::u8g2::<fonts::u8g2_font_fub49_tn>();
```

- `text_renderer` re-exports `u8g2-fonts` (`fonts`, `VerticalPosition`, and
  the crate itself as `u8g2_fonts`), so you don't need your own dependency on
  it. If you add one, it must be the same major version as this crate's, or
  its font types won't satisfy `Font::u8g2`.
- Font names follow u8g2's: see the
  [u8g2 font list](https://github.com/olikraus/u8g2/wiki/fntlistall).
- `Font::from_renderer` takes a configured `u8g2_fonts::FontRenderer`;
  `Font::mono(&F)` takes a `MonoFont`.
- `metrics()` and `measure_width()` measure without drawing.

Each u8g2 font carries its own license (listed in the u8g2 project's
license file). The font data comes from the `u8g2-fonts` crate; none is
redistributed in this repository.

## Lines

`TextRenderer::new(target, font)` takes the default font for lines that don't
set one; `start(p)` sets the origin and `line_spacing(px)` the gap between
lines. `render_lines(&[Line])` draws each line at the cursor and advances it.

- **Layout width** runs from the origin x to the target's right edge (no
  right margin). `Left` starts at the origin, `Center` centers in the layout
  width, `Right` ends at the right edge.
- **Horizontal extent** of text is `Font::measure_width`: for u8g2, the ink
  box plus the advance of any leading/trailing spaces (drawing shifts the pen
  by the left bearing so the extent starts at the given x); for mono, the
  character cells. Alignment, row items and wrap all use it, so glyph side
  bearings never overrun or fall short of an edge.
- **Line box** is the font's `metrics()` height. `vertical_position` says
  which part of the box sits on the cursor (top by default, or baseline,
  center, bottom); `Baseline` matches u8g2's baseline (box top + ascent + 1).
  The invert band and the cursor advance follow the box.
- `\n` always starts a new visual line. `wrap()` breaks at spaces to the
  layout width (spaces at a break are dropped) and hard-breaks a word too
  wide for a line.
- `invert()` draws `PAPER` text on an `INK` band spanning the full target
  width.
- `Line::text` borrows its text with no length limit. `Line::fmt` writes into
  a `LineBuf` (a 64-byte `heapless::String`); anything past 64 bytes is not
  drawn. Name it as `LineBuf` when a closure needs its type written out:
  `let f = |s: &mut LineBuf| { write!(s, "{n}").ok(); };`.

## Rows

A `Row` holds up to three groups of `Item`s — `left`, `center`, `right` — for
a band like a status bar that `render_lines` can't express. An item is
`Text(Line)`, `Icon(&Icon)`, `Widget(&dyn Widget<D>)` or `Gap(px)`.

- Left starts at the origin, right ends at the target's right edge, center is
  centered in the layout width. Items in a group are `spacing` px apart (4 by
  default), except next to a `Gap`.
- Row height is `height(px)` or the tallest item; `v_align` places shorter
  items.
- A text item ignores its `Line`'s alignment, vertical position and wrap. An
  inverted text item's band covers only the item.
- `render_row` advances the cursor by the row height plus line spacing.
  `advance`, `rule`, `cursor` and `set_cursor` move the cursor directly.

Two things to know:

- **Groups are not collision-checked.** On a target too narrow for their
  combined width they overlap.
- **`Line::fmt` closures run twice per row**, once to measure and once to
  draw, so they should have no side effects.

`Widget<D>` is generic over the target type (rather than having a generic
method) so `&dyn Widget<D>` stays object-safe and one row can mix item types.

## Canvas and icons

- `Canvas` wraps a target with chainable line, rectangle and rule helpers.
- `Icon` is a 1-bpp bitmap (MSB-first, rows padded to a byte) drawn
  **transparently**: only set bits are painted, in a caller-chosen color, so
  an icon composites over existing content and can be drawn in `PAPER` on an
  inverted band. (`embedded_graphics::image::ImageRaw` would paint the clear
  bits too.)
- Built-in icons are in `graphics::icons` (`BLUETOOTH`, `BOLT`), generated
  from the plain-PBM files in `icons/` (see `development.md`).
