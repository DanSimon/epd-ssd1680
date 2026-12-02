<!-- How the Epd and EpdAsync drivers use the SSD1680 and SSD1681: what each call sends, the RAM planes, refreshes, errors and the limits of what is supported. -->

# Driver reference

How the `Epd` / `EpdAsync` drivers use the SSD1680 (and SSD1681): what each
call sends, how the RAM planes and refreshes fit together, and the limits of
what is supported. The rustdoc on each item has the per-method details.

## Panels and controllers

The panel is chosen at runtime: pass an `EpdModel` by value to
`Epd::new` / `EpdAsync::new` (`Epd::new(EPD213, …)`), and the driver keeps its
own copy and reads all geometry from it, so one binary can drive several
panels. Only the framebuffer is sized at compile time, by
`epd_framebuffer!(Name, MODEL)` (`MODEL` must be a const; the type alias is
private unless written `pub Name`), because `embedded_graphics::Framebuffer`
owns its `[u8; N]` array.

| Const | Size | Pixels (W × H) | Controller | `x_offset` | Panel |
|---|---|---|---|---|---|
| `EPD154` | 1.54″ | 200 × 200 | SSD1681 | 0 | Waveshare [1.54inch e-Paper V2](https://www.waveshare.com/product/displays/e-paper/epaper-3/1.54inch-e-paper.htm), SKU 12561 |
| `EPD213` | 2.13″ | 122 × 250 | SSD1680 | 0 | Waveshare [2.13inch e-Paper](https://www.waveshare.com/product/displays/e-paper/epaper-3/2.13inch-e-paper.htm), SKU 12672 |
| `EPD266` | 2.66″ | 152 × 296 | SSD1680 | 0 | Waveshare [2.66inch e-Paper](https://www.waveshare.com/product/displays/e-paper/epaper-2/2.66inch-e-paper.htm), SKU 18401 |
| `EPD27` | 2.7″ | 176 × 264 | SSD1680 | 0 | Waveshare [2.7inch e-Paper](https://www.waveshare.com/product/displays/e-paper/epaper-2/2.7inch-e-paper.htm), SKU 13378 |
| `EPD29` | 2.9″ | 128 × 296 | SSD1680 | 1 (unverified) | Waveshare [2.9inch e-Paper](https://www.waveshare.com/product/displays/e-paper/epaper-2/2.9inch-e-paper.htm), SKU 12563 |

- All five panels have been run on hardware.
- Each const's doc comment cites its vendor source (datasheet, GxEPD2,
  Waveshare).
- The SSD1681 (200 sources × 200 gates) is command-compatible for everything
  the driver sends, except that Display Update Control 1 (0x21) takes one data
  byte instead of two; `EpdModel::update_control_1()` returns the per-model
  bytes.
- `EpdModel::driver_output()` is the 0x01 data (MUX = gate lines − 1, then the
  scan direction).
- `x_offset()` is the panel's RAM column shift in bytes, added to both ends of
  the 0x44 X window and to the 0x4E X counter. `EPD29`'s is unverified
  together with its 0x21 bytes (`00 80`): vendor code uses one or the other
  ([Finding `x_offset`](#finding-x_offset)). If the image is shifted by 8
  pixels, use `EPD29.with_x_offset(0)`.

### Other panels

A listing can cover several revisions of a panel (Waveshare's demo code has a
driver per revision, such as `epd2in13_V3.py` and `epd2in13_V4.py`), so check
the controller and the pixel size of yours against the table before relying on
a const.

For any other black/white SSD1680 or SSD1681 panel, build an `EpdModel` and
pass it to the driver and `epd_framebuffer!` like the listed ones:

```rust
use epd_ssd1680::epd::{Epd, EpdModel};

const MY_PANEL: EpdModel = EpdModel::new(128, 296)
    .with_update_control_1(&[0x00, 0x80]);

epd_ssd1680::epd_framebuffer!(Fb, MY_PANEL);

let mut epd = Epd::new(MY_PANEL, spi, dc, rst, busy, delay);
```

| Setting | What it is | Where to find it |
|---|---|---|
| `new(width, height)` | Pixels, portrait: source lines × gate lines. | Panel datasheet. |
| `with_driver_output([lo, hi, scan])` | 0x01 data: gate lines − 1 (two bytes), then the gate scan direction. Default: from `height`, scan `00`. | The vendor driver's 0x01 bytes, if they differ from the default. |
| `with_update_control_1(&[a, b])` | 0x21 data. A is the RAM content option (`00`: normal). B bit 7 (SSD1680 only) picks the source outputs: `00` = S0–S175, `80` = S8–S167. Send one byte on an SSD1681. Default `00 00`. | The vendor driver's 0x21 bytes. A driver that sends no 0x21 leaves it at `00 00`. |
| `with_x_offset(bytes)` | Added to the 0x44 X window and the 0x4E counter, in bytes of 8 pixels. Default 0. | The X start the vendor driver sends in 0x44 and 0x4E (next section). |

The builder is a `const fn` chain: a bad argument (zero size, over 512 gate
lines, a row past the 8-bit RAM X address, 0x21 data that isn't 1 or 2 bytes)
is a compile error in a `const` and a panic at run time. The fields are
private; read them with `width()`, `height()`, `x_offset()`,
`driver_output()` and `update_control_1()`.

The panel datasheet usually names the controller; the vendor's demo code or a
library such as GxEPD2 has the init bytes. A panel narrower than the
SSD1680's 176 sources may be wired from S8 rather than S0; 0x21 B = `80` and
an X offset of 1 are two ways to allow for that.

#### Finding `x_offset`

Take `x_offset` and 0x21 B from the same init sequence. Waveshare's
`epd2in9_V2.py` (128 × 296) uses one or the other, not both:

| Init | 0x21 | X window (0x44) | Equivalent model settings |
|---|---|---|---|
| `init` | `00 80` | `00`–`0F` | `with_update_control_1(&[0x00, 0x80])`, offset 0 |
| `Init_4Gray` | not sent (`00 00`) | `01`–`10` | offset 1, 0x21 left at its default |

If neither source settles it, try it on the panel:

1. Start with `x_offset` 0 and the vendor's 0x21 bytes. Draw a one-pixel
   border around the whole frame and a mark in one corner.
2. A wrong offset shifts the image by 8 pixels for each byte it is out,
   along the panel's short side. The border is missing along one long edge,
   and the columns pushed off that edge may wrap to the other.
3. Change the offset by 1 and repeat until the border is complete on all four
   sides.

## Init sequence

`init()` (and every `update_*` composite) sends, in order:

1. Hardware reset (RST high 20 ms, low 2 ms, high, 20 ms), wait for BUSY.
2. 0x12 software reset, wait for BUSY.
3. 0x01 Driver Output Control (`driver_output`).
4. 0x18 Temperature Sensor Control `80`: the internal sensor (the POR default
   is an external I2C sensor, which most boards don't wire up). Not verified
   on hardware.
5. 0x11 Data Entry Mode `03` (see below).
6. 0x44/0x45 RAM window and 0x4E/0x4F counter: the full panel.
7. 0x21 Display Update Control 1 (`update_control_1`).
8. 0x3C Border Waveform Control (`border_mode`).
9. For `DisplayMode::Custom`, the LUT upload (see "Waveform LUTs").
10. Wait for BUSY.

### Data entry mode (0x11)

Fixed at `0x03`: X increment, Y increment, X-mode. The window setup puts the
address counter at the window's start corner and frames are streamed
row-major, which only lines up with this mode. A RAM byte is always 8
horizontally adjacent pixels, so no 0x11 mode rotates the image: Y decrement
would flip it vertically, X decrement would mirror it in 8-pixel blocks, and
Y-mode would need a column-major buffer. For landscape drawing use
`LandscapeTarget` (below).

## RAM planes and refreshes

On the supported black/white panels the controller has two RAM planes:

- **0x24** (`DisplayRam::Bw`): the new image.
- **0x26** (`DisplayRam::Red`): the previous image. A fast refresh drives only
  the pixels that differ between 0x24 and 0x26; a full refresh ignores 0x26.

Tri-color (black/white/red) panels, where 0x26 is the red plane, are not
supported.

A refresh is Display Update Control 2 (0x22) with the mode's byte, then
Master Activation (0x20):

| `DisplayMode` | 0x22 | Waveform |
|---|---|---|
| `Slow` (default) | `F7` | Full refresh, built-in (OTP) waveform |
| `Fast` | `FF` | Differential refresh, built-in fast waveform |
| `Custom` | `CF` | The uploaded `custom_lut`; nothing loaded from OTP |

### Composites

The composites keep one invariant: **when they return, 0x26 holds the image
on the glass**, so the next fast refresh has a correct base. They pass their
own mode down and never read or change `display_mode` / `custom_lut`.

| Composite | Sequence |
|---|---|
| `update_slow(frame)` | init → frame to 0x24 and 0x26 → full refresh → sleep |
| `update_fast(frame)` | init → frame to 0x24 → fast refresh (wait) → frame to 0x26 → sleep |
| `update_window(frame, rect)` | init → window to 0x24 → fast refresh (wait) → window to 0x26 → sleep |

- The invariant relies on RAM surviving deep sleep mode 1 and the reset in
  `init()`.
- After power-up 0x26 is undefined: do an `update_slow` before the first fast
  update.
- Fast refreshes leave ghosting that builds up. Repeat an `update_slow`
  periodically; panel vendors typically suggest one every few (around five)
  fast refreshes.
- The low-level calls (`send_frame_to`, `send_window_to`, `clear_to`,
  `display_frame`) leave 0x26 to the caller. Before a fast refresh, clear or
  write 0x24 only: making both planes equal means a fast refresh changes
  nothing.

### Full-plane writes

Both planes share one RAM address counter, so every full-plane write
(`send_frame_to`, `clear_to`) first resets it to the window origin.
`clear_to` fills from a 64-byte stack buffer, one SPI write per 64 bytes.

### Window writes

`send_window_to(frame, rect, ram)` takes the full frame and a rectangle in
panel (portrait) pixels:

1. The rectangle is clipped to the panel. Nothing left → nothing is sent,
   `Ok(())`. The X range is widened outward to whole bytes (8 px); the extra
   pixels come from the frame as they are.
2. 0x44/0x45 are set to the window, then for each plane: the counter at the
   window corner, the RAM command, and the window's row slices gathered into
   64-byte writes.
3. The window and counter are set back to the full panel, as `init()` leaves
   them.

Between calls the RAM window is the full panel. After an error mid-window it
may not be; `init()` resets it.

0x44/0x45 only limit RAM writes: 0x20 always refreshes the whole panel, so an
`update_window` takes as long as an `update_fast`. What it saves is SPI
traffic. Changes outside the window aren't sent, and both planes keep the old
pixels there.

## Landscape drawing

The frame is portrait-native. `LandscapeTarget` presents a landscape
coordinate space over any portrait `DrawTarget`, rotating 90° clockwise:

```
landscape (lx, ly)  →  portrait (W − 1 − ly, lx)      W = portrait width
```

- `LandscapeTarget::new(fb)` owns the target (`into_inner()` returns it, and
  `.data()` gives a framebuffer's bytes); `LandscapeTarget::borrowed(&mut fb)`
  returns a `LandscapeTargetMut` that borrows it. See `LandscapeTargetMut`'s
  rustdoc for why these are two types.
- Both read the portrait size from the inner target on each call.
- `portrait_rect(r)` maps a landscape rectangle to the portrait window for
  `update_window` / `send_window`: top-left `(lx, ly)`, size `(lw, lh)` →
  top-left `(W − ly − lh, lx)`, size `(lh, lw)`. Not clipped. The drivers'
  widening to whole bytes then applies to landscape y.

## Border waveform (0x3C)

`border_mode: BorderMode` is sent on every `init()`; `send_border_mode()`
sends it on its own, without a re-init.

| Variant | Byte | Border |
|---|---|---|
| `GsTransition { lut, vcom_at_red: true }` | `00`–`03` | Follows LUT group `lut` (0–3), VCOM during the red phase |
| `GsTransition { lut, vcom_at_red: false }` | `04`–`07` | Follows LUT group `lut` throughout (vendor init: `05`) |
| `FixLevel(level)` | `40` / `50` / `60` / `70` | Pinned to VSS / VSH1 / VSL / VSH2 |
| `Vcom` | `80` | Driven to VCOM |
| `HiZ` (default, POR) | `C0` | Floating |

Bits 7:6 select the variant, 5:4 the fix level, bit 2 the GS transition
control and 1:0 the LUT group; bit 3 is always `0`. The `GsTransition` and
`FixLevel` bytes follow the datasheet but haven't been checked on a panel yet.

## Waveform LUTs

A custom LUT is 159 bytes, embedded with `epd_waveform!(NAME, "file.bin")` as a
`&'static [u8; 159]` const (a wrong-length file fails the build; write
`pub NAME` to export it). For
`DisplayMode::Custom`, `init()` sends it as:

| Bytes | Register |
|---|---|
| 0–152 | 0x32 Write LUT |
| 153 | 0x3F End Option |
| 154 | 0x03 Gate Driving Voltage |
| 155–157 | 0x04 Source Driving Voltage |
| 158 | 0x2C Write VCOM Register |

## VCOM sensing

`sense_vcom(wait)` sends 0x2B with the fixed pair `04 63` (the datasheet
gives these two values), 0x29 with `vcom_sense_duration_secs` (1–16 s,
default 10 s, the POR value), then 0x28, which senses for that long with BUSY
high. With `wait` it waits for BUSY, with the sense duration added to the
timeout. `init()` doesn't call it.

- The sensed value can't be read back: that needs 0x2D (OTP register read)
  or 0x2A (program VCOM OTP), and the driver sends no OTP or read commands.
- The datasheet says 0x28 requires CLKEN=1 and ANALOGEN=1 (see 0x22). It is
  unconfirmed whether that needs an explicit 0x22/0x20 enable sequence first;
  `sense_vcom` sends none. If sensing misbehaves on hardware, check this
  first.

## BUSY, sleep and errors

- Every BUSY wait first sleeps `BUSY_SETTLE_MS` (20 ms), so a command that
  has just been sent has time to raise BUSY.
- The blocking driver then polls every `BUSY_POLL_MS` (20 ms); the async
  driver races `wait_for_low()` against a timeout delay.
- `busy_timeout_ms` (default 30 s; `u32::MAX` = none) bounds each wait,
  counted after the settle delay. Blocking rounds it up to a multiple of the
  poll interval.
- `display_frame(false)` and `sense_vcom(false)` skip the wait. Interrupt-driven
  code then waits on BUSY itself, through `busy_pin()` (the pin is otherwise
  private to the driver).
- `sleep()` sends deep sleep mode 1 (0x10 `01`) and drives RST low, holding
  the panel in deep sleep (~0 µA). Until the next `init()` the panel ignores
  the bus: commands and frame writes are lost without an error, and BUSY waits
  and `is_busy()` return "idle" without reading the pin (BUSY isn't reliable
  while the panel sleeps).

Every fallible method returns `Error<SpiE, PinE>`:

| Variant | Meaning |
|---|---|
| `Spi(e)` | The SPI device failed. |
| `Pin(e)` | DC, RST or BUSY failed. All three share DC's error type. |
| `BusyTimeout` | BUSY stayed high past the timeout. Call `init()` to retry or `sleep()` to stop. |
| `BadFrameLength { expected, actual }` | The frame isn't `model.frame_len()` bytes. Nothing sent; the composites check before waking the panel. |
| `MissingLut` | `Custom` with `custom_lut = None`. Nothing sent. |

After an error the driver does no cleanup: it still treats the panel as
awake, and the composites don't put it to sleep.

## SPI device, release and driver state

- `SPI` is an `embedded-hal(-async)` `SpiDevice`, which owns CS. DC can't
  change inside a transaction, so each command byte and each data write is its
  own transaction, with DC set first. The drivers never use
  `Operation::DelayNs`, so `ExclusiveDevice::new_no_delay` works.
- `release()` returns `(spi, dc, rst, busy, delay)` and sends nothing.
- `save_state()` / `load_state()` carry a `DriverState` (the mode fields,
  `busy_timeout_ms` and the awake flag) to a new driver, for code that
  rebuilds the driver around short-lived peripherals. A new driver treats the
  panel as asleep and skips BUSY waits, so dropping the state breaks the BUSY
  handshake.

## Not supported

- OTP programming and register read-back (0x08, 0x2A, 0x2D, 0x30).
- Arbitrary command/data writes: the driver only sends the sequences above.
- Tri-color panels.
- Grayscale. Waveshare lists its 2.7″ and 2.9″ panels with four gray levels;
  the drivers and the framebuffer are 1-bpp black/white.
