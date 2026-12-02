//! `no_std` text layout helpers built on `u8g2-fonts`/`embedded_graphics`:
//! a `Font` handle (u8g2 or `MonoFont`), cursor-based multi-line rendering
//! (`TextRenderer`), per-line styling (`Line`), word-wrap, and `Row` — a
//! left/center/right band that can mix text with icons and self-drawing
//! `Widget`s.
//!
//! Needs the `text` feature (on by default). Font types come from
//! `u8g2-fonts`, re-exported here as [`fonts`], [`VerticalPosition`] and
//! [`u8g2_fonts`], so callers don't need their own dependency on it.

use embedded_graphics::{
    mono_font::{MonoFont, MonoTextStyle},
    pixelcolor::BinaryColor,
    prelude::*,
    primitives::{PrimitiveStyle, Rectangle},
    text::{Alignment, Text},
};
use u8g2_fonts::{
    Font as U8g2Font, FontRenderer,
    types::{FontColor, HorizontalAlignment},
};

/// The `u8g2-fonts` crate this module is built on, for the items without a
/// shorter path here: `u8g2_fonts::FontRenderer` for [`Font::from_renderer`],
/// and the `u8g2_fonts::Font` trait for custom font data.
#[doc(no_inline)]
pub use u8g2_fonts;
/// The u8g2 font types, for [`Font::u8g2`], and the vertical anchor for
/// [`Line::vertical_position`].
#[doc(no_inline)]
pub use u8g2_fonts::{fonts, types::VerticalPosition};

/// The buffer a [`Line::fmt`] closure writes into: 64 bytes.
pub type LineBuf = heapless::String<64>;

use crate::graphics::{Canvas, INK, Icon, PAPER};

// ---------------------------------------------------------------------------
// Font
// ---------------------------------------------------------------------------

/// A font handle: either a `u8g2-fonts` font or an embedded-graphics
/// [`MonoFont`].
///
/// A font's glyph data is linked into the binary only where something names
/// it, so any u8g2 font is one `const` away, and costs nothing unless used:
///
/// ```
/// use epd_ssd1680::text_renderer::{Font, fonts};
///
/// const CLOCK: Font = Font::u8g2::<fonts::u8g2_font_fub49_tn>();
/// ```
#[derive(Clone)]
pub struct Font(FontKind);

/// The two font back-ends a [`Font`] can wrap.
#[derive(Clone)]
enum FontKind {
    U8g2(FontRenderer),
    Mono(&'static MonoFont<'static>),
}

/// Which back-end the font uses (`U8g2` or `Mono`); the font data itself is
/// left out.
impl core::fmt::Debug for Font {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let kind = match self.0 {
            FontKind::U8g2(_) => "U8g2",
            FontKind::Mono(_) => "Mono",
        };
        f.debug_tuple("Font")
            .field(&format_args!("{kind}"))
            .finish()
    }
}

impl Font {
    /// A `u8g2-fonts` font, named by its type (e.g. `fonts::u8g2_font_fub20_tr`).
    pub const fn u8g2<F: U8g2Font>() -> Self {
        Self(FontKind::U8g2(FontRenderer::new::<F>()))
    }

    /// A pre-configured `u8g2-fonts` renderer, for options [`Font::u8g2`]
    /// doesn't expose: raw font data, `with_line_height`,
    /// `with_ignore_unknown_chars`.
    pub const fn from_renderer(renderer: FontRenderer) -> Self {
        Self(FontKind::U8g2(renderer))
    }

    /// An embedded-graphics [`MonoFont`] (e.g. a bitmapped font generated
    /// outside of u8g2).
    pub const fn mono(font: &'static MonoFont<'static>) -> Self {
        Self(FontKind::Mono(font))
    }

    /// Vertical metrics, so callers can lay content out against a line's
    /// height without rendering it first.
    pub fn metrics(&self) -> FontMetrics {
        match &self.0 {
            FontKind::U8g2(fr) => FontMetrics {
                ascent: fr.get_ascent() as i32,
                // u8g2 reports descent as a negative offset from the baseline.
                descent: -(fr.get_descent() as i32),
            },
            FontKind::Mono(font) => FontMetrics {
                ascent: font.baseline as i32,
                descent: font.character_size.height as i32 - font.baseline as i32,
            },
        }
    }

    /// Width in pixels `text` occupies when drawn in this font: for a u8g2
    /// font, the width of its inked bounding box plus the advance of any
    /// leading and trailing spaces (which have no ink, but still pad the
    /// text); for a mono font, the cell count times the cell width (plus
    /// spacing). This is the extent layout places and wraps by. Computed from
    /// glyph metrics, without rasterizing anything.
    pub fn measure_width(&self, text: &str) -> i32 {
        self.span(text).1
    }

    /// Horizontal extent of `text` as `(left, width)` (see
    /// [`measure_width`](Font::measure_width)), `left` being where it starts
    /// relative to the pen position it is drawn from, less any leading
    /// spaces. A u8g2 glyph's ink can start either side of the pen (its left
    /// bearing); a mono font's extent is its character cells, starting at the
    /// pen.
    fn span(&self, text: &str) -> (i32, i32) {
        match &self.0 {
            FontKind::U8g2(fr) => {
                let after_lead = text.trim_start_matches(' ');
                let core = after_lead.trim_end_matches(' ');
                let lead = u8g2_advance(fr, &text[..text.len() - after_lead.len()]);
                let trail = u8g2_advance(fr, &after_lead[core.len()..]);
                let (left, ink) = fr
                    .get_rendered_dimensions_aligned(
                        core,
                        Point::zero(),
                        VerticalPosition::Top,
                        HorizontalAlignment::Left,
                    )
                    .ok()
                    .flatten()
                    .map(|r| (r.top_left.x, r.size.width as i32))
                    .unwrap_or((0, 0));
                (left, lead + ink + trail)
            }
            FontKind::Mono(font) => {
                let count = text.chars().count() as i32;
                let width = if count == 0 {
                    0
                } else {
                    count * font.character_size.width as i32
                        + (count - 1) * font.character_spacing as i32
                };
                (0, width)
            }
        }
    }

    /// Distance from the top of the line box down to the baseline: where
    /// the back-end puts the baseline when drawing anchored at the top
    /// (`ascent + 1` for u8g2, the cell's baseline row for a mono font).
    fn baseline_offset(&self) -> i32 {
        match &self.0 {
            FontKind::U8g2(fr) => fr.get_ascent() as i32 + 1,
            FontKind::Mono(font) => font.baseline as i32,
        }
    }

    /// Top of the line box (`metrics().height()` tall) for text anchored at
    /// `y` by `vp`: `Top` puts the box top at `y`, `Baseline` the baseline,
    /// `Center` the box middle, and `Bottom` the box's (exclusive) bottom.
    fn line_top(&self, y: i32, vp: VerticalPosition) -> i32 {
        let height = self.metrics().height();
        match vp {
            VerticalPosition::Top => y,
            VerticalPosition::Baseline => y - self.baseline_offset(),
            VerticalPosition::Center => y - height / 2,
            VerticalPosition::Bottom => y - height,
        }
    }

    /// Draw `text` transparently in `color`, with the line box's top at
    /// `pos.y` and the left edge of its extent (see
    /// [`measure_width`](Font::measure_width)) at `pos.x`.
    fn draw<D: DrawTarget<Color = BinaryColor>>(
        &self,
        text: &str,
        pos: Point,
        color: BinaryColor,
        target: &mut D,
    ) {
        match &self.0 {
            FontKind::U8g2(fr) => {
                // Move the pen so the extent, not the pen, starts at `pos.x`.
                let pen = pos - Point::new(self.span(text).0, 0);
                fr.render_aligned(
                    text,
                    pen,
                    VerticalPosition::Top,
                    HorizontalAlignment::Left,
                    FontColor::Transparent(color),
                    target,
                )
                .ok();
            }
            FontKind::Mono(font) => {
                let style = MonoTextStyle::new(font, color);
                // embedded-graphics Text anchors at the baseline, so shift y down to it.
                let baseline = pos + Point::new(0, self.baseline_offset());
                Text::with_alignment(text, baseline, style, Alignment::Left)
                    .draw(target)
                    .ok();
            }
        }
    }
}

/// Pen advance of `s` in a u8g2 font (0 if a glyph is missing).
fn u8g2_advance(fr: &FontRenderer, s: &str) -> i32 {
    if s.is_empty() {
        return 0;
    }
    fr.get_rendered_dimensions(s, Point::zero(), VerticalPosition::Top)
        .map_or(0, |d| d.advance.x)
}

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// Horizontal placement of a [`Line`] across the target.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Align {
    /// Start at the renderer's origin x (the default).
    #[default]
    Left,
    /// Center in the layout width.
    Center,
    /// End at the target's right edge.
    Right,
}

/// Vertical placement of a [`Row`] item shorter than the row itself.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum VAlign {
    /// Align the item's top with the row's top.
    Top,
    /// Center the item in the row's height (the default).
    #[default]
    Center,
    /// Align the item's bottom with the row's bottom.
    Bottom,
}

/// Vertical metrics of a [`Font`], in pixels.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FontMetrics {
    /// Height above the baseline.
    pub ascent: i32,
    /// Depth below the baseline, as a positive number.
    pub descent: i32,
}

impl FontMetrics {
    /// Total line height, ascent plus descent.
    pub const fn height(&self) -> i32 {
        self.ascent + self.descent
    }
}

// ---------------------------------------------------------------------------
// Line
// ---------------------------------------------------------------------------

enum TextSource<'a> {
    Static(&'a str),
    Dynamic(&'a dyn Fn(&mut LineBuf)),
}

/// One line of text for [`TextRenderer::render_lines`] (or a text [`Item`]
/// in a [`Row`]), with its font, alignment and styling.
///
/// In `render_lines`, each `\n` in the text starts a new visual line, styled
/// the same; with [`wrap`](Line::wrap) the text is also broken to fit.
pub struct Line<'a> {
    source: TextSource<'a>,
    /// `None` uses the [`TextRenderer`]'s default font.
    font: Option<Font>,
    align: Align,
    invert: bool,
    vertical_position: VerticalPosition,
    /// If true, word-wrap to the layout width.
    wrap: bool,
}

/// Static text is shown as written; a [`Line::fmt`] closure as `<fn>`.
impl core::fmt::Debug for Line<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let mut s = f.debug_struct("Line");
        match self.source {
            TextSource::Static(text) => s.field("text", &text),
            TextSource::Dynamic(_) => s.field("text", &format_args!("<fn>")),
        };
        s.field("font", &self.font)
            .field("align", &self.align)
            .field("invert", &self.invert)
            .field("vertical_position", &self.vertical_position)
            .field("wrap", &self.wrap)
            .finish()
    }
}

impl<'a> Line<'a> {
    /// A line with fixed static text.
    pub fn text(s: &'a str) -> Self {
        Self {
            source: TextSource::Static(s),
            font: None,
            align: Align::default(),
            invert: false,
            vertical_position: VerticalPosition::Top,
            wrap: false,
        }
    }

    /// A line whose text is written by a closure into a [`LineBuf`]
    /// (`heapless::String<64>`).
    ///
    /// The buffer holds at most 64 bytes: `write!`/`push_str` past that
    /// returns an error and whatever didn't fit is not drawn. Use
    /// [`Line::text`] for longer fixed text, which has no length cap.
    pub fn fmt(f: &'a impl Fn(&mut LineBuf)) -> Self {
        Self {
            source: TextSource::Dynamic(f),
            font: None,
            align: Align::default(),
            invert: false,
            vertical_position: VerticalPosition::Top,
            wrap: false,
        }
    }

    /// Draw this line in `font` instead of the renderer's default.
    pub fn font(mut self, font: Font) -> Self {
        self.font = Some(font);
        self
    }

    /// Place the line in the layout width (default [`Align::Left`]).
    pub fn align(mut self, align: Align) -> Self {
        self.align = align;
        self
    }

    /// Draw the line in [`PAPER`] on an [`INK`] band the height of the line
    /// box. In `render_lines` the band spans the full target width; as a
    /// row item it covers only the item.
    pub fn invert(mut self) -> Self {
        self.invert = true;
        self
    }

    /// Which part of the line sits on the cursor y (default `Top`): its
    /// top, its baseline, its middle, or its bottom edge. The line box is
    /// the font's [`metrics`](Font::metrics) height; it is what an
    /// [`invert`](Line::invert)ed line fills, and the cursor advances to just
    /// below it. With `Baseline`, for example, the text rises above the
    /// cursor and the next line starts under its descenders. Applies to
    /// every visual line of a wrapped or multi-line `Line`; ignored for a
    /// row item, which [`Row::v_align`] places.
    pub fn vertical_position(mut self, vp: VerticalPosition) -> Self {
        self.vertical_position = vp;
        self
    }

    /// Word-wrap this line to the layout width: from the renderer's origin x
    /// to the target's right edge.
    ///
    /// Breaks fall at spaces; spaces at a break are dropped, and runs of
    /// spaces between words on the same line are kept as written. A word too
    /// wide for a line on its own is broken between characters. `\n` always
    /// starts a new line, wrapped or not.
    pub fn wrap(mut self) -> Self {
        self.wrap = true;
        self
    }

    /// Resolve the line's text. Static text is borrowed as-is (no copy, no
    /// length cap); dynamic text is written into `scratch`.
    fn resolve<'s>(&'s self, scratch: &'s mut LineBuf) -> &'s str {
        match &self.source {
            TextSource::Static(s) => s,
            TextSource::Dynamic(f) => {
                scratch.clear();
                f(scratch);
                scratch.as_str()
            }
        }
    }

    /// This line's font, falling back to `default` when none was set.
    fn font_or<'f>(&'f self, default: &'f Font) -> &'f Font {
        self.font.as_ref().unwrap_or(default)
    }
}

// ---------------------------------------------------------------------------
// Row
// ---------------------------------------------------------------------------

/// Something that can measure and draw itself, for embedding in a [`Row`]
/// alongside text and icons — a battery gauge, a signal meter, and so on.
///
/// Generic in the target type rather than over a generic method, so
/// `&dyn Widget<D>` stays object-safe and one row can hold a mix of items.
pub trait Widget<D: DrawTarget<Color = BinaryColor>> {
    /// Space the widget occupies, used to lay the row out before drawing.
    fn size(&self) -> Size;
    /// Draw with the top-left corner at `at`.
    fn draw(&self, target: &mut D, at: Point);
}

/// One element of a [`Row`].
///
/// More kinds of item may be added, so a `match` on it needs a wildcard arm.
#[non_exhaustive]
pub enum Item<'a, D: DrawTarget<Color = BinaryColor>> {
    /// A styled run of text, drawn as a single line. The `Line`'s own
    /// [`Align`], [`vertical_position`](Line::vertical_position) and
    /// [`wrap`](Line::wrap) are ignored — position comes from which group
    /// the item is in and the row's [`VAlign`].
    Text(Line<'a>),
    /// A 1-bpp bitmap, drawn transparently in [`INK`].
    Icon(&'static Icon),
    /// Anything implementing [`Widget`].
    Widget(&'a dyn Widget<D>),
    /// Horizontal padding. Neighboring items get no additional
    /// [`spacing`](Row::spacing), so a gap sets the separation exactly.
    Gap(i32),
}

/// A horizontal band holding up to three groups of [`Item`]s: one flush left,
/// one centered, one flush right, within the renderer's layout width (see
/// [`TextRenderer::start`]). This is what `render_lines` cannot express —
/// a `Line` spans the full width and gets a single alignment.
///
/// Groups are laid out independently and are **not** collision-checked; on a
/// panel too narrow for their combined width they simply overlap.
pub struct Row<'a, D: DrawTarget<Color = BinaryColor>> {
    left: &'a [Item<'a, D>],
    center: &'a [Item<'a, D>],
    right: &'a [Item<'a, D>],
    spacing: i32,
    height: Option<u32>,
    v_align: VAlign,
}

/// A widget is shown as `Widget(<size>)`, from its [`Widget::size`].
impl<D: DrawTarget<Color = BinaryColor>> core::fmt::Debug for Item<'_, D> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Item::Text(line) => f.debug_tuple("Text").field(line).finish(),
            Item::Icon(icon) => f.debug_tuple("Icon").field(icon).finish(),
            Item::Widget(widget) => f.debug_tuple("Widget").field(&widget.size()).finish(),
            Item::Gap(px) => f.debug_tuple("Gap").field(px).finish(),
        }
    }
}

impl<D: DrawTarget<Color = BinaryColor>> core::fmt::Debug for Row<'_, D> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Row")
            .field("left", &self.left)
            .field("center", &self.center)
            .field("right", &self.right)
            .field("spacing", &self.spacing)
            .field("height", &self.height)
            .field("v_align", &self.v_align)
            .finish()
    }
}

impl<'a, D: DrawTarget<Color = BinaryColor>> Default for Row<'a, D> {
    fn default() -> Self {
        Self {
            left: &[],
            center: &[],
            right: &[],
            spacing: 4,
            height: None,
            v_align: VAlign::default(),
        }
    }
}

impl<'a, D: DrawTarget<Color = BinaryColor>> Row<'a, D> {
    /// An empty row: 4 px item spacing, height from the tallest item, items
    /// vertically centered.
    pub fn new() -> Self {
        Self::default()
    }

    /// Items placed flush against the renderer's left origin.
    pub fn left(mut self, items: &'a [Item<'a, D>]) -> Self {
        self.left = items;
        self
    }

    /// Items centered in the layout width: midway between the renderer's
    /// origin x and the target's right edge.
    pub fn center(mut self, items: &'a [Item<'a, D>]) -> Self {
        self.center = items;
        self
    }

    /// Items placed flush against the target's right edge.
    pub fn right(mut self, items: &'a [Item<'a, D>]) -> Self {
        self.right = items;
        self
    }

    /// Space inserted between adjacent items within a group (default 4).
    pub fn spacing(mut self, px: i32) -> Self {
        self.spacing = px;
        self
    }

    /// Fix the row height instead of deriving it from the tallest item.
    pub fn height(mut self, px: u32) -> Self {
        self.height = Some(px);
        self
    }

    /// Vertical placement of items shorter than the row (default centered).
    pub fn v_align(mut self, v: VAlign) -> Self {
        self.v_align = v;
        self
    }
}

/// Spacing to insert between two adjacent items. A [`Item::Gap`] already
/// states the separation it wants, so it absorbs the spacing on both sides.
fn spacing_between<D: DrawTarget<Color = BinaryColor>>(
    prev: &Item<'_, D>,
    next: &Item<'_, D>,
    spacing: i32,
) -> i32 {
    if matches!(prev, Item::Gap(_)) || matches!(next, Item::Gap(_)) {
        0
    } else {
        spacing
    }
}

/// Space one item occupies. Dynamic [`Line::fmt`] text is resolved into
/// `scratch` to measure it, so laying out a row evaluates such a closure once
/// here and once again when drawing.
fn item_size<D: DrawTarget<Color = BinaryColor>>(
    item: &Item<'_, D>,
    default_font: &Font,
    scratch: &mut LineBuf,
) -> Size {
    match item {
        Item::Text(line) => text_size(line.resolve(scratch), line.font_or(default_font)),
        Item::Icon(icon) => icon.size(),
        Item::Widget(widget) => widget.size(),
        Item::Gap(px) => Size::new((*px).max(0) as u32, 0),
    }
}

/// Space a run of already-resolved text occupies in `font`.
fn text_size(text: &str, font: &Font) -> Size {
    let width = font.measure_width(text).max(0) as u32;
    Size::new(width, font.metrics().height().max(0) as u32)
}

/// Total width and tallest height of a group, including inter-item spacing.
fn group_size<D: DrawTarget<Color = BinaryColor>>(
    items: &[Item<'_, D>],
    spacing: i32,
    default_font: &Font,
    scratch: &mut LineBuf,
) -> Size {
    let mut width: i32 = 0;
    let mut height: u32 = 0;
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            width += spacing_between(&items[i - 1], item, spacing);
        }
        let size = item_size(item, default_font, scratch);
        width += size.width as i32;
        height = height.max(size.height);
    }
    Size::new(width.max(0) as u32, height)
}

// ---------------------------------------------------------------------------
// TextRenderer
// ---------------------------------------------------------------------------

/// Cursor-based layout over a `DrawTarget`: renders [`Line`]s and [`Row`]s
/// top to bottom, advancing a y cursor past each.
///
/// Content is laid out across the *layout width*, from the origin x (see
/// [`start`](TextRenderer::start)) to the target's right edge: `Left` starts
/// at its left end, `Center` centers within it, `Right` ends at the target's
/// right edge, and [`Line::wrap`] breaks to its width. There is no right
/// margin. An [`invert`](Line::invert)ed line still fills the full target
/// width, as a band.
///
/// Text is placed by its extent as [`Font::measure_width`] reports it: for a
/// u8g2 font that is the ink (plus any leading and trailing spaces), so a
/// glyph's side bearings never push it past the layout width or leave it
/// short of an edge; for a mono font it is the character cells.
pub struct TextRenderer<'a, T: DrawTarget<Color = BinaryColor>> {
    target: &'a mut T,
    /// Font for lines that don't set their own.
    font: Font,
    origin: Point,
    cursor_y: i32,
    line_spacing: i32,
}

/// The layout state; the target is left out.
impl<T: DrawTarget<Color = BinaryColor>> core::fmt::Debug for TextRenderer<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TextRenderer")
            .field("font", &self.font)
            .field("origin", &self.origin)
            .field("cursor_y", &self.cursor_y)
            .field("line_spacing", &self.line_spacing)
            .finish_non_exhaustive()
    }
}

impl<'a, T: DrawTarget<Color = BinaryColor>> TextRenderer<'a, T> {
    /// A renderer drawing into `target`, using `font` for every line that
    /// doesn't set one with [`Line::font`].
    pub fn new(target: &'a mut T, font: Font) -> Self {
        Self {
            target,
            font,
            origin: Point::zero(),
            cursor_y: 0,
            line_spacing: 2,
        }
    }

    /// Set the origin: `p.x` is the left end of the layout width, `p.y` the
    /// starting cursor.
    pub fn start(mut self, p: Point) -> Self {
        self.origin = p;
        self.cursor_y = p.y;
        self
    }

    /// Extra pixels between one line (or row) and the next (default 2).
    pub fn line_spacing(mut self, px: i32) -> Self {
        self.line_spacing = px;
        self
    }

    /// Current cursor y — the top of whatever gets rendered next.
    pub fn cursor(&self) -> i32 {
        self.cursor_y
    }

    /// Move the cursor to an absolute y.
    pub fn set_cursor(&mut self, y: i32) -> i32 {
        self.cursor_y = y;
        self.cursor_y
    }

    /// Move the cursor down by `px` without drawing anything.
    pub fn advance(&mut self, px: i32) -> i32 {
        self.cursor_y += px;
        self.cursor_y
    }

    /// Draw a full-width horizontal rule at the cursor, inset by `margin`
    /// pixels each side, then advance past it (plus the line spacing).
    pub fn rule(&mut self, margin: i32, weight: u32) -> i32 {
        let y = self.cursor_y;
        Canvas::new(self.target).rule(y, margin, weight);
        self.cursor_y = y + weight as i32 + self.line_spacing;
        self.cursor_y
    }

    /// The layout width as a rectangle: from the origin x to the target's
    /// right edge, spanning the target's full height.
    fn layout_area(&self) -> Rectangle {
        let bb = self.target.bounding_box();
        let right = bb.top_left.x + bb.size.width as i32;
        Rectangle::new(
            Point::new(self.origin.x, bb.top_left.y),
            Size::new((right - self.origin.x).max(0) as u32, bb.size.height),
        )
    }

    /// Left x of something `width` px wide placed per `align` within the
    /// layout width.
    fn place_x(&self, align: Align, width: i32) -> i32 {
        let area = self.layout_area();
        let slack = area.size.width as i32 - width;
        match align {
            Align::Left => area.top_left.x,
            Align::Center => area.top_left.x + slack / 2,
            Align::Right => area.top_left.x + slack,
        }
    }

    /// Lay out and draw a [`Row`] at the cursor, then advance past it.
    /// Returns the new cursor y.
    pub fn render_row(&mut self, row: &Row<'_, T>) -> i32 {
        let mut scratch = LineBuf::new();
        let y = self.cursor_y;

        let left = group_size(row.left, row.spacing, &self.font, &mut scratch);
        let center = group_size(row.center, row.spacing, &self.font, &mut scratch);
        let right = group_size(row.right, row.spacing, &self.font, &mut scratch);

        let height = match row.height {
            Some(h) => h as i32,
            None => left.height.max(center.height).max(right.height) as i32,
        };

        let left_x = self.place_x(Align::Left, left.width as i32);
        let center_x = self.place_x(Align::Center, center.width as i32);
        let right_x = self.place_x(Align::Right, right.width as i32);

        self.draw_group(row.left, left_x, y, height, row, &mut scratch);
        self.draw_group(row.center, center_x, y, height, row, &mut scratch);
        self.draw_group(row.right, right_x, y, height, row, &mut scratch);

        self.cursor_y = y + height + self.line_spacing;
        self.cursor_y
    }

    /// Draw one group of row items left-to-right starting at `x0`.
    fn draw_group(
        &mut self,
        items: &[Item<'_, T>],
        x0: i32,
        y: i32,
        row_height: i32,
        row: &Row<'_, T>,
        scratch: &mut LineBuf,
    ) {
        let mut x = x0;
        for (i, item) in items.iter().enumerate() {
            if i > 0 {
                x += spacing_between(&items[i - 1], item, row.spacing);
            }

            // Text is resolved once here and reused by the draw arm below,
            // so a `Line::fmt` closure isn't evaluated a third time.
            let (size, text) = match item {
                Item::Text(line) => {
                    let text = line.resolve(scratch);
                    (text_size(text, line.font_or(&self.font)), text)
                }
                _ => (item_size(item, &self.font, scratch), ""),
            };

            let y_off = match row.v_align {
                VAlign::Top => 0,
                VAlign::Center => (row_height - size.height as i32) / 2,
                VAlign::Bottom => row_height - size.height as i32,
            };
            let at = Point::new(x, y + y_off);

            match item {
                Item::Text(line) => {
                    // Unlike an inverted `Line`, an inverted row item paints
                    // only its own extent, not the full display width.
                    if line.invert {
                        Rectangle::new(at, size)
                            .into_styled(PrimitiveStyle::with_fill(INK))
                            .draw(self.target)
                            .ok();
                    }
                    let color = if line.invert { PAPER } else { INK };
                    line.font_or(&self.font).draw(text, at, color, self.target);
                }
                Item::Icon(icon) => icon.draw(self.target, at, INK),
                Item::Widget(widget) => widget.draw(self.target, at),
                Item::Gap(_) => {}
            }

            x += size.width as i32;
        }
    }

    /// Render all lines top-to-bottom, advancing the internal cursor.
    /// Returns the y coordinate just below the last rendered line.
    pub fn render_lines(&mut self, lines: &[Line<'_>]) -> i32 {
        let mut scratch = LineBuf::new();
        for line in lines {
            self.cursor_y = self.render_one(line, self.cursor_y, &mut scratch);
        }
        self.cursor_y
    }

    /// Render one [`Line`] at `y`: each `\n`-separated part, wrapped if the
    /// line asks for it, as its own visual line. Returns the y below it.
    fn render_one(&mut self, line: &Line<'_>, y: i32, scratch: &mut LineBuf) -> i32 {
        // Cloned so drawing (which borrows `self` mutably) can use it.
        let font = line.font_or(&self.font).clone();
        let text = line.resolve(scratch);
        let mut y = y;
        if line.wrap {
            let max_width = self.layout_area().size.width as i32;
            for part in Wrap::new(text, &font, max_width) {
                y = self.render_str(part, line, &font, y);
            }
        } else {
            for part in text.split('\n') {
                y = self.render_str(part, line, &font, y);
            }
        }
        y
    }

    /// Render a single visual line of already-resolved text, in `font`, with
    /// `line`'s style settings, anchored at `y` by its vertical position.
    /// Returns the y just below its line box, plus the line spacing.
    fn render_str(&mut self, text: &str, line: &Line<'_>, font: &Font, y: i32) -> i32 {
        let bb = self.target.bounding_box();
        let x = self.place_x(line.align, font.measure_width(text));
        let height = font.metrics().height();
        let top = font.line_top(y, line.vertical_position);

        // An inverted line paints the full display width, unlike an inverted
        // `Row` item, which paints only its own extent.
        if line.invert {
            Rectangle::new(
                Point::new(bb.top_left.x, top),
                Size::new(bb.size.width, height.max(0) as u32),
            )
            .into_styled(PrimitiveStyle::with_fill(INK))
            .draw(self.target)
            .ok();
        }

        let color = if line.invert { PAPER } else { INK };
        font.draw(text, Point::new(x, top), color, self.target);

        top + height + self.line_spacing
    }
}

// ---------------------------------------------------------------------------
// Word wrap
// ---------------------------------------------------------------------------

/// Iterator over the visual lines of `text` word-wrapped to `max_width` px.
///
/// Every line is a slice of `text`, so nothing is copied and there is no
/// length cap. `\n` always ends a line (so `"a\n"` is `"a"` then `""`, and
/// empty text is one empty line). Otherwise lines break at the last space
/// that fits; spaces at a break, and at the start of a line, are dropped. A
/// word wider than `max_width` on its own is broken after the last character
/// that fits (at least one, so the iterator always makes progress).
struct Wrap<'t, 'f> {
    /// Text not yet emitted; `None` once the last line has been.
    rest: Option<&'t str>,
    font: &'f Font,
    max_width: i32,
}

impl<'t, 'f> Wrap<'t, 'f> {
    fn new(text: &'t str, font: &'f Font, max_width: i32) -> Self {
        Self {
            rest: Some(text),
            font,
            max_width,
        }
    }

    /// Whether `s` is no wider than `max_width`.
    fn fits(&self, s: &str) -> bool {
        self.font.measure_width(s) <= self.max_width
    }

    /// Byte length of the first visual line of `seg` (which holds no `\n`
    /// and no leading spaces): the end of the last word that fits, or of the
    /// longest fitting prefix of the first word if even that is too wide.
    fn line_len(&self, seg: &str) -> usize {
        let mut end = 0;
        let mut pos = 0;
        for word in seg.split(' ') {
            let word_end = pos + word.len();
            pos = word_end + 1;
            if word.is_empty() {
                continue;
            }
            if !self.fits(&seg[..word_end]) {
                break;
            }
            end = word_end;
        }
        if end > 0 || seg.is_empty() {
            return end;
        }

        // The first word alone is too wide: break it between characters.
        let word = &seg[..seg.find(' ').unwrap_or(seg.len())];
        word.char_indices()
            .map(|(i, c)| i + c.len_utf8())
            .take_while(|&end| self.fits(&word[..end]))
            .last()
            .unwrap_or_else(|| word.chars().next().map_or(0, char::len_utf8))
    }
}

impl<'t> Iterator for Wrap<'t, '_> {
    type Item = &'t str;

    fn next(&mut self) -> Option<&'t str> {
        let rest = self.rest?;
        let (seg_end, newline) = match rest.find('\n') {
            Some(i) => (i, true),
            None => (rest.len(), false),
        };
        let lead = seg_end - rest[..seg_end].trim_start_matches(' ').len();
        let seg = &rest[lead..seg_end];
        let len = self.line_len(seg);

        self.rest = if !seg[len..].trim_start_matches(' ').is_empty() {
            // More words in this paragraph.
            Some(&rest[lead + len..])
        } else if newline {
            Some(&rest[seg_end + 1..])
        } else {
            None
        };
        Some(&seg[..len])
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------
//
// Layout and measurement are checked by drawing into `Recorder`, which keeps
// every pixel, and asserting on the drawn extents and the returned cursor.
// Glyph shapes are not pixel-diffed.
#[cfg(test)]
mod tests {
    use super::*;
    use embedded_graphics::mono_font::ascii::FONT_6X10;
    use std::vec::Vec;

    /// A fixed-cell font with simple, exactly-known metrics.
    const MONO: Font = Font::mono(&FONT_6X10);
    /// 6x12 fixed-width u8g2 font: 6 px per cell.
    const SMALL: Font = Font::u8g2::<fonts::u8g2_font_6x12_tr>();
    /// 14 px Helvetica: a proportional font, with a glyph ("j") whose ink
    /// starts left of the pen.
    const MEDIUM: Font = Font::u8g2::<fonts::u8g2_font_helvR14_tr>();
    /// 30 px FreeUniversal Bold: narrow glyphs with wide left bearings.
    const LARGE: Font = Font::u8g2::<fonts::u8g2_font_fub30_tr>();

    /// A `DrawTarget` of a fixed size that records every pixel drawn.
    struct Recorder {
        size: Size,
        pixels: Vec<Point>,
    }

    impl Recorder {
        fn new(w: u32, h: u32) -> Self {
            Self {
                size: Size::new(w, h),
                pixels: Vec::new(),
            }
        }

        fn xs(&self) -> (i32, i32) {
            let min = self.pixels.iter().map(|p| p.x).min().unwrap();
            let max = self.pixels.iter().map(|p| p.x).max().unwrap();
            (min, max)
        }

        fn ys(&self) -> (i32, i32) {
            let min = self.pixels.iter().map(|p| p.y).min().unwrap();
            let max = self.pixels.iter().map(|p| p.y).max().unwrap();
            (min, max)
        }
    }

    impl DrawTarget for Recorder {
        type Color = BinaryColor;
        type Error = core::convert::Infallible;

        fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
        where
            I: IntoIterator<Item = embedded_graphics::Pixel<Self::Color>>,
        {
            for embedded_graphics::Pixel(p, _) in pixels {
                self.pixels.push(p);
            }
            Ok(())
        }
    }

    impl OriginDimensions for Recorder {
        fn size(&self) -> Size {
            self.size
        }
    }

    /// A solid 4x2 block — every bit set, so its drawn extent is exactly its
    /// reported size.
    static BLOCK: Icon = Icon {
        data: &[0xF0, 0xF0],
        width: 4,
        height: 2,
    };

    /// A widget that reports a size and draws its own bounding box, so tests
    /// can see exactly where the layout put it.
    struct Box2 {
        size: Size,
    }

    impl<D: DrawTarget<Color = BinaryColor>> Widget<D> for Box2 {
        fn size(&self) -> Size {
            self.size
        }

        fn draw(&self, target: &mut D, at: Point) {
            Rectangle::new(at, self.size)
                .into_styled(PrimitiveStyle::with_fill(INK))
                .draw(target)
                .ok();
        }
    }

    // -- group measurement --------------------------------------------------

    #[test]
    fn group_size_sums_item_widths_and_inter_item_spacing() {
        let mut scratch = LineBuf::new();
        let items: [Item<'_, Recorder>; 2] = [Item::Icon(&BLOCK), Item::Icon(&BLOCK)];
        // 4 + 4 (spacing) + 4
        assert_eq!(
            group_size(&items, 4, &MONO, &mut scratch),
            Size::new(12, 2),
            "two 4x2 icons with 4px spacing"
        );
    }

    #[test]
    fn group_size_takes_the_height_of_the_tallest_item() {
        let mut scratch = LineBuf::new();
        let tall = Box2 {
            size: Size::new(3, 20),
        };
        let items: [Item<'_, Recorder>; 2] = [Item::Icon(&BLOCK), Item::Widget(&tall)];
        assert_eq!(group_size(&items, 0, &MONO, &mut scratch).height, 20);
    }

    #[test]
    fn a_gap_absorbs_the_spacing_on_both_sides() {
        let mut scratch = LineBuf::new();
        let items: [Item<'_, Recorder>; 3] =
            [Item::Icon(&BLOCK), Item::Gap(10), Item::Icon(&BLOCK)];
        // 4 + 10 + 4, with no spacing added next to the gap.
        assert_eq!(group_size(&items, 4, &MONO, &mut scratch).width, 18);
    }

    #[test]
    fn an_empty_group_measures_zero() {
        let mut scratch = LineBuf::new();
        let items: [Item<'_, Recorder>; 0] = [];
        assert_eq!(group_size(&items, 4, &MONO, &mut scratch), Size::zero());
    }

    // -- row placement ------------------------------------------------------

    #[test]
    fn left_group_starts_at_the_renderer_origin() {
        let mut rec = Recorder::new(100, 40);
        let items: [Item<'_, Recorder>; 1] = [Item::Icon(&BLOCK)];
        TextRenderer::new(&mut rec, MONO)
            .start(Point::new(7, 0))
            .render_row(&Row::new().left(&items));

        assert_eq!(rec.xs(), (7, 10)); // 4px wide starting at x=7
    }

    #[test]
    fn right_group_sits_flush_against_the_right_edge() {
        let mut rec = Recorder::new(100, 40);
        let items: [Item<'_, Recorder>; 1] = [Item::Icon(&BLOCK)];
        TextRenderer::new(&mut rec, MONO).render_row(&Row::new().right(&items));

        assert_eq!(rec.xs(), (96, 99));
    }

    #[test]
    fn center_group_is_centered_on_the_target() {
        let mut rec = Recorder::new(100, 40);
        let items: [Item<'_, Recorder>; 1] = [Item::Icon(&BLOCK)];
        TextRenderer::new(&mut rec, MONO).render_row(&Row::new().center(&items));

        // 48px either side of the 4px block.
        assert_eq!(rec.xs(), (48, 51));
    }

    #[test]
    fn left_and_right_groups_share_one_row() {
        let mut rec = Recorder::new(100, 40);
        let left: [Item<'_, Recorder>; 1] = [Item::Icon(&BLOCK)];
        let right: [Item<'_, Recorder>; 1] = [Item::Icon(&BLOCK)];
        TextRenderer::new(&mut rec, MONO).render_row(&Row::new().left(&left).right(&right));

        assert_eq!(rec.xs(), (0, 99));
        assert_eq!(rec.ys(), (0, 1), "both groups on the same two rows");
    }

    #[test]
    fn short_items_are_vertically_centered_in_a_fixed_height_row() {
        let mut rec = Recorder::new(100, 40);
        let items: [Item<'_, Recorder>; 1] = [Item::Icon(&BLOCK)];
        TextRenderer::new(&mut rec, MONO).render_row(&Row::new().left(&items).height(10));

        // (10 - 2) / 2 = 4
        assert_eq!(rec.ys(), (4, 5));
    }

    #[test]
    fn v_align_top_and_bottom_pin_short_items_to_the_row_edges() {
        let items: [Item<'_, Recorder>; 1] = [Item::Icon(&BLOCK)];

        let mut top = Recorder::new(100, 40);
        TextRenderer::new(&mut top, MONO)
            .render_row(&Row::new().left(&items).height(10).v_align(VAlign::Top));
        assert_eq!(top.ys(), (0, 1));

        let mut bottom = Recorder::new(100, 40);
        TextRenderer::new(&mut bottom, MONO)
            .render_row(&Row::new().left(&items).height(10).v_align(VAlign::Bottom));
        assert_eq!(bottom.ys(), (8, 9));
    }

    #[test]
    fn render_row_advances_the_cursor_past_the_row_plus_line_spacing() {
        let mut rec = Recorder::new(100, 40);
        let items: [Item<'_, Recorder>; 1] = [Item::Icon(&BLOCK)];
        let mut tr = TextRenderer::new(&mut rec, MONO);
        tr = tr.line_spacing(3);

        let after = tr.render_row(&Row::new().left(&items).height(10));
        assert_eq!(after, 13);
        assert_eq!(tr.cursor(), 13);
    }

    #[test]
    fn an_all_empty_row_draws_nothing_but_still_advances_by_its_height() {
        let mut rec = Recorder::new(100, 40);
        let mut tr = TextRenderer::new(&mut rec, MONO);
        let after = tr.render_row(&Row::<Recorder>::new().height(8));

        assert_eq!(after, 10); // 8 + default line_spacing of 2
        assert!(rec.pixels.is_empty());
    }

    // -- long static text ---------------------------------------------------

    /// 70 bytes: past the 64-byte `Line::fmt` buffer.
    const LONG: &str = "0123456789012345678901234567890123456789012345678901234567890123456789";

    #[test]
    fn static_text_longer_than_64_bytes_renders_in_full() {
        let mut rec = Recorder::new(500, 20);
        let line = Line::text(LONG).font(MONO);
        TextRenderer::new(&mut rec, MONO).render_lines(&[line]);

        // The last of 70 6px-wide cells starts at x = 414.
        let (_, max_x) = rec.xs();
        assert!(max_x >= 414, "max x {max_x}: text was truncated or dropped");
    }

    #[test]
    fn static_row_text_longer_than_64_bytes_renders_in_full() {
        let mut rec = Recorder::new(500, 20);
        let items = [Item::Text(Line::text(LONG).font(MONO))];
        TextRenderer::new(&mut rec, MONO).render_row(&Row::new().left(&items));

        let (_, max_x) = rec.xs();
        assert!(max_x >= 414, "max x {max_x}: text was truncated or dropped");
    }

    #[test]
    fn wrapped_word_longer_than_64_bytes_is_drawn_in_full() {
        // 300px holds 50 cells: LONG is broken after its 50th character.
        let mut rec = Recorder::new(300, 60);
        let text = std::format!("x {LONG} y");
        let line = Line::text(&text).font(MONO).wrap();
        let after = TextRenderer::new(&mut rec, MONO).render_lines(&[line]);

        assert_eq!(after, 36, "three 10px lines with 2px spacing");
        let (_, max_x) = rec.xs();
        assert!(max_x < 300, "max x {max_x}: drawn past the right edge");
        let long_line_xs = rec.pixels.iter().filter(|p| (12..22).contains(&p.y));
        assert!(
            long_line_xs.map(|p| p.x).max().unwrap() >= 294,
            "line 2 is not the first 50 characters of the long word"
        );
    }

    #[test]
    fn wrapped_line_longer_than_64_bytes_is_not_broken_early() {
        // 13 five-letter words: 77 cells = 462px, which fits a 500px target.
        let text = "abcde abcde abcde abcde abcde abcde abcde abcde abcde abcde abcde abcde abcde";
        let mut rec = Recorder::new(500, 40);
        let line = Line::text(text).font(MONO).wrap();
        let after = TextRenderer::new(&mut rec, MONO).render_lines(&[line]);

        assert_eq!(after, 12, "one 10px line plus 2px spacing");
        let (_, max_x) = rec.xs();
        assert!(max_x >= 456, "max x {max_x}: line was truncated");
    }

    #[test]
    fn wrapping_breaks_at_the_last_space_that_fits() {
        // 60px holds 10 cells: "aaaa bbbb" (9) fits, "aaaa bbbb cccc" (14) doesn't.
        let mut rec = Recorder::new(60, 40);
        let line = Line::text("aaaa bbbb cccc").font(MONO).wrap();
        let after = TextRenderer::new(&mut rec, MONO).render_lines(&[line]);

        assert_eq!(after, 24, "two 10px lines with 2px spacing");
        let second_line_xs = rec.pixels.iter().filter(|p| p.y >= 12).map(|p| p.x);
        assert!(
            second_line_xs.max().unwrap() < 24,
            "\"cccc\" alone on line 2"
        );
    }

    // -- cursor helpers -----------------------------------------------------

    #[test]
    fn rule_draws_at_the_cursor_and_advances_past_it() {
        let mut rec = Recorder::new(100, 40);
        let mut tr = TextRenderer::new(&mut rec, MONO);
        tr.set_cursor(20);
        let after = tr.rule(4, 1);

        assert_eq!(after, 23); // 20 + weight 1 + line_spacing 2
        assert!(rec.pixels.iter().all(|p| p.y == 20));
        assert_eq!(rec.xs(), (4, 95));
    }

    #[test]
    fn advance_and_set_cursor_move_without_drawing() {
        let mut rec = Recorder::new(100, 40);
        let mut tr = TextRenderer::new(&mut rec, MONO);

        assert_eq!(tr.set_cursor(10), 10);
        assert_eq!(tr.advance(5), 15);
        assert_eq!(tr.cursor(), 15);
        assert!(rec.pixels.is_empty());
    }

    // -- font metrics -------------------------------------------------------

    #[test]
    fn custom_font_metrics_split_the_character_cell_at_the_baseline() {
        let m = MONO.metrics();
        assert_eq!(m.ascent, FONT_6X10.baseline as i32);
        assert_eq!(m.height(), FONT_6X10.character_size.height as i32);
    }

    #[test]
    fn u8g2_font_metrics_are_positive_and_ordered_by_size() {
        let small = SMALL.metrics();
        let large = LARGE.metrics();
        assert!(small.ascent > 0 && small.descent >= 0);
        assert!(large.height() > small.height());
    }

    #[test]
    fn u8g2_measured_width_matches_the_drawn_extent() {
        for (font, text) in [(SMALL, "Hello, world"), (LARGE, "1il"), (MEDIUM, "jab")] {
            let mut rec = Recorder::new(200, 80);
            font.draw(text, Point::new(10, 0), INK, &mut rec);
            let w = font.measure_width(text);
            assert_eq!(
                rec.xs(),
                (10, 9 + w),
                "{text:?}: ink starts at x and spans the width"
            );
        }
    }

    #[test]
    fn u8g2_measure_width_is_zero_for_empty_text() {
        assert_eq!(SMALL.measure_width(""), 0);
    }

    #[test]
    fn a_line_without_a_font_uses_the_renderer_default() {
        let items = [Item::Text(Line::text("x"))];
        let row = Row::new().left(&items);

        let mut rec = Recorder::new(100, 80);
        let after = TextRenderer::new(&mut rec, SMALL)
            .line_spacing(0)
            .render_row(&row);
        assert_eq!(after, SMALL.metrics().height());

        let mut rec = Recorder::new(100, 80);
        let after = TextRenderer::new(&mut rec, LARGE)
            .line_spacing(0)
            .render_row(&row);
        assert_eq!(after, LARGE.metrics().height());
    }

    #[test]
    fn a_line_font_overrides_the_renderer_default() {
        let mut rec = Recorder::new(100, 80);
        let mut tr = TextRenderer::new(&mut rec, SMALL).line_spacing(0);

        let items = [Item::Text(Line::text("x").font(LARGE))];
        assert_eq!(
            tr.render_row(&Row::new().left(&items)),
            LARGE.metrics().height()
        );

        let after = tr.render_lines(&[Line::text("x").font(MONO)]);
        assert_eq!(after, LARGE.metrics().height() + MONO.metrics().height());
    }

    #[test]
    fn measure_width_custom_font_is_empty_for_empty_text() {
        assert_eq!(MONO.measure_width(""), 0);
    }

    #[test]
    fn measure_width_custom_font_is_linear_in_char_count() {
        // FONT_6X10 has character_spacing == 0, so this mainly checks the
        // char-count multiplication has no off-by-one; the `+ (count-1) *
        // spacing` term is exercised at spacing == 0 here.
        let font = &FONT_6X10;
        let one = Font::mono(font).measure_width("A");
        let two = Font::mono(font).measure_width("AB");
        let three = Font::mono(font).measure_width("ABC");

        let w = font.character_size.width as i32;
        let s = font.character_spacing as i32;

        assert_eq!(one, w);
        assert_eq!(two, 2 * w + s);
        assert_eq!(three, 3 * w + 2 * s);
    }

    // -- word wrap ----------------------------------------------------------

    /// `text` wrapped to `width` px in `MONO` (6px cells).
    fn wrap(text: &str, width: i32) -> Vec<&str> {
        Wrap::new(text, &MONO, width).collect()
    }

    #[test]
    fn wrap_breaks_at_the_last_space_that_fits_and_drops_it() {
        assert_eq!(wrap("aaaa bbbb cccc", 60), ["aaaa bbbb", "cccc"]);
        assert_eq!(wrap("aaaa   bbbb", 60), ["aaaa", "bbbb"]);
    }

    #[test]
    fn wrap_keeps_runs_of_spaces_inside_a_line() {
        assert_eq!(wrap("aa  bb", 60), ["aa  bb"]);
    }

    #[test]
    fn wrap_drops_leading_and_trailing_spaces() {
        assert_eq!(wrap("  aa  ", 60), ["aa"]);
    }

    #[test]
    fn wrap_starts_a_new_line_at_every_newline() {
        assert_eq!(wrap("ab\ncd", 60), ["ab", "cd"]);
        assert_eq!(wrap("ab  \n  cd", 60), ["ab", "cd"]);
        assert_eq!(wrap("a\n\nb", 60), ["a", "", "b"], "blank line kept");
        assert_eq!(wrap("a\n", 60), ["a", ""]);
    }

    #[test]
    fn wrap_of_empty_or_blank_text_is_one_empty_line() {
        assert_eq!(wrap("", 60), [""]);
        assert_eq!(wrap("   ", 60), [""]);
    }

    #[test]
    fn wrap_hard_breaks_a_word_too_wide_for_a_line() {
        // 30px holds 5 cells.
        assert_eq!(wrap("abcdefghijkl", 30), ["abcde", "fghij", "kl"]);
        assert_eq!(wrap("ab abcdefghij c", 30), ["ab", "abcde", "fghij", "c"]);
    }

    #[test]
    fn wrap_hard_breaks_on_char_boundaries() {
        // Two-byte chars, two cells per line.
        assert_eq!(wrap("ééééé", 12), ["éé", "éé", "é"]);
    }

    #[test]
    fn wrap_narrower_than_one_char_still_advances_a_char_per_line() {
        assert_eq!(wrap("abc", 3), ["a", "b", "c"]);
        assert_eq!(wrap("ab", 0), ["a", "b"]);
    }

    #[test]
    fn wrap_width_excludes_the_origin_x() {
        // Origin x=12 on a 60px target leaves 48px = 8 cells: "aaaa bbbb" (9)
        // must wrap, and nothing may run past x=59.
        let mut rec = Recorder::new(60, 40);
        let after = TextRenderer::new(&mut rec, MONO)
            .start(Point::new(12, 0))
            .render_lines(&[Line::text("aaaa bbbb").wrap()]);

        assert_eq!(after, 24, "two 10px lines with 2px spacing");
        // Each word starts at the origin; 4 cells end at x=35, and FONT_6X10
        // leaves a cell's rightmost column blank.
        assert_eq!(rec.xs(), (12, 34));
    }

    #[test]
    fn u8g2_wrapped_lines_stay_inside_the_layout_width() {
        // LARGE's narrow glyphs have wide left bearings; placing by the pen
        // rather than the ink would run them past the edge. 20px holds any
        // single glyph here, so nothing needs to overrun.
        let text = "lil jiji ilil 1i1 lll";
        for width in 20..120 {
            let mut rec = Recorder::new(width as u32, 400);
            TextRenderer::new(&mut rec, LARGE).render_lines(&[Line::text(text).wrap()]);
            let (_, max_x) = rec.xs();
            assert!(max_x < width, "width {width}: drawn to x={max_x}");
        }
    }

    #[test]
    fn newline_breaks_an_unwrapped_line_too() {
        let mut rec = Recorder::new(100, 40);
        let after = TextRenderer::new(&mut rec, MONO).render_lines(&[Line::text("ab\ncd")]);

        assert_eq!(after, 24, "two 10px lines with 2px spacing");
        let second = rec.pixels.iter().filter(|p| p.y >= 12).count();
        assert!(second > 0, "\"cd\" is on line 2");
    }

    #[test]
    fn every_part_of_an_inverted_multi_line_text_gets_a_band() {
        let mut rec = Recorder::new(20, 40);
        TextRenderer::new(&mut rec, MONO)
            .line_spacing(0)
            .render_lines(&[Line::text("a\nb").invert()]);

        assert_eq!(rec.ys(), (0, 19), "two 10px bands, no gap");
    }

    // -- horizontal placement -----------------------------------------------

    #[test]
    fn center_alignment_centers_within_the_layout_width() {
        // Layout width runs from x=20 to x=99.
        let mut rec = Recorder::new(100, 20);
        TextRenderer::new(&mut rec, MONO)
            .start(Point::new(20, 0))
            .render_lines(&[Line::text("ab").align(Align::Center)]);

        let (min, max) = rec.xs();
        let (left_gap, right_gap) = (min - 20, 99 - max);
        assert!(
            (left_gap - right_gap).abs() <= 1,
            "gaps {left_gap} / {right_gap}"
        );
    }

    #[test]
    fn right_alignment_ends_at_the_right_edge_whatever_the_origin() {
        for origin_x in [0, 20] {
            let mut rec = Recorder::new(100, 20);
            TextRenderer::new(&mut rec, MONO)
                .start(Point::new(origin_x, 0))
                .render_lines(&[Line::text("ab").align(Align::Right)]);
            // The last cell ends at x=99; its rightmost column is blank.
            assert_eq!(rec.xs().1, 98, "origin x {origin_x}");
        }
    }

    /// Glyphs whose ink starts well right of the pen in `LARGE` (wide
    /// left bearing), and one whose ink starts left of it in `MEDIUM`
    /// (negative bearing).
    const BEARING_CASES: [(Font, &str); 5] = [
        (LARGE, "1"),
        (LARGE, "l"),
        (LARGE, "j"),
        (LARGE, "W"),
        (MEDIUM, "j"),
    ];

    #[test]
    fn u8g2_lines_ink_flush_to_the_layout_edges() {
        for (font, text) in BEARING_CASES {
            let w = font.measure_width(text);
            for (align, want) in [(Align::Left, (10, 9 + w)), (Align::Right, (100 - w, 99))] {
                let mut rec = Recorder::new(100, 60);
                TextRenderer::new(&mut rec, font.clone())
                    .start(Point::new(10, 0))
                    .render_lines(&[Line::text(text).align(align)]);
                assert_eq!(rec.xs(), want, "{text:?}");
            }

            let mut rec = Recorder::new(100, 60);
            TextRenderer::new(&mut rec, font.clone())
                .start(Point::new(10, 0))
                .render_lines(&[Line::text(text).align(Align::Center)]);
            let (min, max) = rec.xs();
            assert!(
                ((min - 10) - (99 - max)).abs() <= 1,
                "{text:?}: {min}..{max}"
            );
        }
    }

    #[test]
    fn u8g2_row_groups_ink_flush_to_the_layout_edges() {
        for (font, text) in BEARING_CASES {
            let w = font.measure_width(text);
            let items = [Item::Text(Line::text(text))];

            let mut rec = Recorder::new(100, 60);
            TextRenderer::new(&mut rec, font.clone()).render_row(&Row::new().right(&items));
            assert_eq!(rec.xs(), (100 - w, 99), "right {text:?}");

            let mut rec = Recorder::new(100, 60);
            TextRenderer::new(&mut rec, font.clone())
                .start(Point::new(10, 0))
                .render_row(&Row::new().left(&items));
            assert_eq!(rec.xs(), (10, 9 + w), "left {text:?}");
        }
    }

    #[test]
    fn u8g2_leading_and_trailing_spaces_pad_the_text() {
        // SMALL is 6px a cell, so two spaces pad by 12px.
        let ab = SMALL.measure_width("ab");
        assert_eq!(SMALL.measure_width("  ab "), 12 + ab + 6);
        assert_eq!(SMALL.measure_width("   "), 18);

        for (text, align, want) in [
            ("  ab", Align::Left, (22, 21 + ab)),
            ("ab  ", Align::Right, (88 - ab, 87)),
        ] {
            let mut rec = Recorder::new(100, 40);
            TextRenderer::new(&mut rec, SMALL)
                .start(Point::new(10, 0))
                .render_lines(&[Line::text(text).align(align)]);
            assert_eq!(rec.xs(), want, "{text:?}");
        }

        // A space-led row item sits that far right of the previous one.
        let items = [Item::Text(Line::text("ab")), Item::Text(Line::text("  ab"))];
        let mut rec = Recorder::new(100, 40);
        TextRenderer::new(&mut rec, SMALL).render_row(&Row::new().left(&items).spacing(0));
        assert_eq!(rec.xs(), (0, ab + 12 + ab - 1));
    }

    #[test]
    fn an_inverted_u8g2_row_item_covers_its_ink() {
        // The band is the item's measured extent; text drawn in PAPER on top
        // of it must not stick out of it.
        let items = [Item::Text(Line::text("1").invert())];
        let mut rec = Recorder::new(100, 60);
        TextRenderer::new(&mut rec, LARGE).render_row(&Row::new().right(&items));
        assert_eq!(rec.xs(), (100 - LARGE.measure_width("1"), 99));
    }

    #[test]
    fn row_center_group_centers_within_the_layout_width() {
        let mut rec = Recorder::new(100, 40);
        let items: [Item<'_, Recorder>; 1] = [Item::Icon(&BLOCK)];
        TextRenderer::new(&mut rec, MONO)
            .start(Point::new(20, 0))
            .render_row(&Row::new().center(&items));

        // Layout width 20..=99 (80px) leaves 38px either side of the block.
        assert_eq!(rec.xs(), (58, 61));
    }

    // -- vertical position --------------------------------------------------

    /// Row span of an inverted `MONO` line anchored at y=30 by `vp`, and the
    /// cursor after it (line spacing 0). Mono glyphs stay inside the cell,
    /// so the drawn rows are exactly the line box.
    fn mono_box(vp: VerticalPosition) -> ((i32, i32), i32) {
        let mut rec = Recorder::new(40, 80);
        let mut tr = TextRenderer::new(&mut rec, MONO).line_spacing(0);
        tr.set_cursor(30);
        let after = tr.render_lines(&[Line::text("Ag").invert().vertical_position(vp)]);
        (rec.ys(), after)
    }

    #[test]
    fn mono_fonts_honor_vertical_position() {
        let h = MONO.metrics().height();
        let baseline = FONT_6X10.baseline as i32;
        assert_eq!(mono_box(VerticalPosition::Top), ((30, 29 + h), 30 + h));
        assert_eq!(
            mono_box(VerticalPosition::Baseline),
            ((30 - baseline, 29 - baseline + h), 30 - baseline + h)
        );
        assert_eq!(
            mono_box(VerticalPosition::Center),
            ((30 - h / 2, 29 - h / 2 + h), 30 - h / 2 + h)
        );
        assert_eq!(mono_box(VerticalPosition::Bottom), ((30 - h, 29), 30));
    }

    #[test]
    fn a_mono_baseline_line_puts_its_baseline_on_the_cursor() {
        // FONT_6X10's "A" sits on the baseline row and goes no lower.
        let mut rec = Recorder::new(40, 80);
        let mut tr = TextRenderer::new(&mut rec, MONO);
        tr.set_cursor(30);
        tr.render_lines(&[Line::text("A").vertical_position(VerticalPosition::Baseline)]);
        assert_eq!(rec.ys().1, 30);
    }

    #[test]
    fn u8g2_baseline_line_draws_where_u8g2_puts_its_baseline() {
        let FontKind::U8g2(fr) = &MEDIUM.0 else {
            unreachable!()
        };
        // Lines are placed by their ink, so start u8g2's pen where that puts it.
        let pen_x = -MEDIUM.span("Agy").0;
        let mut direct = Recorder::new(200, 80);
        fr.render_aligned(
            "Agy",
            Point::new(pen_x, 40),
            VerticalPosition::Baseline,
            HorizontalAlignment::Left,
            FontColor::Transparent(INK),
            &mut direct,
        )
        .ok();

        let mut rec = Recorder::new(200, 80);
        let mut tr = TextRenderer::new(&mut rec, MEDIUM).line_spacing(0);
        tr.set_cursor(40);
        let after =
            tr.render_lines(&[Line::text("Agy").vertical_position(VerticalPosition::Baseline)]);

        assert_eq!(rec.pixels, direct.pixels);
        let m = MEDIUM.metrics();
        assert_eq!(
            after,
            40 - (m.ascent + 1) + m.height(),
            "advance past the box"
        );
    }

    #[test]
    fn the_line_after_a_bottom_anchored_line_starts_at_the_old_cursor() {
        let mut rec = Recorder::new(40, 80);
        let mut tr = TextRenderer::new(&mut rec, MONO).line_spacing(0);
        tr.set_cursor(30);
        let after = tr.render_lines(&[
            Line::text("a").vertical_position(VerticalPosition::Bottom),
            Line::text("b").invert(),
        ]);
        let h = MONO.metrics().height();
        assert_eq!(after, 30 + h);
        let band_top = rec.pixels.iter().map(|p| p.y).filter(|&y| y >= 30).min();
        assert_eq!(band_top, Some(30));
    }
}
