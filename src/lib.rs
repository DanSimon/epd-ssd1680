//! `no_std` driver for SSD1680 (and SSD1681) e-paper panels, with a blocking
//! ([`epd::Epd`]) and an async (`epd_async::EpdAsync`) driver, plus 1-bpp
//! drawing helpers ([`graphics`]) and a text layout helper
//! (`text_renderer`) on top of `embedded-graphics`.
//!
//! The panel is chosen at runtime by passing an [`epd::EpdModel`] to the
//! driver (one of the `EPD*` consts, or one built with
//! [`epd::EpdModel::new`]); [`epd_framebuffer!`] declares a framebuffer type
//! sized for it, and [`epd_waveform!`] embeds a custom waveform LUT. Start
//! with the [`epd`] module docs.
//!
//! # Features
//!
//! Both are on by default:
//!
//! - `async`: the `epd_async` module (`EpdAsync`, on `embedded-hal-async`).
//! - `text`: the `text_renderer` module, which brings in `u8g2-fonts` and
//!   `heapless`. Without it the crate depends only on `embedded-hal` and
//!   `embedded-graphics`.
//!
//! The crate is `no_std` except when built for `cargo test`, where `std` is
//! pulled back in so the test harness can run on the host.
#![cfg_attr(not(test), no_std)]
#![warn(missing_docs, missing_debug_implementations)]
#![forbid(unsafe_code)]

mod cmd;
pub mod epd;
#[cfg(feature = "async")]
pub mod epd_async;
pub mod graphics;
#[cfg(feature = "text")]
pub mod text_renderer;

#[cfg(test)]
mod driver_tests;

// Re-exports used by the `epd_framebuffer!` macro so callers don't need to
// depend on `embedded-graphics` directly to name a framebuffer type. Not API:
// the macro's expansion is the only intended user.
#[doc(hidden)]
pub mod __private {
    pub use embedded_graphics::framebuffer::{Framebuffer, buffer_size};
    pub use embedded_graphics::pixelcolor::BinaryColor;
    pub use embedded_graphics::pixelcolor::raw::{LittleEndian, RawU1};
}

/// Define a 1-bpp [`embedded_graphics::framebuffer::Framebuffer`] type alias
/// sized for a specific panel.
///
/// The driver itself is model-agnostic at runtime, but the framebuffer must
/// have its dimensions fixed at compile time (it owns its backing `[u8; N]`).
/// This macro derives `WIDTH`, `HEIGHT`, and the byte count `N` from any
/// [`crate::epd::EpdModel`] const, so the panel is chosen at the use-site.
///
/// **A new framebuffer is all black.** `Framebuffer::new()` zero-fills it,
/// and a zero bit is [`INK`](crate::graphics::INK) (`BinaryColor::Off`) on
/// these panels. Clear it to [`PAPER`](crate::graphics::PAPER) before
/// drawing, and draw in `INK`:
///
/// ```
/// use embedded_graphics::prelude::*;
/// use epd_ssd1680::epd::EPD213;
/// use epd_ssd1680::graphics::PAPER;
///
/// epd_ssd1680::epd_framebuffer!(MyFb, EPD213);
///
/// let mut fb = MyFb::new();
/// fb.clear(PAPER).unwrap();
/// assert_eq!(fb.data().len(), EPD213.frame_len());
/// ```
///
/// The type alias is private unless a visibility is written before the
/// name, as for any item. Doc comments and other attributes before the
/// visibility are applied to the alias:
///
/// ```
/// # use epd_ssd1680::epd::EPD213;
/// epd_ssd1680::epd_framebuffer!(
///     /// The board's framebuffer.
///     pub BoardFb, EPD213
/// );
/// ```
///
/// Without a visibility the alias can't be named outside its module:
///
/// ```compile_fail,E0603
/// mod board {
///     epd_ssd1680::epd_framebuffer!(Fb, epd_ssd1680::epd::EPD213);
/// }
/// let _fb = board::Fb::new();
/// ```
#[macro_export]
macro_rules! epd_framebuffer {
    ($(#[$meta:meta])* $vis:vis $name:ident, $model:expr) => {
        $(#[$meta])*
        $vis type $name = $crate::__private::Framebuffer<
            $crate::__private::BinaryColor,
            $crate::__private::RawU1,
            $crate::__private::LittleEndian,
            { $model.width() },
            { $model.height() },
            {
                $crate::__private::buffer_size::<$crate::__private::BinaryColor>(
                    $model.width(),
                    $model.height(),
                )
            },
        >;
    };
}

/// Bundle a 159-byte EPD waveform LUT binary file into the firmware as a
/// `&'static [u8; 159]` const, ready to assign to `custom_lut`.
///
/// The path is resolved relative to the file where the macro is invoked,
/// identical to [`include_bytes!`]. A file of any other length fails the
/// build.
///
/// The const is private unless a visibility is written before the name, as
/// for any item. Doc comments and other attributes before the visibility
/// are applied to the const.
///
/// ```rust,ignore
/// use epd_ssd1680::epd::DisplayMode;
///
/// epd_ssd1680::epd_waveform!(
///     /// Fast waveform for a 2.13″ panel.
///     pub MY_LUT,
///     "../waveforms/fast.bin"
/// );
///
/// epd.display_mode = DisplayMode::Custom;
/// epd.custom_lut = Some(MY_LUT);
/// ```
#[macro_export]
macro_rules! epd_waveform {
    ($(#[$meta:meta])* $vis:vis $name:ident, $path:literal) => {
        $(#[$meta])*
        $vis const $name: &'static [u8; 159] = {
            const BYTES: &[u8] = include_bytes!($path);
            assert!(
                BYTES.len() == 159,
                "EPD waveform LUT must be exactly 159 bytes"
            );
            match BYTES.first_chunk::<159>() {
                Some(lut) => lut,
                None => unreachable!(),
            }
        };
    };
}

#[cfg(test)]
mod tests {
    use crate::__private::BinaryColor;
    use crate::__private::buffer_size;
    use crate::epd::EPD213;

    // Expands `epd_waveform!` so the macro is compiled; its 159-byte length
    // check is a compile-time assert, so only the bytes need checking here.
    epd_waveform!(
        /// Fixture: bytes 0, 1, …, 158.
        TEST_WAVEFORM,
        "testdata/waveform.bin"
    );

    #[test]
    fn epd_waveform_macro_embeds_file() {
        assert_eq!(TEST_WAVEFORM[0], 0);
        assert_eq!(TEST_WAVEFORM[158], 158);
    }

    // Sanity-check that `epd_framebuffer!` derives the same byte count that
    // `EpdModel::byte_width() * height` implies for a real panel, i.e. that
    // the macro's const-generic `N` plumbing is wired correctly end to end.
    epd_framebuffer!(TestFb213, EPD213);

    #[test]
    fn epd_framebuffer_macro_sizes_buffer_for_model() {
        let fb = TestFb213::new();
        let expected = EPD213.byte_width() * EPD213.height();
        assert_eq!(fb.data().len(), expected);
        assert_eq!(
            fb.data().len(),
            buffer_size::<BinaryColor>(EPD213.width(), EPD213.height())
        );
    }

    // Items declared in a child module with each visibility form. Naming the
    // `pub` and `pub(super)` ones from here checks that `$vis` reaches the
    // emitted item; the private form is checked from inside the module (and
    // its privacy by the `compile_fail` doctest on `epd_framebuffer!`).
    mod declared {
        use crate::epd::EPD213;

        epd_framebuffer!(PrivateFb, EPD213);
        epd_framebuffer!(pub PubFb, EPD213);
        epd_framebuffer!(
            /// A framebuffer with a doc comment and a second attribute.
            #[allow(dead_code)]
            pub(in super) DocFb, EPD213
        );

        epd_waveform!(PRIVATE_LUT, "testdata/waveform.bin");
        epd_waveform!(pub PUB_LUT, "testdata/waveform.bin");
        epd_waveform!(
            /// A LUT with a doc comment and a second attribute.
            #[allow(dead_code)]
            pub(super) DOC_LUT,
            "testdata/waveform.bin"
        );

        /// The private forms' sizes, read from inside the module.
        pub fn private_forms() -> (usize, u8) {
            (PrivateFb::new().data().len(), PRIVATE_LUT[158])
        }
    }

    #[test]
    fn macros_take_the_callers_visibility() {
        assert_eq!(declared::private_forms(), (EPD213.frame_len(), 158));
        assert_eq!(declared::PubFb::new().data().len(), EPD213.frame_len());
        assert_eq!(declared::DocFb::new().data().len(), EPD213.frame_len());
        assert_eq!(declared::PUB_LUT, TEST_WAVEFORM);
        assert_eq!(declared::DOC_LUT, TEST_WAVEFORM);
    }
}
