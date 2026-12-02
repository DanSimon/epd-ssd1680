# epd-ssd1680

[![crates.io](https://img.shields.io/crates/v/epd-ssd1680.svg)](https://crates.io/crates/epd-ssd1680)
[![docs.rs](https://docs.rs/epd-ssd1680/badge.svg)](https://docs.rs/epd-ssd1680)
[![CI](https://github.com/DanSimon/epd-ssd1680/actions/workflows/ci.yml/badge.svg?branch=master)](https://github.com/DanSimon/epd-ssd1680/actions/workflows/ci.yml?query=branch%3Amaster)

A `no_std` embedded Rust driver for e-paper panels with the **SSD1680**
controller (and the command-compatible **SSD1681**), with blocking
(`embedded-hal 1.0`) and async (`embedded-hal-async 1.0`) APIs. The panel is
chosen at runtime, so one binary can drive several. It also includes 1-bpp
drawing helpers and, behind the default `text` feature, a small text layout
engine on top of `embedded-graphics`.

This driver was built from the SSD1680's somewhat cryptic datasheet, plus a
lot of hands-on testing. Much of the code floating around in other drivers,
including drivers supplied by display manufacturers, is incorrect and
shouldn't be trusted.

It supports _almost_ every feature of the chip, including some that can damage
the display if misused. Basic operations shouldn't, but use at your own risk.

Run on the nRF52840, nRF54L15 and ESP32-S3, among others, both bare-metal
and with the Embassy framework.

## Supported panels

This driver likely supports most SSD1680 displays, including almost all of
those sold by Waveshare and GoodDisplay. The table lists only the displays I've
tested across at least two production runs.

| Model const | Size | Resolution | Controller | Panel |
|---|---|---|---|---|
| `EPD154` | 1.54″ | 200 × 200 | SSD1681 | Waveshare [1.54inch e-Paper V2](https://www.waveshare.com/product/displays/e-paper/epaper-3/1.54inch-e-paper.htm), SKU 12561 |
| `EPD213` | 2.13″ | 122 × 250 | SSD1680 | Waveshare [2.13inch e-Paper](https://www.waveshare.com/product/displays/e-paper/epaper-3/2.13inch-e-paper.htm), SKU 12672 |
| `EPD266` | 2.66″ | 152 × 296 | SSD1680 | Waveshare [2.66inch e-Paper](https://www.waveshare.com/product/displays/e-paper/epaper-2/2.66inch-e-paper.htm), SKU 18401 |
| `EPD27` | 2.7″ | 176 × 264 | SSD1680 | Waveshare [2.7inch e-Paper](https://www.waveshare.com/product/displays/e-paper/epaper-2/2.7inch-e-paper.htm), SKU 13378 |
| `EPD29` | 2.9″ | 128 × 296 | SSD1680 | Waveshare [2.9inch e-Paper](https://www.waveshare.com/product/displays/e-paper/epaper-2/2.9inch-e-paper.htm), SKU 12563 |

All five have been run on hardware; `EPD29`'s
[X offset](docs/driver.md#panels-and-controllers) is unverified.

Grayscale and tri-color panels aren't directly supported, but they should work
if you write the appropriate RAM planes and send the right commands, with no
guarantees. For any other panel, see [Other panels](docs/driver.md#other-panels).

Manufacturers often pair the same driver chip and e-paper panel but wire and
configure them differently. The SSD1680 supports one-time programming (OTP) of
several presets, and the programming can differ between manufacturers and even
between batches from the same one. There are also several ways to physically
connect the chip to the panel, though I've seen less variation there.

Some production displays have incorrectly programmed OTP, or specs that don't
match what's advertised. The driver accounts for the issues I've encountered,
but you may still see an incorrect image offset, or odd behavior from a
burned-in LUT.

## Quickstart

```toml
[dependencies]
epd-ssd1680 = "0.1"
```

Both features are on by default:

| Feature | Adds |
|---|---|
| `async` | `EpdAsync`, on `embedded-hal-async` |
| `text` | `text_renderer`, on `u8g2-fonts` and `heapless` |

For the driver and `graphics` alone, set `default-features = false` (and add
`features = ["async"]` for `EpdAsync`).

```rust
use embedded_graphics::mono_font::{MonoTextStyle, ascii::FONT_10X20};
use embedded_graphics::prelude::*;
use embedded_graphics::text::Text;
use embedded_hal_bus::spi::ExclusiveDevice;
use epd_ssd1680::epd::{Epd, EPD213, LandscapeTarget};
use epd_ssd1680::graphics::{INK, PAPER};

// A framebuffer type sized for the panel (once, at module scope; write
// `pub Fb` to use it from other modules).
epd_ssd1680::epd_framebuffer!(Fb, EPD213);

// The driver takes an `SpiDevice`, which owns CS, plus DC, RST, BUSY and a
// delay from your HAL. Recommended initial pin states: DC low, RST high.
let spi = ExclusiveDevice::new_no_delay(spi_bus, cs).unwrap();
let mut epd = Epd::new(EPD213, spi, dc, rst, busy, delay);

// A new framebuffer is all black: clear it to PAPER, then draw in INK.
let mut fb = Fb::new();
fb.clear(PAPER).unwrap(); // drawing into a framebuffer can't fail
let mut ls = LandscapeTarget::borrowed(&mut fb);
let style = MonoTextStyle::new(&FONT_10X20, INK);
Text::new("Hello!", Point::new(8, 30), style).draw(&mut ls).unwrap();

// Full refresh: wake → write both RAM planes → refresh → sleep.
epd.update_slow(fb.data())?;
```

The async driver is the same API with `.await`:

```rust
use epd_ssd1680::epd_async::EpdAsync;

// embedded-hal-bus's `async` feature gives an async ExclusiveDevice.
let spi = ExclusiveDevice::new_no_delay(spi_bus, cs).unwrap();
let mut epd = EpdAsync::new(EPD213, spi, dc, rst, busy, delay);
epd.update_slow(fb.data()).await?;
```

To share the bus, pass any other `SpiDevice` (e.g. `embedded-hal-bus`'s
`RefCellDevice`, or `embassy-embedded-hal`'s shared-bus device).

## Refreshing

| Call | Use it for |
|---|---|
| `update_slow(frame)` | Full refresh: flashes, but leaves a clean image. After power-up, for full-screen changes, and periodically to clear ghosting. |
| `update_fast(frame)` | Fast refresh of the pixels that changed, without flashing. Leaves faint ghosting that builds up. |
| `update_window(frame, rect)` | `update_fast` sending only one rectangle of the frame. Same refresh time, less SPI traffic. |

Start with an `update_slow`, then use fast updates, with a full refresh every
few of them (panel vendors typically suggest around five).

```rust
epd.update_slow(fb.data())?;          // after power-up
// … redraw …
epd.update_fast(fb.data())?;

// Only a 40 × 16 px counter changed: send just that area.
let window = Rectangle::new(Point::new(8, 100), Size::new(40, 16));
epd.update_window(fb.data(), window)?;
```

- Every `update_*` wakes the panel, refreshes, and puts it back to sleep.
- `update_window` takes the full frame and a rectangle in panel (portrait)
  pixels; with `LandscapeTarget`, map a landscape rectangle with
  `ls.portrait_rect(rect)`. Everything that changed must be inside the
  window.
- The low-level calls (`init`, `send_frame`, `send_window`, `display_frame`,
  `sleep`) are there for anything the composites don't cover; see
  [docs/driver.md](docs/driver.md).

### Custom waveforms

`epd_waveform!` embeds a 159-byte LUT file at compile time; a file of the
wrong length fails the build. Like `epd_framebuffer!`, the item is private
unless you write a visibility (`pub MY_LUT`).

```rust
use epd_ssd1680::epd::DisplayMode;

epd_ssd1680::epd_waveform!(MY_LUT, "../waveforms/my_lut.bin");

epd.display_mode = DisplayMode::Custom;
epd.custom_lut = Some(MY_LUT);
epd.init()?;
epd.send_frame(fb.data())?;
epd.display_frame(true)?;
epd.sleep()?;
```

## Sleep and errors

`sleep()` puts the panel in deep sleep (~0 µA) and holds RST low. While it
sleeps the panel ignores the bus, so frame writes and refreshes sent before
the next `init()` are lost without an error. The `update_*` composites wake it
themselves.

Every fallible call returns `epd_ssd1680::epd::Error`: `Spi`, `Pin`,
`BusyTimeout` (BUSY high for longer than `busy_timeout_ms`, 30 s by default),
`BadFrameLength` or `MissingLut`.

```rust
use epd_ssd1680::epd::Error;

epd.busy_timeout_ms = 10_000;
match epd.update_slow(fb.data()) {
    Err(Error::BusyTimeout) => { /* panel unplugged or BUSY miswired */ }
    other => other?,
}
```

To rebuild the driver around short-lived peripherals, carry its state over:

```rust
let state = epd.save_state();
let (spi, dc, rst, busy, delay) = epd.release();
// … later …
let mut epd = Epd::new(EPD213, spi, dc, rst, busy, delay);
epd.load_state(state);
```

## Drawing

`LandscapeTarget` rotates any portrait `DrawTarget` 90° clockwise, so you can
draw in landscape: `LandscapeTarget::new(fb)` owns the framebuffer
(`ls.data()`, `ls.into_inner()`), `LandscapeTarget::borrowed(&mut fb)` borrows
it.

`graphics` names the colors (`INK` = `BinaryColor::Off` = black,
`PAPER` = white) and has a chainable `Canvas` and transparent 1-bpp `Icon`s:

```rust
use epd_ssd1680::graphics::{Canvas, icons::BLUETOOTH};

Canvas::new(&mut ls)
    .rect(Rectangle::new(Point::new(0, 0), Size::new(26, 13)), 1)
    .fill_rect(Rectangle::new(Point::new(2, 2), Size::new(18, 9)))
    .icon(&BLUETOOTH, Point::new(40, 0));
```

`text_renderer` lays out lines of text, and rows with left / center / right
groups mixing text, icons and widgets:

```rust
use core::fmt::Write;
use epd_ssd1680::text_renderer::{Align, Font, Item, Line, Row, TextRenderer, fonts};

// Fonts are chosen by u8g2 font type; only the ones named are linked.
const SMALL: Font = Font::u8g2::<fonts::u8g2_font_6x12_tr>();
const BODY: Font = Font::u8g2::<fonts::u8g2_font_helvR14_tr>();
const TITLE: Font = Font::u8g2::<fonts::u8g2_font_fub30_tr>();

let mut tr = TextRenderer::new(&mut ls, BODY).start(Point::new(4, 4));

let left = [Item::Icon(&BLUETOOTH)];
let right = [Item::Text(Line::text("87%").font(SMALL))];
tr.render_row(&Row::new().left(&left).right(&right));
tr.rule(0, 1);

tr.render_lines(&[
    Line::text("Hello").font(TITLE).align(Align::Center),
    Line::fmt(&|s| { write!(s, "count: {n}").ok(); }),
    Line::text("word-wrapped body text goes here").wrap(),
]);
```

See [docs/text-layout.md](docs/text-layout.md) for the layout rules.

## Hardware connections

| Pin | Direction | Notes |
|---|---|---|
| SPI (MOSI, SCK) | Out | SPI mode 0 |
| CS | Out | Active-low; driven by the `SpiDevice`, not the driver |
| DC | Out | Low = command, high = data; initial: low |
| RST | Out | Active-low reset; initial: high. Held low during sleep |
| BUSY | In | High while the panel is busy |

DC, RST and BUSY must share one error type (a HAL's GPIO pins do).

## Docs

- [API docs](https://docs.rs/epd-ssd1680) on docs.rs.
- [docs/driver.md](docs/driver.md): what the driver sends, RAM planes and
  refreshes, window updates, border and VCOM, errors.
- [docs/text-layout.md](docs/text-layout.md): fonts, lines, rows, icons.
- [docs/development.md](docs/development.md): checks, the generated blocking
  driver, tests, releasing.
- [CHANGELOG.md](CHANGELOG.md): changes in each release.

## Minimum supported Rust version

The MSRV is Rust 1.88, and CI checks it. It can go up in a minor release
(`0.x.0`), never in a patch release, and the changelog says so when it does.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or
  <http://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or
  <http://opensource.org/licenses/MIT>)

at your option.

### Contribution

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in the work by you, as defined in the Apache-2.0
license, shall be dual licensed as above, without any additional terms or
conditions.

See [CONTRIBUTING.md](https://github.com/DanSimon/epd-ssd1680/blob/master/CONTRIBUTING.md).
