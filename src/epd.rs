//! Blocking SSD1680/SSD1681 driver ([`Epd`]) and the types both drivers
//! share: the panel models ([`EpdModel`] and the `EPD*` consts), display and
//! border modes, the RAM-plane selector, [`Error`], [`DriverState`], and the
//! [`LandscapeTarget`] rotation wrappers.
//!
//! # Drawing a frame
//!
//! Declare a framebuffer type for the panel with [`crate::epd_framebuffer!`],
//! draw into it with `embedded-graphics`, and pass its bytes to the driver.
//! A new framebuffer is all [`INK`](crate::graphics::INK) (black): clear it to
//! [`PAPER`](crate::graphics::PAPER) first and draw in `INK`.
//!
//! # Refresh modes and ghosting
//!
//! - [`update_slow`](Epd::update_slow) (full refresh) flashes the panel
//!   through black and white and leaves a clean image. Use it after power-up,
//!   for a screen that changes completely, and periodically between fast
//!   refreshes.
//! - [`update_fast`](Epd::update_fast) and [`update_window`](Epd::update_window)
//!   drive only the pixels that changed, without the flashing, but leave a
//!   faint ghost of earlier images that builds up with each one. Panel
//!   vendors typically suggest a full refresh after every few (around five)
//!   fast ones; how quickly ghosting shows depends on the panel, the content
//!   and the temperature.
//!
//! # Sleep
//!
//! [`sleep`](Epd::sleep) puts the panel in deep sleep and holds RST low.
//! While it sleeps the panel ignores the bus: frame writes, refreshes and
//! other commands sent before the next [`init`](Epd::init) are lost without
//! an error, and BUSY waits return at once. [`init`](Epd::init) and the
//! `update_*` composites wake it.

use embedded_graphics::Pixel;
use embedded_graphics::draw_target::DrawTarget;
use embedded_graphics::framebuffer::Framebuffer;
use embedded_graphics::geometry::{OriginDimensions, Size};
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::pixelcolor::raw::{LittleEndian, RawU1};
use embedded_graphics::prelude::{PixelColor, Point};
use embedded_graphics::primitives::Rectangle;
use embedded_hal::delay::DelayNs;
use embedded_hal::digital::{InputPin, OutputPin};
use embedded_hal::spi::SpiDevice;

use crate::cmd;

// ---------------------------------------------------------------------------
// Model config
// ---------------------------------------------------------------------------

/// The per-panel part of what `init()` sends: geometry and the few init
/// bytes that differ between panels. Everything else in the init sequence is
/// the same for every panel.
///
/// Use one of the `EPD*` consts if it describes your panel (each names the
/// part it was written for), or build one with [`EpdModel::new`] and the
/// `with_*` methods. All of them are `const fn`, so a model can be a `const`
/// (where a bad argument is a compile error) or built at run time:
///
/// ```
/// use epd_ssd1680::epd::EpdModel;
///
/// const MY_PANEL: EpdModel = EpdModel::new(128, 296)
///     .with_update_control_1(&[0x00, 0x80]);
///
/// assert_eq!(MY_PANEL.driver_output(), [0x27, 0x01, 0x00]);
/// assert_eq!(MY_PANEL.update_control_1(), &[0x00, 0x80]);
/// ```
///
/// The fields are private, read through `const fn` getters, so every model
/// has passed the builder's checks and new settings can be added without
/// breaking callers.
///
/// ```compile_fail,E0616
/// let mut model = epd_ssd1680::epd::EPD213;
/// model.height = 300;
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct EpdModel {
    /// Panel width in pixels (source lines).
    width: usize,
    /// Panel height in pixels (gate lines).
    height: usize,
    /// The panel's RAM column shift, in bytes: added to both ends of the
    /// 0x44 X window (and to the 0x4E X counter). Zero unless the panel's
    /// visible area starts part-way into the controller's RAM row.
    x_offset: u8,
    /// Data for 0x01 (Driver Output Control): MUX = gate lines − 1 (lo, hi),
    /// then the gate scan direction byte.
    driver_output: [u8; 3],
    /// Data for 0x21 (Display Update Control 1); only the first
    /// `update_control_1_len` bytes are sent. Unused bytes stay zero, so the
    /// derived `PartialEq` compares equal models as equal.
    update_control_1: [u8; 2],
    /// How many bytes of `update_control_1` are sent: 1 or 2.
    update_control_1_len: u8,
}

impl EpdModel {
    /// A `width` × `height` panel with the SSD1680's defaults: no X offset,
    /// 0x01 = MUX `height − 1` then gate scan byte `00`, and 0x21 = `00 00`
    /// (its POR value).
    ///
    /// # Panics
    ///
    /// If `width` or `height` is 0, `height` is over 512 (the MUX field is
    /// 9 bits), or a row is more than 256 bytes (`width` over 2048; the RAM
    /// X addresses are 8 bits). In a `const` that is a compile error.
    pub const fn new(width: usize, height: usize) -> Self {
        assert!(
            width >= 1 && height >= 1,
            "EpdModel: width and height must be at least 1"
        );
        assert!(
            height <= 512,
            "EpdModel: height must be at most 512 gate lines"
        );
        let mux = height - 1;
        let model = Self {
            width,
            height,
            x_offset: 0,
            driver_output: [(mux & 0xFF) as u8, (mux >> 8) as u8, 0x00],
            update_control_1: [0x00, 0x00],
            update_control_1_len: 2,
        };
        model.check_x_range();
        model
    }

    /// The same model with RAM column shift `bytes` (see
    /// [`x_offset()`](Self::x_offset)).
    ///
    /// # Panics
    ///
    /// If `byte_width() + bytes` is over 256: the shifted row would run past
    /// the 8-bit RAM X address.
    pub const fn with_x_offset(self, bytes: u8) -> Self {
        let model = Self {
            x_offset: bytes,
            ..self
        };
        model.check_x_range();
        model
    }

    /// The same model with 0x01 (Driver Output Control) data `data`: MUX lo,
    /// MUX hi, gate scan direction. [`new`](Self::new) derives the MUX from
    /// the height; this replaces all three bytes.
    pub const fn with_driver_output(self, data: [u8; 3]) -> Self {
        Self {
            driver_output: data,
            ..self
        }
    }

    /// The same model with 0x21 (Display Update Control 1) data `data`: two
    /// bytes on the SSD1680 (A = RAM content option, B = source output
    /// mode), one on the SSD1681 (A only).
    ///
    /// # Panics
    ///
    /// If `data` is not 1 or 2 bytes long.
    pub const fn with_update_control_1(self, data: &[u8]) -> Self {
        let bytes = match *data {
            [a] => [a, 0x00],
            [a, b] => [a, b],
            _ => panic!("EpdModel: 0x21 data must be 1 or 2 bytes"),
        };
        Self {
            update_control_1: bytes,
            update_control_1_len: data.len() as u8,
            ..self
        }
    }

    /// Panel width in pixels (source lines).
    pub const fn width(&self) -> usize {
        self.width
    }

    /// Panel height in pixels (gate lines).
    pub const fn height(&self) -> usize {
        self.height
    }

    /// The panel's RAM column shift, in bytes: added to both ends of the
    /// 0x44 X window and to the 0x4E X counter. Zero unless the panel's
    /// visible area starts part-way into the controller's RAM row.
    pub const fn x_offset(&self) -> u8 {
        self.x_offset
    }

    /// The 0x01 (Driver Output Control) data `init()` sends: MUX = gate
    /// lines − 1 (lo, hi), then the gate scan direction byte.
    pub const fn driver_output(&self) -> [u8; 3] {
        self.driver_output
    }

    /// The 0x21 (Display Update Control 1) data `init()` sends: one or two
    /// bytes.
    pub const fn update_control_1(&self) -> &[u8] {
        let (sent, _) = self
            .update_control_1
            .split_at(self.update_control_1_len as usize);
        sent
    }

    /// Panic unless every RAM X address of a full row fits in a byte.
    const fn check_x_range(&self) {
        assert!(
            self.byte_width() + self.x_offset as usize <= 256,
            "EpdModel: byte_width() + x_offset must be at most 256"
        );
    }
}

impl EpdModel {
    /// Number of bytes per scan line (ceiling of width / 8).
    pub const fn byte_width(&self) -> usize {
        self.width.div_ceil(8)
    }

    /// Size of one full frame (one RAM plane) in bytes: `byte_width() * height`.
    pub const fn frame_len(&self) -> usize {
        self.byte_width() * self.height
    }

    /// The 0x44 RAM X window for columns `x..x + w`: start and end byte
    /// addresses, inclusive, shifted by [`x_offset()`](Self::x_offset).
    ///
    /// `w` must be at least 1.
    pub(crate) const fn x_window(&self, x: usize, w: usize) -> (u8, u8) {
        (
            (x / 8) as u8 + self.x_offset,
            ((x + w - 1) / 8) as u8 + self.x_offset,
        )
    }

    /// Clip `rect` (panel pixel coordinates) to the panel.
    ///
    /// Returns `None` when nothing of it is on the panel: a zero-sized rect,
    /// or one wholly outside `0, 0, width, height`.
    pub(crate) fn clip(&self, rect: Rectangle) -> Option<PixelWindow> {
        let clip_axis = |start: i32, len: u32, max: usize| {
            let start = i64::from(start);
            let lo = start.max(0);
            let hi = (start + i64::from(len)).min(max as i64);
            (lo < hi).then(|| (lo as usize, (hi - lo) as usize))
        };
        let (x, w) = clip_axis(rect.top_left.x, rect.size.width, self.width)?;
        let (y, h) = clip_axis(rect.top_left.y, rect.size.height, self.height)?;
        Some(PixelWindow { x, y, w, h })
    }
}

/// A non-empty window of panel pixels, already clipped to the panel:
/// columns `x..x + w`, rows `y..y + h`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct PixelWindow {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl PixelWindow {
    /// The frame-buffer byte columns the window touches, inclusive and
    /// without the panel's `x_offset`: the window widened outward to whole
    /// bytes.
    pub(crate) const fn byte_columns(&self) -> (usize, usize) {
        (self.x / 8, (self.x + self.w - 1) / 8)
    }
}

// ---------------------------------------------------------------------------
// Model constants
//
// Sources cited below:
// - SSD1680 datasheet Rev 0.14 (Solomon Systech): 176 sources × 296 gates.
//   0x01 MUX = A[8:0] + 1 gate lines. 0x21 B[7]: 0 = S0–S175, 1 = S8–S167.
// - SSD1681 datasheet Rev 0.13: 200 sources × 200 gates. Same command layout
//   as the SSD1680, except 0x21 takes only the A byte.
// - GxEPD2 (ZinggJM, based on Good Display's demo code): per-panel drivers
//   named below; none applies an X offset.
// - Waveshare `epd2in7_V2.py` (2.7″ V2).
// ---------------------------------------------------------------------------

/// 1.54″ 200 × 200 panel, **SSD1681** controller (not SSD1680: 200 sources is
/// more than the SSD1680 has).
///
/// Waveshare [1.54inch e-Paper V2](https://www.waveshare.com/product/displays/e-paper/epaper-3/1.54inch-e-paper.htm)
/// (SKU 12561), sold as a bare panel.
///
/// 0x01 `C7 00 00` (200 lines) and no X offset per GxEPD2 `GxEPD2_154_D67`.
/// 0x21 is the single A byte the SSD1681 defines (GxEPD2 sends no 0x21; `00`
/// is the POR value).
pub const EPD154: EpdModel = EpdModel::new(200, 200).with_update_control_1(&[0x00]);

/// 2.13″ 122 × 250 panel, SSD1680 controller.
///
/// Waveshare [2.13inch e-Paper](https://www.waveshare.com/product/displays/e-paper/epaper-3/2.13inch-e-paper.htm)
/// (SKU 12672), sold as a bare panel.
///
/// 0x01 `F9 00 00` (250 lines), 0x21 `00 80` (S8–S167) and no X offset per
/// GxEPD2 `GxEPD2_213_B74`.
pub const EPD213: EpdModel = EpdModel::new(122, 250).with_update_control_1(&[0x00, 0x80]);

/// 2.66″ 152 × 296 panel, SSD1680 controller.
///
/// Waveshare [2.66inch e-Paper](https://www.waveshare.com/product/displays/e-paper/epaper-2/2.66inch-e-paper.htm)
/// (SKU 18401), sold as a bare panel.
///
/// 0x01 `27 01 00` (296 lines), 0x21 `00 80` (S8–S167) and no X offset per
/// GxEPD2 `GxEPD2_266_GDEY0266T90`.
pub const EPD266: EpdModel = EpdModel::new(152, 296).with_update_control_1(&[0x00, 0x80]);

/// 2.7″ 176 × 264 panel, SSD1680 controller.
///
/// Waveshare [2.7inch e-Paper](https://www.waveshare.com/product/displays/e-paper/epaper-2/2.7inch-e-paper.htm)
/// (SKU 13378), sold as a bare panel.
///
/// 0x01 `07 01 00` (264 lines) and X window `00 15` (no offset) per Waveshare
/// `epd2in7_V2.py`. 0x21 B = `00` (S0–S175): the panel uses all 176 sources,
/// and GxEPD2 `GxEPD2_270_GDEY027T91` leaves 0x21 at its POR value.
pub const EPD27: EpdModel = EpdModel::new(176, 264);

/// 2.9″ 128 × 296 panel, SSD1680 controller.
///
/// Waveshare [2.9inch e-Paper](https://www.waveshare.com/product/displays/e-paper/epaper-2/2.9inch-e-paper.htm)
/// (SKU 12563), sold as a bare panel.
///
/// 0x01 `27 01 00` (296 lines) and 0x21 `00 80` (S8–S167) per GxEPD2
/// `GxEPD2_290_T94`. The one-byte X offset is **unverified** together with
/// that 0x21 setting: vendor code uses one or the other. If the image is
/// shifted by 8 pixels, use `EPD29.with_x_offset(0)`.
pub const EPD29: EpdModel = EpdModel::new(128, 296)
    .with_x_offset(1)
    .with_update_control_1(&[0x00, 0x80]);

/// Delay before the first BUSY check after a reset or a command.
///
/// The panel takes a moment to raise BUSY once it starts work; checking
/// straight away can see the line still low and return before the work has
/// begun. Both drivers' `wait_until_idle` sleep this long first.
pub const BUSY_SETTLE_MS: u32 = 20;

/// Interval between BUSY reads in the blocking driver's wait.
pub const BUSY_POLL_MS: u32 = 20;

/// Default `busy_timeout_ms`: how long a BUSY wait lasts before it fails with
/// [`Error::BusyTimeout`].
///
/// A full refresh takes a few seconds (longer in the cold) and VCOM sensing
/// holds BUSY for up to 16 s, so 30 s is clear of every normal wait.
pub const BUSY_TIMEOUT_DEFAULT_MS: u32 = 30_000;

// ---------------------------------------------------------------------------
// Landscape drawing wrapper
// ---------------------------------------------------------------------------

/// Shared CW-rotation core used by both [`LandscapeTarget`] (owned inner
/// target) and [`LandscapeTargetMut`] (borrowed inner target).
///
/// The two wrapper types can't share a single `DrawTarget` impl generic over
/// "owned or borrowed" — see the coherence note on [`LandscapeTargetMut`] —
/// so the actual coordinate math lives here once and both impls just forward
/// into it. The portrait dimensions are read from `inner` on every call.
fn rotate_and_draw<D, I, C>(inner: &mut D, pixels: I) -> Result<(), D::Error>
where
    D: DrawTarget<Color = C>,
    I: IntoIterator<Item = Pixel<C>>,
    C: PixelColor,
{
    let portrait = inner.bounding_box().size;
    let pw = portrait.width as i32;
    let lw = portrait.height as i32;
    let lh = portrait.width as i32;
    inner.draw_iter(pixels.into_iter().filter_map(|Pixel(pt, color)| {
        if pt.x < 0 || pt.y < 0 || pt.x >= lw || pt.y >= lh {
            return None;
        }
        Some(Pixel(Point::new(pw - 1 - pt.y, pt.x), color))
    }))
}

/// The portrait rectangle covering landscape rectangle `r`, for a portrait
/// target `portrait_width` pixels wide. Shared by both wrappers'
/// `portrait_rect`.
///
/// Top-left `(lx, ly)`, size `(lw, lh)` → top-left `(W − ly − lh, lx)`,
/// size `(lh, lw)`: the same CW rotation as `rotate_and_draw`, applied to
/// the rectangle's corners. Not clipped.
fn landscape_to_portrait_rect(portrait_width: u32, r: Rectangle) -> Rectangle {
    let x = i64::from(portrait_width) - i64::from(r.top_left.y) - i64::from(r.size.height);
    let x = x.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    Rectangle::new(
        Point::new(x, r.top_left.x),
        Size::new(r.size.height, r.size.width),
    )
}

/// Wraps an owned portrait `DrawTarget` and exposes a landscape coordinate
/// space, rotating pixels 90° clockwise before forwarding them to the inner
/// target.
///
/// Coordinate mapping (CW):  landscape (lx, ly) → portrait (W-1-ly, lx)
/// where W is the portrait width. The portrait dimensions come from the
/// inner target's own size.
///
/// `fb` is consumed by [`LandscapeTarget::new`]; call [`LandscapeTarget::data`]
/// (available when the inner target is a [`Framebuffer`], e.g. one
/// declared via [`crate::epd_framebuffer!`]) to retrieve the packed bytes
/// once you're done drawing, or [`LandscapeTarget::into_inner`] to get the
/// target itself back:
///
/// ```
/// use embedded_graphics::mono_font::{MonoTextStyle, ascii::FONT_6X10};
/// use embedded_graphics::prelude::*;
/// use embedded_graphics::text::Text;
/// use epd_ssd1680::epd::{EPD213, LandscapeTarget};
/// use epd_ssd1680::graphics::{INK, PAPER};
///
/// epd_ssd1680::epd_framebuffer!(MyFb, EPD213);
///
/// let style = MonoTextStyle::new(&FONT_6X10, INK);
/// let mut ls = LandscapeTarget::new(MyFb::new());
/// ls.clear(PAPER).unwrap(); // a new framebuffer is all black
/// Text::new("hello", Point::zero(), style).draw(&mut ls).unwrap();
/// let _bytes: &[u8] = ls.data();
/// ```
///
/// If you'd rather keep `fb` itself accessible after drawing (e.g. to reuse
/// it across frames), see [`LandscapeTarget::borrowed`] /
/// [`LandscapeTargetMut`] instead.
#[derive(Debug)]
pub struct LandscapeTarget<T> {
    inner: T,
}

impl<T> LandscapeTarget<T> {
    /// Wrap an owned `T`, consuming it. See the type-level docs for the full
    /// example; use [`LandscapeTarget::borrowed`] instead if you need `T`
    /// back afterwards.
    pub fn new(inner: T) -> Self {
        Self { inner }
    }

    /// Unwrap, returning the inner target.
    pub fn into_inner(self) -> T {
        self.inner
    }

    /// Map a rectangle in this wrapper's landscape coordinates to the
    /// portrait (panel-native) rectangle covering the same pixels, for the
    /// drivers' window methods (`update_window`, `send_window`).
    ///
    /// Top-left `(lx, ly)`, size `(lw, lh)` → top-left `(W − ly − lh, lx)`,
    /// size `(lh, lw)`, where W is the portrait width. The result isn't
    /// clipped; the drivers clip it to the panel.
    ///
    /// A landscape row band becomes a narrow, full-height portrait window,
    /// and the drivers' widening to whole bytes applies to landscape *y*
    /// (portrait x).
    pub fn portrait_rect(&self, landscape: Rectangle) -> Rectangle
    where
        T: DrawTarget,
    {
        landscape_to_portrait_rect(self.inner.bounding_box().size.width, landscape)
    }

    /// Wrap a mutable borrow of `T` instead of consuming it, returning a
    /// [`LandscapeTargetMut`]. `inner` remains directly accessible (e.g.
    /// `inner.data()`) once the returned wrapper is dropped.
    ///
    /// ```
    /// use embedded_graphics::mono_font::{MonoTextStyle, ascii::FONT_6X10};
    /// use embedded_graphics::prelude::*;
    /// use embedded_graphics::text::Text;
    /// use epd_ssd1680::epd::{EPD213, LandscapeTarget};
    /// use epd_ssd1680::graphics::{INK, PAPER};
    ///
    /// epd_ssd1680::epd_framebuffer!(MyFb, EPD213);
    ///
    /// let style = MonoTextStyle::new(&FONT_6X10, INK);
    /// let mut fb = MyFb::new();
    /// fb.clear(PAPER).unwrap(); // a new framebuffer is all black
    /// let mut ls = LandscapeTarget::borrowed(&mut fb);
    /// Text::new("hello", Point::zero(), style).draw(&mut ls).unwrap();
    /// let _bytes: &[u8] = fb.data();
    /// ```
    pub fn borrowed(inner: &mut T) -> LandscapeTargetMut<'_, T> {
        LandscapeTargetMut::new(inner)
    }
}

/// Owned-framebuffer convenience accessor for the packed RAM bytes.
///
/// Generic over the framebuffer's const dimensions so it works for any panel
/// size produced by the [`crate::epd_framebuffer!`] macro.
impl<const W: usize, const H: usize, const N: usize>
    LandscapeTarget<Framebuffer<BinaryColor, RawU1, LittleEndian, W, H, N>>
{
    /// The framebuffer's packed bytes, ready for
    /// [`send_frame`](Epd::send_frame) or an `update_*` composite.
    pub fn data(&self) -> &[u8; N] {
        self.inner.data()
    }
}

impl<T, C> DrawTarget for LandscapeTarget<T>
where
    T: DrawTarget<Color = C>,
    C: PixelColor,
{
    type Color = C;
    type Error = T::Error;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<C>>,
    {
        rotate_and_draw(&mut self.inner, pixels)
    }
}

impl<T> OriginDimensions for LandscapeTarget<T>
where
    T: DrawTarget,
{
    fn size(&self) -> Size {
        let portrait = self.inner.bounding_box().size;
        Size::new(portrait.height, portrait.width)
    }
}

/// Borrowed-inner-target counterpart to [`LandscapeTarget`]: wraps a mutable
/// borrow of `T` (rather than owning it) so the original value remains
/// directly usable — e.g. `fb.data()` — once this wrapper is dropped.
/// Construct one via [`LandscapeTarget::borrowed`].
///
/// This is a separate type because a second `DrawTarget` impl for
/// `LandscapeTarget<&mut U>` would overlap the generic one under Rust's
/// coherence rules (`E0119`). Both types share the same rotation code.
#[derive(Debug)]
pub struct LandscapeTargetMut<'a, T> {
    inner: &'a mut T,
}

impl<'a, T> LandscapeTargetMut<'a, T> {
    /// Wrap a mutable borrow of `inner`; [`LandscapeTarget::borrowed`] is the
    /// public way in.
    pub(crate) fn new(inner: &'a mut T) -> Self {
        Self { inner }
    }

    /// Map a rectangle in this wrapper's landscape coordinates to the
    /// portrait (panel-native) rectangle covering the same pixels, for the
    /// drivers' window methods (`update_window`, `send_window`).
    ///
    /// Top-left `(lx, ly)`, size `(lw, lh)` → top-left `(W − ly − lh, lx)`,
    /// size `(lh, lw)`, where W is the portrait width. The result isn't
    /// clipped; the drivers clip it to the panel.
    ///
    /// A landscape row band becomes a narrow, full-height portrait window,
    /// and the drivers' widening to whole bytes applies to landscape *y*
    /// (portrait x).
    ///
    /// The result is `Copy` and doesn't borrow the wrapper, so compute it
    /// while drawing and pass it on once the framebuffer is free again:
    ///
    /// ```
    /// use embedded_graphics::mono_font::{MonoTextStyle, ascii::FONT_6X10};
    /// use embedded_graphics::prelude::*;
    /// use embedded_graphics::primitives::Rectangle;
    /// use embedded_graphics::text::{Baseline, Text};
    /// use epd_ssd1680::epd::{EPD213, LandscapeTarget};
    /// use epd_ssd1680::graphics::{INK, PAPER};
    ///
    /// epd_ssd1680::epd_framebuffer!(MyFb, EPD213);
    ///
    /// let style = MonoTextStyle::new(&FONT_6X10, INK);
    /// let mut fb = MyFb::new();
    /// fb.clear(PAPER).unwrap();
    /// let mut ls = LandscapeTarget::borrowed(&mut fb);
    /// let text = Text::with_baseline("12:34", Point::new(20, 30), style, Baseline::Top);
    /// text.draw(&mut ls).unwrap();
    /// let window = ls.portrait_rect(text.bounding_box());
    ///
    /// // 30 px wide, 10 px tall in landscape → 10 wide, 30 tall in portrait,
    /// // at x = 122 - 30 - 10.
    /// assert_eq!(window, Rectangle::new(Point::new(82, 20), Size::new(10, 30)));
    /// // then: epd.update_window(fb.data(), window)?;
    /// let _bytes: &[u8] = fb.data();
    /// ```
    pub fn portrait_rect(&self, landscape: Rectangle) -> Rectangle
    where
        T: DrawTarget,
    {
        landscape_to_portrait_rect(self.inner.bounding_box().size.width, landscape)
    }
}

impl<'a, T, C> DrawTarget for LandscapeTargetMut<'a, T>
where
    T: DrawTarget<Color = C>,
    C: PixelColor,
{
    type Color = C;
    type Error = T::Error;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<C>>,
    {
        rotate_and_draw(self.inner, pixels)
    }
}

impl<'a, T> OriginDimensions for LandscapeTargetMut<'a, T>
where
    T: DrawTarget,
{
    fn size(&self) -> Size {
        let portrait = self.inner.bounding_box().size;
        Size::new(portrait.height, portrait.width)
    }
}

// ---------------------------------------------------------------------------
// Display mode
// ---------------------------------------------------------------------------

/// The refresh waveform [`init`](Epd::init) and
/// [`display_frame`](Epd::display_frame) use, selected by the drivers'
/// `display_mode` field. The `update_*` composites ignore it.
///
/// Each mode is a Display Update Control 2 (0x22) byte sent before Master
/// Activation (0x20).
///
/// More modes may be added, so a `match` on it needs a wildcard arm.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[non_exhaustive]
pub enum DisplayMode {
    /// Full refresh with the panel's built-in (OTP) waveform; 0x22 `F7`.
    /// Slow and flashing, but clears ghosting. The default.
    #[default]
    Slow,
    /// Fast (differential) refresh with the panel's built-in fast waveform;
    /// 0x22 `FF`. Drives only the pixels that differ between the two RAM
    /// planes (see [`DisplayRam`]).
    Fast,
    /// Refresh with the caller's waveform LUT (`custom_lut`), which
    /// [`init`](Epd::init) uploads; 0x22 `CF` (doesn't load a LUT from OTP).
    Custom,
}

// ---------------------------------------------------------------------------
// Border waveform control
// ---------------------------------------------------------------------------

/// One of the four fixed drive levels the panel border can be pinned to when
/// [`BorderMode::FixLevel`] is selected (0x3C bits 5:4).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FixLevel {
    /// VSS (ground).
    Vss = 0b00,
    /// VSH1, the first positive source voltage.
    Vsh1 = 0b01,
    /// VSL, the negative source voltage.
    Vsl = 0b10,
    /// VSH2, the second positive source voltage.
    Vsh2 = 0b11,
}

/// Border Waveform Control (register 0x3C): how the panel drives the border
/// (VBD) during a display update.
///
/// Bit layout of the data byte:
///
/// | Bits | Field |
/// |------|-------|
/// | 7:6  | VBD option: `00` GS transition, `01` fix level, `10` VCOM, `11` HiZ |
/// | 5:4  | Fix level: `00` VSS, `01` VSH1, `10` VSL, `11` VSH2 |
/// | 3    | Always `0` |
/// | 2    | GS transition control: `0` follow the LUT, output VCOM @ RED; `1` follow the LUT |
/// | 1:0  | GS transition LUT group: LUT0 … LUT3 |
///
/// Bits 5:4 are used only by [`FixLevel`](BorderMode::FixLevel), bits 2:0
/// only by [`GsTransition`](BorderMode::GsTransition); the driver sends them
/// as `0` otherwise.
///
/// The [`FixLevel`](BorderMode::FixLevel) and
/// [`GsTransition`](BorderMode::GsTransition) encodings follow the datasheet
/// but have not been checked on a panel yet.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum BorderMode {
    /// Border follows a grayscale transition driven by waveform LUT group
    /// `lut`, same as the rest of the update. Vendor init code for these
    /// panels sends `05`: `{ lut: 1, vcom_at_red: false }`.
    GsTransition {
        /// LUT group index, 0-3 (bits 1:0); masked to 2 bits.
        lut: u8,
        /// `true` (bit 2 = `0`): follow the LUT, but output VCOM during the
        /// red phase. `false` (bit 2 = `1`): follow the LUT throughout.
        vcom_at_red: bool,
    },
    /// Border pinned to one fixed level for the whole update, which avoids a
    /// visible border flash on fast refreshes.
    FixLevel(FixLevel),
    /// Border driven to VCOM.
    Vcom,
    /// Border left high-impedance (floating). This is the POR default.
    #[default]
    HiZ,
}

impl BorderMode {
    /// Encode this mode into the single data byte written after command 0x3C.
    pub(crate) const fn to_byte(self) -> u8 {
        match self {
            BorderMode::GsTransition { lut, vcom_at_red } => {
                let follow_lut = if vcom_at_red { 0 } else { 1 << 2 };
                follow_lut | (lut & 0b11)
            }
            BorderMode::FixLevel(level) => (0b01 << 6) | ((level as u8) << 4),
            BorderMode::Vcom => 0b10 << 6,
            BorderMode::HiZ => 0b11 << 6,
        }
    }
}

// ---------------------------------------------------------------------------
// Data entry mode
// ---------------------------------------------------------------------------

/// Data Entry Mode Setting (register 0x11) byte sent on every `init()`:
/// X increment, Y increment, X-mode (`AM = 0`, `ID[1:0] = 11`).
///
/// Fixed, not configurable: `set_update_area` puts the address counter at the
/// window's start corner and `send_frame` streams a row-major frame, which
/// only lines up with this mode.
pub(crate) const DATA_ENTRY_MODE: u8 = 0x03;

// ---------------------------------------------------------------------------
// VCOM sensing
// ---------------------------------------------------------------------------

/// Shortest VCOM Sense Duration (register 0x29), in seconds. The SSD1680's
/// `A[3:0]` field is 4 bits, encoding `duration = A[3:0] + 1`.
pub const VCOM_SENSE_DURATION_MIN_SECS: u8 = 1;
/// Longest VCOM Sense Duration (register 0x29), in seconds.
pub const VCOM_SENSE_DURATION_MAX_SECS: u8 = 16;

/// POR/driver default VCOM Sense Duration: `A[3:0] = 9h` → 10 seconds, per
/// the SSD1680 datasheet's Command Table entry for register 0x29.
pub const VCOM_SENSE_DURATION_DEFAULT_SECS: u8 = 10;

/// Encode a VCOM Sense Duration (seconds, clamped to
/// [`VCOM_SENSE_DURATION_MIN_SECS`]..=[`VCOM_SENSE_DURATION_MAX_SECS`]) into
/// the single data byte written after command 0x29.
///
/// Per the SSD1680 datasheet, the byte's high nibble is fixed `4h` (only D6
/// set), D3:D0 is `A[3:0]`, and `duration (sec) = A[3:0] + 1`. E.g. the POR
/// default `A[3:0] = 9h` encodes to byte `0x49` for a 10 second duration.
pub(crate) const fn vcom_sense_duration_byte(secs: u8) -> u8 {
    0x40 | (clamp_vcom_sense_secs(secs) - 1)
}

/// Clamp a VCOM Sense Duration to
/// [`VCOM_SENSE_DURATION_MIN_SECS`]..=[`VCOM_SENSE_DURATION_MAX_SECS`].
const fn clamp_vcom_sense_secs(secs: u8) -> u8 {
    if secs < VCOM_SENSE_DURATION_MIN_SECS {
        VCOM_SENSE_DURATION_MIN_SECS
    } else if secs > VCOM_SENSE_DURATION_MAX_SECS {
        VCOM_SENSE_DURATION_MAX_SECS
    } else {
        secs
    }
}

/// BUSY timeout for a `sense_vcom(true)` wait: `busy_timeout_ms` plus the
/// (clamped) sense duration, so a short timeout can't fail a sense that is
/// working as configured.
pub(crate) const fn vcom_sense_timeout_ms(busy_timeout_ms: u32, secs: u8) -> u32 {
    busy_timeout_ms.saturating_add(clamp_vcom_sense_secs(secs) as u32 * 1000)
}

/// Fixed glitch-reduction register pair written by command 0x2B (Write
/// Register for VCOM Control) before sensing.
///
/// The SSD1680 datasheet specifies these two byte values directly ("Two
/// data bytes D04h and D63h should be set for this command") rather than
/// describing a caller-tunable range.
pub(crate) const VCOM_CONTROL_BYTES: [u8; 2] = [0x04, 0x63];

// ---------------------------------------------------------------------------
// Display RAM plane
// ---------------------------------------------------------------------------

/// Which panel RAM plane(s) a frame write or fill targets.
///
/// The SSD1680 has two RAM planes. On the black/white panels this crate
/// supports (every shipped [`EpdModel`]), 0x24 holds the image to display
/// and 0x26 holds the *previous* image: a fast refresh drives only the pixels
/// that differ between the two, while a full refresh ignores 0x26. The
/// [`update_slow`](Epd::update_slow) / [`update_fast`](Epd::update_fast)
/// composites, and [`update_window`](Epd::update_window) for a sub-window,
/// keep 0x26 equal to the image on the glass; callers using the low-level
/// API ([`send_frame_to`](Epd::send_frame_to),
/// [`send_window_to`](Epd::send_window_to), [`clear_to`](Epd::clear_to))
/// must do the same themselves.
///
/// Tri-color (black/white/red) panels are not supported: on those, 0x26 is
/// the red plane, and writing a B/W frame to it would paint it red.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DisplayRam {
    /// Black/white "new image" plane (command 0x24).
    Bw,
    /// "Previous image" plane on B/W panels; the red plane on tri-color
    /// panels (command 0x26).
    Red,
    /// Both planes: 0x24, then 0x26.
    Both,
}

impl DisplayRam {
    /// The RAM write command(s) for this selection, in the order they are sent.
    pub(crate) const fn commands(self) -> &'static [u8] {
        match self {
            DisplayRam::Bw => &[cmd::WRITE_RAM_BW],
            DisplayRam::Red => &[cmd::WRITE_RAM_RED],
            DisplayRam::Both => &[cmd::WRITE_RAM_BW, cmd::WRITE_RAM_RED],
        }
    }
}

/// Size of the stack buffer [`Epd::clear_to`] fills RAM from, in bytes: a
/// clear takes `ceil(plane size / FILL_CHUNK)` SPI writes per plane.
pub(crate) const FILL_CHUNK: usize = 64;

// ---------------------------------------------------------------------------
// Error type
// ---------------------------------------------------------------------------

/// Errors from [`Epd`] and `EpdAsync`.
///
/// `SpiE` is the SPI device's error type and `PinE` the GPIO pins' error
/// type (see [`Pin`](Self::Pin)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error<SpiE, PinE> {
    /// The SPI device failed.
    Spi(SpiE),
    /// The DC, RST or BUSY pin failed.
    ///
    /// The drivers require all three pins to share one error type, as a
    /// HAL's GPIO pins do (often `Infallible`). A pin with a different error
    /// type (one on an I/O expander, say) needs an adapter that maps its
    /// error to the others'.
    Pin(PinE),
    /// BUSY stayed high for longer than the driver's `busy_timeout_ms`.
    ///
    /// The driver sends nothing more after it and still treats the panel as
    /// awake, but the panel's state is unknown: call `init()` to retry (it
    /// resets the panel) or `sleep()` to stop.
    BusyTimeout,
    /// The frame is not [`EpdModel::frame_len`] bytes long. Nothing was sent.
    BadFrameLength {
        /// The panel's frame length, in bytes.
        expected: usize,
        /// The length of the frame passed in.
        actual: usize,
    },
    /// [`DisplayMode::Custom`] is selected and `custom_lut` is `None`.
    /// Nothing was sent.
    MissingLut,
}

impl<SpiE: core::fmt::Debug, PinE: core::fmt::Debug> core::fmt::Display for Error<SpiE, PinE> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Error::Spi(e) => write!(f, "SPI error: {e:?}"),
            Error::Pin(e) => write!(f, "pin error: {e:?}"),
            Error::BusyTimeout => f.write_str("timed out waiting for BUSY to go low"),
            Error::BadFrameLength { expected, actual } => {
                write!(f, "frame is {actual} bytes, the panel needs {expected}")
            }
            Error::MissingLut => f.write_str("custom display mode selected with no LUT"),
        }
    }
}

impl<SpiE: core::fmt::Debug, PinE: core::fmt::Debug> core::error::Error for Error<SpiE, PinE> {}

/// Return [`Error::BadFrameLength`] unless `frame` is exactly
/// `model.frame_len()` bytes.
pub(crate) fn check_frame_len<SpiE, PinE>(
    model: &EpdModel,
    frame: &[u8],
) -> Result<(), Error<SpiE, PinE>> {
    let expected = model.frame_len();
    if frame.len() == expected {
        Ok(())
    } else {
        Err(Error::BadFrameLength {
            expected,
            actual: frame.len(),
        })
    }
}

// ---------------------------------------------------------------------------
// Driver state
// ---------------------------------------------------------------------------

/// The software state of an [`Epd`] or `EpdAsync` driver: the mode fields
/// and whether the panel is awake.
///
/// For callers that build a new driver around short-lived peripherals (for
/// example an SPI peripheral or BUSY input created per update and dropped
/// afterwards). A new driver starts from the defaults, so without this the
/// mode fields would reset and the driver would treat the panel as asleep,
/// skipping its BUSY waits. Capture it with `save_state` before dropping or
/// [`release`](Epd::release)-ing the driver, and restore it with
/// `load_state` on the next one.
///
/// The mode fields are public; whether the panel is awake is the driver's
/// own bookkeeping and can only be read ([`is_awake`](Self::is_awake)). So a
/// `DriverState` comes from [`Default`] or `save_state`, never a struct
/// literal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DriverState {
    /// The driver's `display_mode`.
    pub display_mode: DisplayMode,
    /// The driver's `custom_lut`.
    pub custom_lut: Option<&'static [u8; 159]>,
    /// The driver's `border_mode`.
    pub border_mode: BorderMode,
    /// The driver's `vcom_sense_duration_secs`.
    pub vcom_sense_duration_secs: u8,
    /// The driver's `busy_timeout_ms`.
    pub busy_timeout_ms: u32,
    /// Whether the panel is awake (between `init` and `sleep`). A driver
    /// that thinks the panel is asleep skips its BUSY waits.
    pub(crate) awake: bool,
}

impl DriverState {
    /// Whether the driver it was saved from treated the panel as awake
    /// (between `init` and `sleep`). `false` for [`DriverState::default`].
    pub const fn is_awake(&self) -> bool {
        self.awake
    }
}

impl Default for DriverState {
    fn default() -> Self {
        Self {
            display_mode: DisplayMode::default(),
            custom_lut: None,
            border_mode: BorderMode::default(),
            vcom_sense_duration_secs: VCOM_SENSE_DURATION_DEFAULT_SECS,
            busy_timeout_ms: BUSY_TIMEOUT_DEFAULT_MS,
            awake: false,
        }
    }
}

// ---------------------------------------------------------------------------
// Driver
// ---------------------------------------------------------------------------

// `Epd`'s methods other than `wait_idle`, generated from the async driver's
// by `tools/unasync.py`.
mod driver;

/// SSD1680 e-paper driver.
///
/// Generic over an SPI device, two output pins (DC, RST), one input pin
/// (BUSY), and a delay provider, all `embedded-hal 1.0` traits. The SPI
/// device owns chip select: wrap a bus and CS pin in
/// `embedded_hal_bus::spi::ExclusiveDevice`, or use a shared-bus device.
/// Each command byte and each data write is its own SPI transaction, with
/// DC set before it. The three pins must share one error type (see
/// [`Error::Pin`]).
///
/// The BUSY pin is polled — `wait_until_idle` spins with `delay` until the
/// pin goes low, or fails with [`Error::BusyTimeout`] after
/// [`busy_timeout_ms`](Self::busy_timeout_ms).  For interrupt-driven
/// operation, wrap the busy pin in a HAL-specific type that also implements
/// `InputPin`, call `display_frame(false)` to skip the wait, and wait on the
/// pin through [`busy_pin`](Self::busy_pin).
pub struct Epd<SPI, DC, RST, BUSY, D> {
    model: EpdModel,
    spi: SPI,
    dc: DC,
    rst: RST,
    busy: BUSY,
    delay: D,
    /// The waveform [`init`](Self::init) and
    /// [`display_frame`](Self::display_frame) use. Defaults to
    /// [`DisplayMode::Slow`]; the `update_*` composites ignore it.
    pub display_mode: DisplayMode,
    /// The 159-byte waveform LUT for [`DisplayMode::Custom`] (see
    /// [`crate::epd_waveform!`]). Defaults to `None`.
    pub custom_lut: Option<&'static [u8; 159]>,
    /// Border/VBD drive mode, sent via command 0x3C on every `init()`.
    /// Defaults to [`BorderMode::HiZ`], matching the panel's POR default.
    pub border_mode: BorderMode,
    /// VCOM Sense Duration (seconds, 1-16), sent via command 0x29 whenever
    /// [`sense_vcom`](Self::sense_vcom) is called. Defaults to
    /// [`VCOM_SENSE_DURATION_DEFAULT_SECS`] (10s), the SSD1680 datasheet's
    /// own POR default. Unlike `border_mode`, this is *not* applied
    /// automatically by `init()` — VCOM sensing is an on-demand hardware
    /// trigger, not a persistent mode.
    pub vcom_sense_duration_secs: u8,
    /// How long a BUSY wait lasts, in milliseconds, before it fails with
    /// [`Error::BusyTimeout`]. Counted from after the [`BUSY_SETTLE_MS`]
    /// delay, and rounded up to a multiple of [`BUSY_POLL_MS`]. Defaults to
    /// [`BUSY_TIMEOUT_DEFAULT_MS`] (30 s); `u32::MAX` (about 49 days) means
    /// no timeout.
    pub busy_timeout_ms: u32,
    /// Tracks whether the panel is awake. The BUSY pin is unreliable while
    /// the panel sleeps, so `is_busy()` / `wait_until_idle()` short-circuit
    /// to "not busy" while this is `false`.
    awake: bool,
}

impl<SPI, DC, RST, BUSY, D> Epd<SPI, DC, RST, BUSY, D>
where
    SPI: SpiDevice,
    DC: OutputPin,
    RST: OutputPin<Error = DC::Error>,
    BUSY: InputPin<Error = DC::Error>,
    D: DelayNs,
{
    /// [`wait_until_idle`](Self::wait_until_idle), with `timeout_ms` in place
    /// of `busy_timeout_ms`.
    fn wait_idle(&mut self, timeout_ms: u32) -> Result<(), Error<SPI::Error, DC::Error>> {
        if !self.awake {
            return Ok(());
        }
        self.delay.delay_ms(BUSY_SETTLE_MS);
        let mut waited = 0u32;
        while self.busy.is_high().map_err(Error::Pin)? {
            if waited >= timeout_ms {
                return Err(Error::BusyTimeout);
            }
            self.delay.delay_ms(BUSY_POLL_MS);
            waited = waited.saturating_add(BUSY_POLL_MS);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------
//
// Pure encoding/computation logic and the `LandscapeTarget` coordinate math.
// The command streams `Epd` sends are tested against recording mocks in
// `crate::driver_tests`.
#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::vec::Vec;

    // -----------------------------------------------------------------
    // BorderMode / FixLevel (register 0x3C)
    // -----------------------------------------------------------------

    #[test]
    fn border_mode_gs_transition_encodes_lut_group_and_control_bit() {
        for lut in 0..4u8 {
            let at_red = BorderMode::GsTransition {
                lut,
                vcom_at_red: true,
            };
            let follow = BorderMode::GsTransition {
                lut,
                vcom_at_red: false,
            };
            assert_eq!(at_red.to_byte(), lut, "lut {lut}, vcom_at_red");
            assert_eq!(follow.to_byte(), 0x04 | lut, "lut {lut}, follow LUT");
        }
        // The vendor full-refresh value.
        let vendor = BorderMode::GsTransition {
            lut: 1,
            vcom_at_red: false,
        };
        assert_eq!(vendor.to_byte(), 0x05);
        // lut is masked to 2 bits.
        let masked = BorderMode::GsTransition {
            lut: 0b1101,
            vcom_at_red: true,
        };
        assert_eq!(masked.to_byte(), 0x01);
    }

    #[test]
    fn border_mode_fix_level_encodes_vbd_select_and_level_in_bits_5_4() {
        assert_eq!(BorderMode::FixLevel(FixLevel::Vss).to_byte(), 0x40);
        assert_eq!(BorderMode::FixLevel(FixLevel::Vsh1).to_byte(), 0x50);
        assert_eq!(BorderMode::FixLevel(FixLevel::Vsl).to_byte(), 0x60);
        assert_eq!(BorderMode::FixLevel(FixLevel::Vsh2).to_byte(), 0x70);
    }

    #[test]
    fn border_mode_vcom_and_hiz_encode_vbd_select_only() {
        assert_eq!(BorderMode::Vcom.to_byte(), 0x80);
        assert_eq!(BorderMode::HiZ.to_byte(), 0xC0);
    }

    #[test]
    fn border_mode_default_is_hiz() {
        assert_eq!(BorderMode::default(), BorderMode::HiZ);
    }

    // -----------------------------------------------------------------
    // Data entry mode (register 0x11)
    // -----------------------------------------------------------------

    #[test]
    fn data_entry_mode_is_x_y_increment_x_mode() {
        // AM = 0 (X-mode), ID1 = 1 (Y increment), ID0 = 1 (X increment): the
        // only layout `set_update_area` and `send_frame` produce correctly.
        let (am, id1, id0) = (0, 1, 1);
        assert_eq!(DATA_ENTRY_MODE, (am << 2) | (id1 << 1) | id0);
    }

    // -----------------------------------------------------------------
    // VCOM sensing (registers 0x28/0x29/0x2B)
    // -----------------------------------------------------------------

    #[test]
    fn vcom_sense_duration_byte_matches_documented_default() {
        // POR default: A[3:0] = 9h -> 10 second duration -> byte 0x49.
        assert_eq!(
            vcom_sense_duration_byte(VCOM_SENSE_DURATION_DEFAULT_SECS),
            0x49
        );
    }

    #[test]
    fn vcom_sense_duration_byte_covers_full_range() {
        assert_eq!(vcom_sense_duration_byte(1), 0x40);
        assert_eq!(vcom_sense_duration_byte(16), 0x4F);
    }

    #[test]
    fn vcom_sense_duration_byte_clamps_out_of_range_input() {
        assert_eq!(
            vcom_sense_duration_byte(0),
            vcom_sense_duration_byte(VCOM_SENSE_DURATION_MIN_SECS)
        );
        assert_eq!(
            vcom_sense_duration_byte(255),
            vcom_sense_duration_byte(VCOM_SENSE_DURATION_MAX_SECS)
        );
    }

    // -----------------------------------------------------------------
    // Error
    // -----------------------------------------------------------------

    #[test]
    fn error_display_names_the_failure() {
        use std::string::ToString;
        type E = Error<u8, bool>;
        assert_eq!(E::Spi(7).to_string(), "SPI error: 7");
        assert_eq!(E::Pin(true).to_string(), "pin error: true");
        assert_eq!(
            E::BadFrameLength {
                expected: 4000,
                actual: 2
            }
            .to_string(),
            "frame is 2 bytes, the panel needs 4000"
        );
        assert!(!E::BusyTimeout.to_string().is_empty());
        assert!(!E::MissingLut.to_string().is_empty());
    }

    #[test]
    fn vcom_sense_timeout_adds_the_clamped_duration() {
        assert_eq!(vcom_sense_timeout_ms(100, 4), 4100);
        assert_eq!(vcom_sense_timeout_ms(100, 0), 1100);
        assert_eq!(vcom_sense_timeout_ms(100, 200), 16_100);
        assert_eq!(vcom_sense_timeout_ms(u32::MAX, 10), u32::MAX);
    }

    // -----------------------------------------------------------------
    // EpdModel panel constants
    // -----------------------------------------------------------------

    #[test]
    fn panel_consts_keep_their_init_bytes() {
        // (model, 0x01 data, 0x21 data, x_offset): the bytes each panel was
        // declared with before the builder existed.
        let cases: [(EpdModel, [u8; 3], &[u8], u8); 5] = [
            (EPD154, [0xC7, 0x00, 0x00], &[0x00], 0),
            (EPD213, [0xF9, 0x00, 0x00], &[0x00, 0x80], 0),
            (EPD266, [0x27, 0x01, 0x00], &[0x00, 0x80], 0),
            (EPD27, [0x07, 0x01, 0x00], &[0x00, 0x00], 0),
            (EPD29, [0x27, 0x01, 0x00], &[0x00, 0x80], 1),
        ];
        for (model, driver_output, update_control_1, x_offset) in cases {
            assert_eq!(model.driver_output(), driver_output, "{model:?}");
            assert_eq!(model.update_control_1(), update_control_1, "{model:?}");
            assert_eq!(model.x_offset(), x_offset, "{model:?}");
        }
    }

    #[test]
    fn new_derives_the_mux_from_the_height() {
        assert_eq!(EpdModel::new(176, 264).driver_output(), [0x07, 0x01, 0x00]);
        assert_eq!(EpdModel::new(8, 1).driver_output(), [0x00, 0x00, 0x00]);
        assert_eq!(EpdModel::new(8, 512).driver_output(), [0xFF, 0x01, 0x00]);
        let m = EpdModel::new(176, 264);
        assert_eq!((m.width(), m.height(), m.x_offset()), (176, 264, 0));
        assert_eq!(m.update_control_1(), &[0x00, 0x00]);
    }

    #[test]
    fn builder_methods_set_one_field_each() {
        let m = EpdModel::new(122, 250)
            .with_x_offset(3)
            .with_driver_output([0x01, 0x02, 0x03]);
        assert_eq!(m.x_offset(), 3);
        assert_eq!(m.driver_output(), [0x01, 0x02, 0x03]);
        assert_eq!((m.width(), m.height()), (122, 250));
    }

    #[test]
    fn update_control_1_reads_back_one_or_two_bytes() {
        let one = EpdModel::new(200, 200).with_update_control_1(&[0x40]);
        assert_eq!(one.update_control_1(), &[0x40]);
        let two = EpdModel::new(200, 200).with_update_control_1(&[0x40, 0x80]);
        assert_eq!(two.update_control_1(), &[0x40, 0x80]);
        // Going from two bytes to one clears the second, so the models
        // compare equal however they were built.
        assert_eq!(two.with_update_control_1(&[0x40]), one);
        assert_ne!(one, two);
    }

    #[test]
    fn models_built_the_same_way_compare_equal() {
        let build = || EpdModel::new(122, 250).with_update_control_1(&[0x00, 0x80]);
        assert_eq!(build(), build());
        assert_eq!(build(), EPD213);
        assert_ne!(EPD213, EPD213.with_x_offset(1));
    }

    #[test]
    #[should_panic(expected = "at least 1")]
    fn new_rejects_a_zero_width() {
        let _ = EpdModel::new(0, 10);
    }

    #[test]
    #[should_panic(expected = "at least 1")]
    fn new_rejects_a_zero_height() {
        let _ = EpdModel::new(10, 0);
    }

    #[test]
    #[should_panic(expected = "at most 512")]
    fn new_rejects_more_than_512_gate_lines() {
        let _ = EpdModel::new(10, 513);
    }

    #[test]
    #[should_panic(expected = "at most 256")]
    fn new_rejects_a_row_wider_than_the_x_address() {
        let _ = EpdModel::new(2049, 10);
    }

    #[test]
    fn x_offset_may_fill_the_x_address_range() {
        // 16 bytes per row + 240 = 256: the last row byte is address 255.
        assert_eq!(
            EpdModel::new(128, 10).with_x_offset(240).x_window(0, 128),
            (240, 255)
        );
    }

    #[test]
    #[should_panic(expected = "at most 256")]
    fn with_x_offset_rejects_a_row_past_the_x_address() {
        let _ = EpdModel::new(128, 10).with_x_offset(241);
    }

    #[test]
    #[should_panic(expected = "1 or 2 bytes")]
    fn with_update_control_1_rejects_no_bytes() {
        let _ = EpdModel::new(10, 10).with_update_control_1(&[]);
    }

    #[test]
    #[should_panic(expected = "1 or 2 bytes")]
    fn with_update_control_1_rejects_three_bytes() {
        let _ = EpdModel::new(10, 10).with_update_control_1(&[0, 0, 0]);
    }

    // -----------------------------------------------------------------
    // DriverState, DisplayMode defaults
    // -----------------------------------------------------------------

    #[test]
    fn default_driver_state_is_asleep_with_default_modes() {
        let state = DriverState::default();
        assert!(!state.is_awake());
        assert_eq!(state.display_mode, DisplayMode::Slow);
        assert_eq!(state.border_mode, BorderMode::HiZ);
        assert_eq!(state.custom_lut, None);
        assert_eq!(DisplayMode::default(), DisplayMode::Slow);
    }

    #[test]
    fn frame_len_is_byte_width_times_height() {
        assert_eq!(EPD213.frame_len(), 16 * 250);
        assert_eq!(EPD266.frame_len(), 19 * 296);
    }

    #[test]
    fn byte_width_is_ceiling_division_of_width_by_8() {
        assert_eq!(EPD154.byte_width(), 25); // 200 / 8
        assert_eq!(EPD213.byte_width(), 16); // ceil(122 / 8)
        assert_eq!(EPD266.byte_width(), 19); // 152 / 8
        assert_eq!(EPD27.byte_width(), 22); // 176 / 8
        assert_eq!(EPD29.byte_width(), 16); // 128 / 8
    }

    #[test]
    fn x_window_spans_exactly_the_row_plus_the_ram_shift() {
        // (model, expected full-width window)
        let cases: [(&EpdModel, (u8, u8)); 6] = [
            (&EPD154, (0, 24)),
            (&EPD213, (0, 15)),
            (&EPD213.with_x_offset(1), (1, 16)),
            (&EPD266, (0, 18)),
            (&EPD27, (0, 21)),
            (&EPD29, (1, 16)),
        ];
        for (model, expected) in cases {
            assert_eq!(model.x_window(0, model.width), expected);
            let (start, end) = expected;
            assert_eq!(usize::from(end - start) + 1, model.byte_width());
        }
    }

    #[test]
    fn x_window_handles_a_partial_unaligned_window() {
        // Columns 3..13 touch bytes 0 and 1.
        assert_eq!(EPD213.x_window(3, 10), (0, 1));
        assert_eq!(EPD29.x_window(3, 10), (1, 2));
        // Exactly one byte.
        assert_eq!(EPD213.x_window(8, 8), (1, 1));
    }

    fn rect(x: i32, y: i32, w: u32, h: u32) -> Rectangle {
        Rectangle::new(Point::new(x, y), Size::new(w, h))
    }

    fn win(x: usize, y: usize, w: usize, h: usize) -> Option<PixelWindow> {
        Some(PixelWindow { x, y, w, h })
    }

    #[test]
    fn clip_keeps_a_window_inside_the_panel() {
        assert_eq!(EPD213.clip(rect(10, 20, 20, 3)), win(10, 20, 20, 3));
        assert_eq!(EPD213.clip(rect(0, 0, 122, 250)), win(0, 0, 122, 250));
    }

    #[test]
    fn clip_trims_to_the_panel_edges() {
        // Past the right and bottom edges.
        assert_eq!(EPD213.clip(rect(100, 240, 50, 50)), win(100, 240, 22, 10));
        // Negative origin.
        assert_eq!(EPD213.clip(rect(-5, -3, 20, 10)), win(0, 0, 15, 7));
        // Larger than the panel on every side.
        assert_eq!(EPD213.clip(rect(-1, -1, 500, 500)), win(0, 0, 122, 250));
        // Extreme values don't overflow.
        assert_eq!(
            EPD213.clip(rect(i32::MIN, i32::MIN, u32::MAX, u32::MAX)),
            win(0, 0, 122, 250)
        );
        assert_eq!(EPD213.clip(rect(i32::MAX, 0, u32::MAX, 10)), None);
    }

    #[test]
    fn clip_returns_none_with_nothing_on_the_panel() {
        assert_eq!(EPD213.clip(rect(10, 10, 0, 5)), None);
        assert_eq!(EPD213.clip(rect(10, 10, 5, 0)), None);
        assert_eq!(EPD213.clip(rect(122, 0, 10, 10)), None);
        assert_eq!(EPD213.clip(rect(0, 250, 10, 10)), None);
        assert_eq!(EPD213.clip(rect(-10, 0, 10, 10)), None);
        assert_eq!(EPD213.clip(rect(0, -10, 10, 10)), None);
    }

    #[test]
    fn byte_columns_widen_to_whole_bytes() {
        let cols = |x, w| PixelWindow { x, y: 0, w, h: 1 }.byte_columns();
        assert_eq!(cols(10, 20), (1, 3));
        assert_eq!(cols(8, 8), (1, 1));
        assert_eq!(cols(7, 2), (0, 1));
        assert_eq!(cols(0, 122), (0, 15));
    }

    // -----------------------------------------------------------------
    // LandscapeTarget coordinate mapping
    // -----------------------------------------------------------------

    /// A `DrawTarget` test double that just records the portrait-space
    /// points it's asked to draw, so the CW rotation math in
    /// `LandscapeTarget::draw_iter` can be checked without any real
    /// hardware or framebuffer.
    struct RecordingTarget {
        size: Size,
        recorded: Vec<Point>,
    }

    impl DrawTarget for RecordingTarget {
        type Color = BinaryColor;
        type Error = core::convert::Infallible;

        fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
        where
            I: IntoIterator<Item = Pixel<BinaryColor>>,
        {
            for Pixel(pt, _) in pixels {
                self.recorded.push(pt);
            }
            Ok(())
        }
    }

    impl OriginDimensions for RecordingTarget {
        fn size(&self) -> Size {
            self.size
        }
    }

    #[test]
    fn landscape_target_rotates_points_90deg_cw() {
        // landscape (lx, ly) -> portrait (W-1-ly, lx), W = portrait width.
        let rt = RecordingTarget {
            size: Size::new(EPD213.width as u32, EPD213.height as u32),
            recorded: Vec::new(),
        };
        let mut ls = LandscapeTarget::new(rt);
        ls.draw_iter([
            Pixel(Point::new(0, 0), BinaryColor::On),
            Pixel(Point::new(10, 5), BinaryColor::On),
        ])
        .unwrap();

        let w = EPD213.width as i32;
        assert_eq!(
            ls.inner.recorded,
            Vec::from([Point::new(w - 1, 0), Point::new(w - 1 - 5, 10)])
        );
    }

    #[test]
    fn landscape_target_filters_out_of_bounds_points() {
        let rt = RecordingTarget {
            size: Size::new(EPD213.width as u32, EPD213.height as u32),
            recorded: Vec::new(),
        };
        let mut ls = LandscapeTarget::new(rt);
        // Landscape logical space is (height x width) = (250 x 122);
        // ly = 122 is out of bounds (>= portrait width).
        ls.draw_iter([
            Pixel(Point::new(0, 122), BinaryColor::On),
            Pixel(Point::new(-1, 0), BinaryColor::On),
            Pixel(Point::new(5, 5), BinaryColor::On),
        ])
        .unwrap();

        assert_eq!(ls.inner.recorded, Vec::from([Point::new(121 - 5, 5)]));
    }

    #[test]
    fn landscape_target_size_swaps_dimensions() {
        let rt = RecordingTarget {
            size: Size::new(EPD213.width as u32, EPD213.height as u32),
            recorded: Vec::new(),
        };
        let ls = LandscapeTarget::new(rt);
        assert_eq!(
            ls.size(),
            Size::new(EPD213.height as u32, EPD213.width as u32)
        );
    }

    #[test]
    fn landscape_target_takes_dimensions_from_the_inner_target() {
        // A target that matches no panel model: portrait 10 wide, 20 tall,
        // so landscape space is 20 wide, 10 tall.
        let rt = RecordingTarget {
            size: Size::new(10, 20),
            recorded: Vec::new(),
        };
        let mut ls = LandscapeTarget::new(rt);
        assert_eq!(ls.size(), Size::new(20, 10));

        ls.draw_iter([
            Pixel(Point::new(19, 9), BinaryColor::On),
            Pixel(Point::new(20, 0), BinaryColor::On), // lx past landscape width
            Pixel(Point::new(0, 10), BinaryColor::On), // ly past landscape height
        ])
        .unwrap();
        assert_eq!(ls.into_inner().recorded, Vec::from([Point::new(0, 19)]));
    }

    #[test]
    fn landscape_target_into_inner_returns_the_drawn_target() {
        let rt = RecordingTarget {
            size: Size::new(EPD213.width as u32, EPD213.height as u32),
            recorded: Vec::new(),
        };
        let mut ls = LandscapeTarget::new(rt);
        ls.draw_iter([Pixel(Point::new(3, 4), BinaryColor::On)])
            .unwrap();

        let rt = ls.into_inner();
        assert_eq!(
            rt.size,
            Size::new(EPD213.width as u32, EPD213.height as u32)
        );
        assert_eq!(rt.recorded.len(), 1);
    }

    #[test]
    fn landscape_target_mut_takes_dimensions_from_the_inner_target() {
        let mut rt = RecordingTarget {
            size: Size::new(10, 20),
            recorded: Vec::new(),
        };
        let mut ls = LandscapeTarget::borrowed(&mut rt);
        assert_eq!(ls.size(), Size::new(20, 10));
        ls.draw_iter([
            Pixel(Point::new(19, 9), BinaryColor::On),
            Pixel(Point::new(20, 0), BinaryColor::On),
        ])
        .unwrap();
        assert_eq!(rt.recorded, Vec::from([Point::new(0, 19)]));
    }

    // -----------------------------------------------------------------
    // LandscapeTargetMut (borrowed-inner counterpart, via `::borrowed`)
    // -----------------------------------------------------------------
    //
    // These mirror the `LandscapeTarget` (owned) tests above, but go through
    // `LandscapeTarget::borrowed` / `LandscapeTargetMut` instead, to confirm
    // the borrowed usage pattern documented on `LandscapeTarget` actually
    // compiles and rotates coordinates identically. See the coherence note
    // on `LandscapeTargetMut`'s doc comment for why this is a separate type
    // rather than `LandscapeTarget<&mut T>`.

    #[test]
    fn landscape_target_mut_rotates_points_90deg_cw() {
        let mut rt = RecordingTarget {
            size: Size::new(EPD213.width as u32, EPD213.height as u32),
            recorded: Vec::new(),
        };
        let mut ls = LandscapeTarget::borrowed(&mut rt);
        ls.draw_iter([
            Pixel(Point::new(0, 0), BinaryColor::On),
            Pixel(Point::new(10, 5), BinaryColor::On),
        ])
        .unwrap();

        let w = EPD213.width as i32;
        assert_eq!(
            rt.recorded,
            Vec::from([Point::new(w - 1, 0), Point::new(w - 1 - 5, 10)])
        );
    }

    #[test]
    fn landscape_target_mut_leaves_original_accessible_after_drop() {
        // The whole point of the borrowed variant: `rt` (not just `ls`) is
        // still usable once `ls` goes out of scope.
        let mut rt = RecordingTarget {
            size: Size::new(EPD213.width as u32, EPD213.height as u32),
            recorded: Vec::new(),
        };
        {
            let mut ls = LandscapeTarget::borrowed(&mut rt);
            ls.draw_iter([Pixel(Point::new(0, 0), BinaryColor::On)])
                .unwrap();
        }
        assert_eq!(rt.recorded.len(), 1);
    }

    #[test]
    fn landscape_target_mut_size_swaps_dimensions() {
        let mut rt = RecordingTarget {
            size: Size::new(EPD213.width as u32, EPD213.height as u32),
            recorded: Vec::new(),
        };
        let ls = LandscapeTarget::borrowed(&mut rt);
        assert_eq!(
            ls.size(),
            Size::new(EPD213.height as u32, EPD213.width as u32)
        );
    }

    // -----------------------------------------------------------------
    // portrait_rect (landscape rect → portrait window)
    // -----------------------------------------------------------------

    /// Landscape rects to map: inside, at the corners, and partly off-target.
    const LANDSCAPE_RECTS: [(i32, i32, u32, u32); 5] = [
        (0, 0, 1, 1),
        (20, 30, 30, 10),
        (0, 0, 250, 122),
        (249, 121, 1, 1),
        (240, 110, 30, 30),
    ];

    /// Check `map` (one wrapper's `portrait_rect`) against `draw` (the same
    /// wrapper's rotation): sizes swap, and every corner pixel of the
    /// landscape rect, rotated, is a corner of the mapped rect.
    fn check_portrait_rect(
        map: impl Fn(Rectangle) -> Rectangle,
        mut draw: impl FnMut(Point) -> Option<Point>,
    ) {
        for (x, y, w, h) in LANDSCAPE_RECTS {
            let landscape = rect(x, y, w, h);
            let portrait = map(landscape);
            assert_eq!(portrait.size, Size::new(h, w), "{landscape:?}");
            let br = landscape.bottom_right().unwrap();
            let pbr = portrait.bottom_right().unwrap();
            let corners = [
                portrait.top_left,
                pbr,
                Point::new(portrait.top_left.x, pbr.y),
                Point::new(pbr.x, portrait.top_left.y),
            ];
            for corner in [
                landscape.top_left,
                br,
                Point::new(x, br.y),
                Point::new(br.x, y),
            ] {
                // Corners off the landscape target aren't drawn.
                if let Some(rotated) = draw(corner) {
                    assert!(
                        corners.contains(&rotated),
                        "{landscape:?}: corner {corner:?} rotates to {rotated:?}, not a corner of {portrait:?}"
                    );
                }
            }
        }
    }

    /// Draw one landscape pixel through `ls` and return where it landed.
    fn rotate_one<D>(ls: &mut D, recorded: impl Fn(&D) -> Vec<Point>, pt: Point) -> Option<Point>
    where
        D: DrawTarget<Color = BinaryColor, Error = core::convert::Infallible>,
    {
        let before = recorded(ls).len();
        ls.draw_iter([Pixel(pt, BinaryColor::On)]).unwrap();
        recorded(ls).get(before).copied()
    }

    fn epd213_target() -> RecordingTarget {
        RecordingTarget {
            size: Size::new(EPD213.width as u32, EPD213.height as u32),
            recorded: Vec::new(),
        }
    }

    #[test]
    fn portrait_rect_matches_the_rotation() {
        let ls = core::cell::RefCell::new(LandscapeTarget::new(epd213_target()));
        check_portrait_rect(
            |r| ls.borrow().portrait_rect(r),
            |pt| rotate_one(&mut *ls.borrow_mut(), |l| l.inner.recorded.clone(), pt),
        );
    }

    #[test]
    fn landscape_target_mut_portrait_rect_matches_the_rotation() {
        let mut rt = epd213_target();
        let ls = core::cell::RefCell::new(LandscapeTarget::borrowed(&mut rt));
        check_portrait_rect(
            |r| ls.borrow().portrait_rect(r),
            |pt| rotate_one(&mut *ls.borrow_mut(), |l| l.inner.recorded.clone(), pt),
        );
    }

    #[test]
    fn portrait_rect_maps_a_landscape_band_to_a_narrow_full_height_window() {
        // A 16 px tall band across the whole landscape width (250).
        let ls = LandscapeTarget::new(epd213_target());
        assert_eq!(
            ls.portrait_rect(rect(0, 8, 250, 16)),
            rect(122 - 8 - 16, 0, 16, 250)
        );
    }
}
