//! Async SSD1680/SSD1681 driver, [`EpdAsync`]: the same API as the blocking
//! [`Epd`](crate::epd::Epd) over `embedded-hal-async` traits. The panel
//! models and shared types live in [`crate::epd`]; its notes on drawing,
//! refresh modes and sleep apply here too.

use core::future::{Future, poll_fn};
use core::pin::pin;
use core::task::Poll;

use embedded_hal::digital::{InputPin, OutputPin};
use embedded_hal_async::delay::DelayNs;
use embedded_hal_async::digital::Wait;
use embedded_hal_async::spi::SpiDevice;

use crate::epd::{BUSY_SETTLE_MS, BorderMode, DisplayMode, EpdModel};

/// Re-exported from [`crate::epd`], which both drivers share them with.
pub use crate::epd::{DriverState, Error};

mod driver;

/// Async SSD1680 e-paper driver.
///
/// Drop-in async counterpart to [`crate::epd::Epd`].  Uses the
/// `embedded-hal-async` `SpiDevice` and delay traits so all operations yield
/// instead of blocking.  The SPI device owns chip select (wrap a bus and CS
/// pin in `embedded_hal_bus::spi::ExclusiveDevice`, or use a shared-bus
/// device).  DC/RST/BUSY remain synchronous `embedded-hal` digital traits —
/// they are fast register writes that don't benefit from async. The three
/// pins must share one error type (see [`Error::Pin`]).
///
/// `wait_until_idle` awaits BUSY going low (`wait_for_low()`) instead of
/// polling it, racing it against a [`busy_timeout_ms`](Self::busy_timeout_ms)
/// delay: if the delay wins, the wait fails with [`Error::BusyTimeout`].
/// For interrupt-driven operation, call `display_frame(false)` and await the
/// BUSY signal externally, through [`busy_pin`](Self::busy_pin).
pub struct EpdAsync<SPI, DC, RST, BUSY, D> {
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
    ///
    /// [`VCOM_SENSE_DURATION_DEFAULT_SECS`]: crate::epd::VCOM_SENSE_DURATION_DEFAULT_SECS
    pub vcom_sense_duration_secs: u8,
    /// How long a BUSY wait lasts, in milliseconds, before it fails with
    /// [`Error::BusyTimeout`]. Counted from after the [`BUSY_SETTLE_MS`]
    /// delay. Defaults to [`BUSY_TIMEOUT_DEFAULT_MS`] (30 s); `u32::MAX`
    /// (about 49 days) means no timeout.
    ///
    /// [`BUSY_TIMEOUT_DEFAULT_MS`]: crate::epd::BUSY_TIMEOUT_DEFAULT_MS
    pub busy_timeout_ms: u32,
    /// Tracks whether the panel is awake. The BUSY pin is unreliable while
    /// the panel sleeps, so `is_busy()` / `wait_until_idle()` short-circuit
    /// to "not busy" while this is `false`.
    awake: bool,
}

impl<SPI, DC, RST, BUSY, D> EpdAsync<SPI, DC, RST, BUSY, D>
where
    SPI: SpiDevice,
    DC: OutputPin,
    RST: OutputPin<Error = DC::Error>,
    BUSY: InputPin<Error = DC::Error> + Wait,
    D: DelayNs,
{
    /// [`wait_until_idle`](Self::wait_until_idle), with `timeout_ms` in place
    /// of `busy_timeout_ms`.
    async fn wait_idle(&mut self, timeout_ms: u32) -> Result<(), Error<SPI::Error, DC::Error>> {
        if !self.awake {
            return Ok(());
        }
        self.delay.delay_ms(BUSY_SETTLE_MS).await;
        let idle = self.busy.wait_for_low();
        let timeout = self.delay.delay_ms(timeout_ms);
        match select(idle, timeout).await {
            Either::First(res) => res.map_err(Error::Pin),
            Either::Second(()) => Err(Error::BusyTimeout),
        }
    }
}

/// Which of [`select`]'s two futures finished first, with its output.
enum Either<A, B> {
    First(A),
    Second(B),
}

/// Run two futures together and return the output of whichever finishes
/// first, dropping the other. `first` is polled first, so it wins a tie.
async fn select<A: Future, B: Future>(first: A, second: B) -> Either<A::Output, B::Output> {
    let mut first = pin!(first);
    let mut second = pin!(second);
    poll_fn(|cx| {
        if let Poll::Ready(out) = first.as_mut().poll(cx) {
            return Poll::Ready(Either::First(out));
        }
        if let Poll::Ready(out) = second.as_mut().poll(cx) {
            return Poll::Ready(Either::Second(out));
        }
        Poll::Pending
    })
    .await
}
