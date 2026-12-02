//! Drawing primitives for 1-bpp EPD framebuffers: the ink/paper color
//! convention, a chainable [`Canvas`] of line/rectangle helpers, and [`Icon`]
//! for transparent bitmap blits.

use embedded_graphics::{
    Pixel,
    pixelcolor::BinaryColor,
    prelude::*,
    primitives::{Line, PrimitiveStyle, PrimitiveStyleBuilder, Rectangle, StrokeAlignment},
};

pub mod icons;

/// Foreground on a 1-bpp EPD: `BinaryColor::Off` is a set (black) pixel.
///
/// The naming is inverted relative to intuition because the panel's RAM stores
/// 0 for black, so screens clear to [`PAPER`] and draw in `INK`.
pub const INK: BinaryColor = BinaryColor::Off;

/// Background on a 1-bpp EPD: `BinaryColor::On` is a clear (white) pixel.
pub const PAPER: BinaryColor = BinaryColor::On;

// ---------------------------------------------------------------------------
// Icon
// ---------------------------------------------------------------------------

/// A 1-bpp bitmap: MSB-first, each row padded to a byte boundary — the same
/// packing `bdf-to-mono` emits for proportional-font glyph data.
///
/// Drawn transparently (only the set bits are painted), so an icon can sit on
/// top of existing content and can be recolored for an inverted region.
/// Deliberately not an `ImageRaw`: that blits the clear bits as well, which
/// would punch an opaque rectangle through whatever is underneath.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Icon {
    /// Packed bitmap rows, `width.div_ceil(8)` bytes each.
    pub data: &'static [u8],
    /// Bitmap width in pixels.
    pub width: u16,
    /// Bitmap height in pixels.
    pub height: u16,
}

impl Icon {
    /// Pixel dimensions of the bitmap.
    pub const fn size(&self) -> Size {
        Size::new(self.width as u32, self.height as u32)
    }

    /// Bytes per packed row.
    pub const fn stride(&self) -> usize {
        (self.width as usize).div_ceil(8)
    }

    /// Paint the set bits in `color` with the bitmap's top-left corner at
    /// `at`; clear bits leave the background untouched.
    pub fn draw<D: DrawTarget<Color = BinaryColor>>(
        &self,
        target: &mut D,
        at: Point,
        color: BinaryColor,
    ) {
        let stride = self.stride();
        let w = self.width as usize;
        let h = self.height as usize;
        let data = self.data;

        target
            .draw_iter((0..h).flat_map(move |y| {
                (0..w).filter_map(move |x| {
                    let byte = data.get(y * stride + x / 8).copied().unwrap_or(0);
                    if byte & (0x80 >> (x % 8)) != 0 {
                        Some(Pixel(at + Point::new(x as i32, y as i32), color))
                    } else {
                        None
                    }
                })
            }))
            .ok();
    }
}

// ---------------------------------------------------------------------------
// Canvas
// ---------------------------------------------------------------------------

/// Chainable line/rectangle helpers over a 1-bpp draw target, so callers stop
/// spelling out `into_styled(PrimitiveStyle::with_stroke(..)).draw(..).ok()`
/// by hand. Draw errors are swallowed, matching the rest of this crate's
/// rendering helpers.
///
/// Strokes are drawn [`StrokeAlignment::Inside`] the given rectangle, so a
/// weight-2 outline of a 26x13 rect still occupies exactly 26x13 pixels.
pub struct Canvas<'a, D: DrawTarget<Color = BinaryColor>> {
    target: &'a mut D,
    color: BinaryColor,
}

/// The drawing color only; the target is left out.
impl<'a, D: DrawTarget<Color = BinaryColor>> core::fmt::Debug for Canvas<'a, D> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Canvas")
            .field("color", &self.color)
            .finish_non_exhaustive()
    }
}

impl<'a, D: DrawTarget<Color = BinaryColor>> Canvas<'a, D> {
    /// Borrow `target` for drawing, defaulting to [`INK`].
    pub fn new(target: &'a mut D) -> Self {
        Self { target, color: INK }
    }

    /// Draw in `color` instead of [`INK`] — for drawing onto an inverted region.
    pub fn color(mut self, color: BinaryColor) -> Self {
        self.color = color;
        self
    }

    /// Horizontal run of `len` pixels starting at `at`, `weight` pixels tall.
    pub fn hline(&mut self, at: Point, len: i32, weight: u32) -> &mut Self {
        if len > 0 {
            self.fill_rect(Rectangle::new(at, Size::new(len as u32, weight)));
        }
        self
    }

    /// Vertical run of `len` pixels starting at `at`, `weight` pixels wide.
    pub fn vline(&mut self, at: Point, len: i32, weight: u32) -> &mut Self {
        if len > 0 {
            self.fill_rect(Rectangle::new(at, Size::new(weight, len as u32)));
        }
        self
    }

    /// Arbitrary line from `a` to `b`.
    pub fn line(&mut self, a: Point, b: Point, weight: u32) -> &mut Self {
        Line::new(a, b)
            .into_styled(PrimitiveStyle::with_stroke(self.color, weight))
            .draw(self.target)
            .ok();
        self
    }

    /// Outline of `r`, no fill.
    pub fn rect(&mut self, r: Rectangle, weight: u32) -> &mut Self {
        let style = PrimitiveStyleBuilder::new()
            .stroke_color(self.color)
            .stroke_width(weight)
            .stroke_alignment(StrokeAlignment::Inside)
            .build();
        r.into_styled(style).draw(self.target).ok();
        self
    }

    /// Solid `r` in the current color.
    pub fn fill_rect(&mut self, r: Rectangle) -> &mut Self {
        r.into_styled(PrimitiveStyle::with_fill(self.color))
            .draw(self.target)
            .ok();
        self
    }

    /// Solid `r` in [`PAPER`] — knock a hole in whatever is underneath,
    /// regardless of the current color.
    pub fn erase(&mut self, r: Rectangle) -> &mut Self {
        r.into_styled(PrimitiveStyle::with_fill(PAPER))
            .draw(self.target)
            .ok();
        self
    }

    /// Full-width horizontal rule at `y`, inset by `margin` pixels each side.
    /// The width comes from the target, so this follows the panel.
    pub fn rule(&mut self, y: i32, margin: i32, weight: u32) -> &mut Self {
        let bb = self.target.bounding_box();
        let len = bb.size.width as i32 - 2 * margin;
        self.hline(Point::new(bb.top_left.x + margin, y), len, weight)
    }

    /// Blit `icon` with its top-left corner at `at`, in the current color.
    pub fn icon(&mut self, icon: &Icon, at: Point) -> &mut Self {
        icon.draw(self.target, at, self.color);
        self
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------
//
// Only the pure geometry/packing logic is covered: what lands on a real panel
// is checked by eye on hardware.
#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    /// A `DrawTarget` that records every pixel it is asked to draw.
    struct Recorder {
        size: Size,
        pixels: Vec<(Point, BinaryColor)>,
    }

    impl Recorder {
        fn new(w: u32, h: u32) -> Self {
            Self {
                size: Size::new(w, h),
                pixels: Vec::new(),
            }
        }
    }

    impl DrawTarget for Recorder {
        type Color = BinaryColor;
        type Error = core::convert::Infallible;

        fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
        where
            I: IntoIterator<Item = Pixel<Self::Color>>,
        {
            for Pixel(p, c) in pixels {
                self.pixels.push((p, c));
            }
            Ok(())
        }
    }

    impl OriginDimensions for Recorder {
        fn size(&self) -> Size {
            self.size
        }
    }

    /// 3x2 checker: 0b101_00000 / 0b010_00000
    const CHECKER: Icon = Icon {
        data: &[0b1010_0000, 0b0100_0000],
        width: 3,
        height: 2,
    };

    #[test]
    fn icon_stride_rounds_up_to_whole_bytes() {
        assert_eq!(CHECKER.stride(), 1);
        assert_eq!(
            Icon {
                data: &[],
                width: 9,
                height: 1
            }
            .stride(),
            2
        );
    }

    #[test]
    fn icon_draws_only_set_bits_at_the_given_offset() {
        let mut rec = Recorder::new(32, 32);
        CHECKER.draw(&mut rec, Point::new(10, 20), INK);

        let drawn: Vec<Point> = rec.pixels.iter().map(|(p, _)| *p).collect();
        assert_eq!(
            drawn,
            [
                Point::new(10, 20),
                Point::new(12, 20), // row 0: bits 0 and 2
                Point::new(11, 21), // row 1: bit 1
            ]
        );
    }

    #[test]
    fn icon_draws_in_the_requested_color() {
        let mut rec = Recorder::new(32, 32);
        CHECKER.draw(&mut rec, Point::zero(), PAPER);
        assert!(rec.pixels.iter().all(|(_, c)| *c == PAPER));
    }

    #[test]
    fn rule_spans_the_target_width_less_margins() {
        let mut rec = Recorder::new(250, 122);
        Canvas::new(&mut rec).rule(17, 4, 1);

        let xs: Vec<i32> = rec.pixels.iter().map(|(p, _)| p.x).collect();
        assert_eq!(xs.iter().copied().min(), Some(4));
        assert_eq!(xs.iter().copied().max(), Some(245)); // 250 - 4 - 1
        assert!(rec.pixels.iter().all(|(p, _)| p.y == 17));
    }

    #[test]
    fn zero_or_negative_length_lines_draw_nothing() {
        let mut rec = Recorder::new(64, 64);
        Canvas::new(&mut rec)
            .hline(Point::zero(), 0, 1)
            .vline(Point::zero(), -5, 1);
        assert!(rec.pixels.is_empty());
    }

    #[test]
    fn rect_outline_stays_inside_its_bounds() {
        let mut rec = Recorder::new(64, 64);
        let r = Rectangle::new(Point::new(2, 3), Size::new(20, 10));
        Canvas::new(&mut rec).rect(r, 2);

        assert!(
            rec.pixels
                .iter()
                .all(|(p, _)| r.contains(*p) && p.x >= 2 && p.y >= 3)
        );
        // A weight-2 inside stroke leaves the innermost 16x6 area untouched.
        assert!(
            !rec.pixels
                .iter()
                .any(|(p, _)| p.x >= 4 && p.x < 20 && p.y >= 5 && p.y < 11)
        );
    }

    #[test]
    fn erase_paints_paper_even_when_the_canvas_color_is_ink() {
        let mut rec = Recorder::new(64, 64);
        Canvas::new(&mut rec)
            .color(INK)
            .erase(Rectangle::new(Point::zero(), Size::new(4, 4)));
        assert!(rec.pixels.iter().all(|(_, c)| *c == PAPER));
    }
}
