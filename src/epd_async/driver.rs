//! The driver's methods, except `wait_idle`, written once for both drivers.
//! This is `EpdAsync`'s copy; `tools/unasync.py` generates `Epd`'s
//! (`src/epd/driver.rs`) from it, so edit here and regenerate. The docs serve
//! both drivers, so they say neither "blocks" nor "awaits".

use core::fmt;

use embedded_graphics::primitives::Rectangle;
use embedded_hal::digital::{InputPin, OutputPin};
use embedded_hal_async::delay::DelayNs;
use embedded_hal_async::digital::Wait;
use embedded_hal_async::spi::SpiDevice;

use super::{DriverState, EpdAsync, Error};
use crate::cmd;
use crate::epd::{
    BUSY_TIMEOUT_DEFAULT_MS, BorderMode, DATA_ENTRY_MODE, DisplayMode, DisplayRam, EpdModel,
    FILL_CHUNK, PixelWindow, VCOM_CONTROL_BYTES, VCOM_SENSE_DURATION_DEFAULT_SECS, check_frame_len,
    vcom_sense_duration_byte, vcom_sense_timeout_ms,
};

/// The model, the mode fields (for `custom_lut`, only whether one is set)
/// and whether the panel is awake. The peripherals are left out: HAL types
/// rarely implement `Debug`.
impl<SPI, DC, RST, BUSY, D> fmt::Debug for EpdAsync<SPI, DC, RST, BUSY, D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EpdAsync")
            .field("model", &self.model)
            .field("display_mode", &self.display_mode)
            .field("custom_lut", &self.custom_lut.map(|_| ..))
            .field("border_mode", &self.border_mode)
            .field("vcom_sense_duration_secs", &self.vcom_sense_duration_secs)
            .field("busy_timeout_ms", &self.busy_timeout_ms)
            .field("awake", &self.awake)
            .finish_non_exhaustive()
    }
}

impl<SPI, DC, RST, BUSY, D> EpdAsync<SPI, DC, RST, BUSY, D>
where
    SPI: SpiDevice,
    DC: OutputPin,
    RST: OutputPin<Error = DC::Error>,
    BUSY: InputPin<Error = DC::Error> + Wait,
    D: DelayNs,
{
    /// Create a new driver.
    ///
    /// `spi` is an `SpiDevice`, which drives the panel's CS line. Pins must
    /// already be configured (direction, pull-ups, initial state). The
    /// recommended initial states are: DC low, RST high.
    ///
    /// The driver keeps its own copy of `model`, which can be one of the
    /// `EPD*` consts or a model built at run time.
    pub fn new(model: EpdModel, spi: SPI, dc: DC, rst: RST, busy: BUSY, delay: D) -> Self {
        Self {
            model,
            spi,
            dc,
            rst,
            busy,
            delay,
            display_mode: DisplayMode::default(),
            custom_lut: None,
            border_mode: BorderMode::default(),
            vcom_sense_duration_secs: VCOM_SENSE_DURATION_DEFAULT_SECS,
            busy_timeout_ms: BUSY_TIMEOUT_DEFAULT_MS,
            awake: false,
        }
    }

    /// The panel model the driver was created with.
    pub fn model(&self) -> &EpdModel {
        &self.model
    }

    /// The BUSY input, for interrupt-driven code that waits on it itself
    /// after `display_frame(false)` or `sense_vcom(false)`.
    pub fn busy_pin(&mut self) -> &mut BUSY {
        &mut self.busy
    }

    /// Give back the SPI device, pins and delay. Sends nothing to the panel.
    ///
    /// The driver's software state (the mode fields and whether the panel
    /// is awake) is dropped with it: call [`save_state`](Self::save_state)
    /// first to keep it for the next driver.
    pub fn release(self) -> (SPI, DC, RST, BUSY, D) {
        (self.spi, self.dc, self.rst, self.busy, self.delay)
    }

    /// Capture the driver's software state (see [`DriverState`]).
    pub fn save_state(&self) -> DriverState {
        DriverState {
            display_mode: self.display_mode,
            custom_lut: self.custom_lut,
            border_mode: self.border_mode,
            vcom_sense_duration_secs: self.vcom_sense_duration_secs,
            busy_timeout_ms: self.busy_timeout_ms,
            awake: self.awake,
        }
    }

    /// Restore state captured by [`save_state`](Self::save_state) onto a
    /// freshly constructed driver.
    pub fn load_state(&mut self, state: DriverState) {
        self.display_mode = state.display_mode;
        self.custom_lut = state.custom_lut;
        self.border_mode = state.border_mode;
        self.vcom_sense_duration_secs = state.vcom_sense_duration_secs;
        self.busy_timeout_ms = state.busy_timeout_ms;
        self.awake = state.awake;
    }

    // ------------------------------------------------------------------
    // Low-level SPI helpers
    // ------------------------------------------------------------------

    // DC can't change inside an SPI transaction, so a command byte and its
    // data are always separate transactions.

    async fn cmd(&mut self, command: u8) -> Result<(), Error<SPI::Error, DC::Error>> {
        self.dc.set_low().map_err(Error::Pin)?;
        self.spi.write(&[command]).await.map_err(Error::Spi)
    }

    async fn data_byte(&mut self, byte: u8) -> Result<(), Error<SPI::Error, DC::Error>> {
        self.data(&[byte]).await
    }

    async fn data(&mut self, buf: &[u8]) -> Result<(), Error<SPI::Error, DC::Error>> {
        self.dc.set_high().map_err(Error::Pin)?;
        self.spi.write(buf).await.map_err(Error::Spi)
    }

    // ------------------------------------------------------------------
    // Timing helpers
    // ------------------------------------------------------------------

    /// Wait until the panel drops BUSY. Waits [`BUSY_SETTLE_MS`] first so a
    /// command that has only just been sent has time to raise BUSY before
    /// the pin is checked.
    ///
    /// Returns at once while the panel is asleep. Fails with
    /// [`Error::BusyTimeout`] if BUSY is still high after
    /// [`busy_timeout_ms`](Self::busy_timeout_ms).
    ///
    /// [`BUSY_SETTLE_MS`]: crate::epd::BUSY_SETTLE_MS
    pub async fn wait_until_idle(&mut self) -> Result<(), Error<SPI::Error, DC::Error>> {
        self.wait_idle(self.busy_timeout_ms).await
    }

    /// Whether the panel is driving BUSY high. Always `false` while the panel
    /// is asleep, without reading the pin.
    pub fn is_busy(&mut self) -> Result<bool, Error<SPI::Error, DC::Error>> {
        if !self.awake {
            return Ok(false);
        }
        self.busy.is_high().map_err(Error::Pin)
    }

    /// Hardware-reset the panel: RST high for 20 ms, low for 2 ms, then high
    /// again and a further 20 ms for the panel to come out of reset.
    ///
    /// [`init`](Self::init) does this itself; a reset on its own leaves the
    /// panel unconfigured.
    pub async fn reset(&mut self) -> Result<(), Error<SPI::Error, DC::Error>> {
        self.rst.set_high().map_err(Error::Pin)?;
        self.delay.delay_ms(20).await;
        self.rst.set_low().map_err(Error::Pin)?;
        self.delay.delay_ms(2).await;
        self.rst.set_high().map_err(Error::Pin)?;
        // Let the panel come out of reset. The `wait_until_idle` that follows
        // in `init` waits a further `BUSY_SETTLE_MS` before checking BUSY, so
        // init can't race ahead of a panel that hasn't asserted BUSY yet.
        self.delay.delay_ms(20).await;
        Ok(())
    }

    // ------------------------------------------------------------------
    // Window / counter setup
    // ------------------------------------------------------------------

    /// Set the RAM window to columns `x..x + w`, rows `y..y + h`, and point
    /// the address counter at its top-left corner.
    async fn set_update_area(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
    ) -> Result<(), Error<SPI::Error, DC::Error>> {
        self.set_ram_window(x, y, w, h).await?;
        self.set_ram_counter(x, y).await
    }

    /// Set the RAM window (0x44/0x45) to columns `x..x + w`, rows
    /// `y..y + h`, the X range widened outward to whole bytes. RAM writes
    /// land only inside it, wrapping to the next row at its right edge.
    ///
    /// `w` and `h` must be at least 1.
    async fn set_ram_window(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
    ) -> Result<(), Error<SPI::Error, DC::Error>> {
        let (xstart, xend) = self.model.x_window(x, w);
        let ystart = y as i32;
        let yend = (y + h - 1) as i32;

        self.cmd(cmd::SET_RAM_X_WINDOW).await?;
        self.data_byte(xstart).await?;
        self.data_byte(xend).await?;

        self.cmd(cmd::SET_RAM_Y_WINDOW).await?;
        self.data_byte((ystart & 0xFF) as u8).await?;
        self.data_byte(((ystart >> 8) & 0xFF) as u8).await?;
        self.data_byte((yend & 0xFF) as u8).await?;
        self.data_byte(((yend >> 8) & 0xFF) as u8).await?;
        Ok(())
    }

    /// Point the RAM X/Y address counter (0x4E/0x4F) at pixel `(x, y)`.
    ///
    /// Both RAM planes share this one counter, and every RAM write advances
    /// it, so each full-plane write resets it to the window origin first.
    async fn set_ram_counter(
        &mut self,
        x: usize,
        y: usize,
    ) -> Result<(), Error<SPI::Error, DC::Error>> {
        let xstart = (x / 8) as u8 + self.model.x_offset();
        let ystart = y as i32;

        self.cmd(cmd::SET_RAM_X_COUNTER).await?;
        self.data_byte(xstart).await?;

        self.cmd(cmd::SET_RAM_Y_COUNTER).await?;
        self.data_byte((ystart & 0xFF) as u8).await?;
        self.data_byte(((ystart >> 8) & 0xFF) as u8).await?;

        Ok(())
    }

    // ------------------------------------------------------------------
    // Initialization
    // ------------------------------------------------------------------

    /// Wake the panel (hardware + software reset) and configure it, uploading
    /// the custom LUT if `display_mode` is [`DisplayMode::Custom`].
    ///
    /// Fails with [`Error::MissingLut`], before touching the panel, if
    /// `display_mode` is `Custom` and `custom_lut` is `None`, and with
    /// [`Error::BusyTimeout`] if the panel stays busy.
    pub async fn init(&mut self) -> Result<(), Error<SPI::Error, DC::Error>> {
        self.init_with(self.display_mode).await
    }

    /// [`init`](Self::init), with `mode` in place of `display_mode`.
    async fn init_with(&mut self, mode: DisplayMode) -> Result<(), Error<SPI::Error, DC::Error>> {
        if mode == DisplayMode::Custom && self.custom_lut.is_none() {
            return Err(Error::MissingLut);
        }
        self.awake = true;
        self.reset().await?;
        self.wait_until_idle().await?;

        self.cmd(cmd::SW_RESET).await?;
        self.wait_until_idle().await?;

        // A copy, so its bytes don't borrow `self` across the writes.
        let model = self.model;

        self.cmd(cmd::DRIVER_OUTPUT_CONTROL).await?;
        self.data(&model.driver_output()).await?;

        // Select internal temperature sensor (POR default is external I2C sensor
        // via TSDA/TSCL, which most boards don't wire up).
        self.cmd(cmd::TEMP_SENSOR_CONTROL).await?;
        self.data_byte(cmd::TEMP_SENSOR_INTERNAL).await?;

        self.cmd(cmd::DATA_ENTRY_MODE_SETTING).await?;
        self.data_byte(DATA_ENTRY_MODE).await?;

        self.set_update_area(0, 0, model.width(), model.height())
            .await?;

        self.cmd(cmd::DISPLAY_UPDATE_CONTROL_1).await?;
        self.data(model.update_control_1()).await?;

        self.send_border_mode().await?;

        if mode == DisplayMode::Custom {
            self.send_lut().await?;
        }

        self.wait_until_idle().await
    }

    // ------------------------------------------------------------------
    // Border waveform control
    // ------------------------------------------------------------------

    /// Send the current [`BorderMode`] to the panel via command 0x3C.
    ///
    /// Called automatically by `init()`, but exposed so callers can change
    /// the border behavior (e.g. switch to [`BorderMode::Vcom`] before a
    /// flicker-free fast refresh) without a full re-init.
    pub async fn send_border_mode(&mut self) -> Result<(), Error<SPI::Error, DC::Error>> {
        self.cmd(cmd::BORDER_WAVEFORM_CONTROL).await?;
        self.data_byte(self.border_mode.to_byte()).await
    }

    // ------------------------------------------------------------------
    // VCOM sensing
    // ------------------------------------------------------------------

    /// Trigger the panel's VCOM sensing routine (commands 0x2B, 0x29, 0x28).
    ///
    /// This is an on-demand hardware measurement, not a persistent mode —
    /// unlike [`send_border_mode`](Self::send_border_mode), it is **not**
    /// called automatically by `init()`. Call it explicitly, while the panel
    /// is awake (i.e. after `init()` and before `sleep()`), whenever you want
    /// the panel to measure VCOM.
    ///
    /// Sequence, per the SSD1680 datasheet's Command Table:
    /// 1. `0x2B` — writes the fixed glitch-reduction byte pair `04 63`
    ///    (datasheet-mandated, not configurable).
    /// 2. `0x29` — writes `self.vcom_sense_duration_secs` (clamped to
    ///    1-16s, default 10s) as the stabilization hold time.
    /// 3. `0x28` — enters VCOM sensing mode and holds. The panel drives BUSY
    ///    high for the configured duration while it measures.
    ///
    /// If `wait` is `true`, waits until BUSY goes low, i.e. until sensing
    /// completes — mirroring [`display_frame`](Self::display_frame)'s `wait`
    /// flag. That wait's timeout is
    /// [`busy_timeout_ms`](Self::busy_timeout_ms) plus the sense duration,
    /// so a short timeout doesn't fail a sense that is working; past it the
    /// call fails with [`Error::BusyTimeout`]. If `false`, returns
    /// immediately after issuing 0x28 and leaves waiting (or
    /// interrupt-driven BUSY handling) to the caller.
    ///
    /// The datasheet says 0x28 requires CLKEN=1 and ANALOGEN=1 (see
    /// register 0x22). It is unconfirmed whether that needs an explicit
    /// 0x22/0x20 enable sequence first; `sense_vcom` sends none. If sensing
    /// misbehaves on hardware, check this first.
    ///
    /// **Read-back limitation: the sensed VCOM value cannot be retrieved
    /// through this driver.** The panel stores the measurement in an
    /// internal register; reading it back requires command 0x2D (OTP
    /// Register Read) and/or programming it via 0x2A (Program VCOM OTP),
    /// both explicitly out of scope for this crate (no OTP writes, no read
    /// commands). `sense_vcom` can only trigger the analog measurement — it
    /// has no observable effect through this driver beyond BUSY-pin timing.
    pub async fn sense_vcom(&mut self, wait: bool) -> Result<(), Error<SPI::Error, DC::Error>> {
        self.cmd(cmd::WRITE_VCOM_CONTROL).await?;
        self.data_byte(VCOM_CONTROL_BYTES[0]).await?;
        self.data_byte(VCOM_CONTROL_BYTES[1]).await?;

        self.cmd(cmd::VCOM_SENSE_DURATION).await?;
        self.data_byte(vcom_sense_duration_byte(self.vcom_sense_duration_secs))
            .await?;

        self.cmd(cmd::VCOM_SENSE).await?;
        if wait {
            self.wait_idle(vcom_sense_timeout_ms(
                self.busy_timeout_ms,
                self.vcom_sense_duration_secs,
            ))
            .await?;
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // LUT
    // ------------------------------------------------------------------

    /// Upload the custom 159-byte waveform LUT to the panel.
    ///
    /// Fails with [`Error::MissingLut`], sending nothing, if `custom_lut` is
    /// `None`.
    pub async fn send_lut(&mut self) -> Result<(), Error<SPI::Error, DC::Error>> {
        let lut = self.custom_lut.ok_or(Error::MissingLut)?;
        self.cmd(cmd::WRITE_LUT).await?;
        self.data(&lut[..cmd::LUT_WAVEFORM_LEN]).await?;

        self.cmd(cmd::END_OPTION).await?;
        self.data_byte(lut[cmd::LUT_END_OPTION]).await?;
        self.cmd(cmd::GATE_DRIVING_VOLTAGE).await?;
        self.data_byte(lut[cmd::LUT_GATE_VOLTAGE]).await?;
        self.cmd(cmd::SOURCE_DRIVING_VOLTAGE).await?;
        self.data_byte(lut[cmd::LUT_SOURCE_VOLTAGE]).await?;
        self.data_byte(lut[cmd::LUT_SOURCE_VOLTAGE + 1]).await?;
        self.data_byte(lut[cmd::LUT_SOURCE_VOLTAGE + 2]).await?;
        self.cmd(cmd::WRITE_VCOM_REGISTER).await?;
        self.data_byte(lut[cmd::LUT_VCOM]).await
    }

    // ------------------------------------------------------------------
    // Frame operations
    // ------------------------------------------------------------------

    /// Fill the 0x24 (new image) RAM plane with a single byte value
    /// (0xFF = white, 0x00 = black). Same as
    /// [`clear_to(color, DisplayRam::Bw)`](Self::clear_to).
    pub async fn clear(&mut self, color: u8) -> Result<(), Error<SPI::Error, DC::Error>> {
        self.clear_to(color, DisplayRam::Bw).await
    }

    /// Fill the selected RAM plane(s) with a single byte value
    /// (0xFF = white, 0x00 = black).
    ///
    /// Before a full (slow) refresh, clear [`DisplayRam::Both`] so the
    /// "previous image" plane matches the glass afterwards. Before a fast
    /// refresh, clear [`DisplayRam::Bw`] only: clearing both makes the old
    /// and new images equal, and a fast refresh then changes nothing.
    pub async fn clear_to(
        &mut self,
        color: u8,
        ram: DisplayRam,
    ) -> Result<(), Error<SPI::Error, DC::Error>> {
        for &cmd in ram.commands() {
            self.fill_ram(cmd, color).await?;
        }
        Ok(())
    }

    /// Reset the RAM counter, then fill one plane (RAM command `cmd`) with
    /// `color`, one [`FILL_CHUNK`]-byte SPI transaction at a time. The
    /// controller keeps writing RAM across transactions until the next
    /// command.
    async fn fill_ram(&mut self, cmd: u8, color: u8) -> Result<(), Error<SPI::Error, DC::Error>> {
        let len = self.model.frame_len();
        let chunk = [color; FILL_CHUNK];
        self.set_ram_counter(0, 0).await?;
        self.cmd(cmd).await?;
        self.dc.set_high().map_err(Error::Pin)?;
        for _ in 0..len / FILL_CHUNK {
            self.spi.write(&chunk).await.map_err(Error::Spi)?;
        }
        let rem = len % FILL_CHUNK;
        if rem != 0 {
            self.spi.write(&chunk[..rem]).await.map_err(Error::Spi)?;
        }
        Ok(())
    }

    /// Write a packed 1-bpp frame buffer to the 0x24 (new image) RAM plane.
    ///
    /// The buffer must be [`EpdModel::frame_len`] (`byte_width() * height`)
    /// bytes in row-major order, MSB-first per byte (MONO_HLSB in MicroPython
    /// terms); any other length fails with [`Error::BadFrameLength`] before
    /// anything is sent. The RAM address counter is reset to the window
    /// origin first.
    pub async fn send_frame(&mut self, frame: &[u8]) -> Result<(), Error<SPI::Error, DC::Error>> {
        self.send_frame_to(frame, DisplayRam::Bw).await
    }

    /// Write a packed 1-bpp frame buffer to the selected RAM plane(s).
    ///
    /// The RAM address counter is reset to the window origin before each
    /// plane, so every write starts at the top-left whatever came before.
    /// Fails with [`Error::BadFrameLength`], sending nothing, unless the
    /// frame is [`EpdModel::frame_len`] bytes.
    pub async fn send_frame_to(
        &mut self,
        frame: &[u8],
        ram: DisplayRam,
    ) -> Result<(), Error<SPI::Error, DC::Error>> {
        check_frame_len(&self.model, frame)?;
        for &cmd in ram.commands() {
            self.set_ram_counter(0, 0).await?;
            self.cmd(cmd).await?;
            self.data(frame).await?;
        }
        Ok(())
    }

    /// Write the part of `frame` inside `window` to the 0x24 (new image)
    /// RAM plane. Same as
    /// [`send_window_to(frame, window, DisplayRam::Bw)`](Self::send_window_to).
    pub async fn send_window(
        &mut self,
        frame: &[u8],
        window: Rectangle,
    ) -> Result<(), Error<SPI::Error, DC::Error>> {
        self.send_window_to(frame, window, DisplayRam::Bw).await
    }

    /// Write the part of `frame` inside `window` to the selected RAM
    /// plane(s), leaving the rest of the plane as it was.
    ///
    /// `frame` is the full frame [`send_frame`](Self::send_frame) takes
    /// ([`EpdModel::frame_len`] bytes; any other length fails with
    /// [`Error::BadFrameLength`] before anything is sent). `window` is in
    /// the panel's native (portrait) pixel coordinates; for a
    /// [`LandscapeTarget`](crate::epd::LandscapeTarget) rect, map it with
    /// `portrait_rect` first. The window is clipped to the panel, and its
    /// left and right edges are widened outward to whole bytes (8 pixels):
    /// the extra pixels are sent from `frame` as they are. A window with
    /// nothing on the panel sends nothing and returns `Ok(())`.
    ///
    /// The RAM window (0x44/0x45) is set to the window for the write, then
    /// set back to the full panel, as [`init`](Self::init) leaves it. After
    /// an error it may still be the sub-window; `init` resets it.
    ///
    /// To refresh several windows at once, use the low-level calls:
    /// `init()`, `send_window` per window, `display_frame(true)` with
    /// `display_mode = DisplayMode::Fast`, `send_window_to(.., DisplayRam::Red)`
    /// per window (so 0x26 matches the glass again), then `sleep()`. For one
    /// window, [`update_window`](Self::update_window) does all of that.
    pub async fn send_window_to(
        &mut self,
        frame: &[u8],
        window: Rectangle,
        ram: DisplayRam,
    ) -> Result<(), Error<SPI::Error, DC::Error>> {
        check_frame_len(&self.model, frame)?;
        let Some(win) = self.model.clip(window) else {
            return Ok(());
        };
        self.set_ram_window(win.x, win.y, win.w, win.h).await?;
        for &cmd in ram.commands() {
            self.set_ram_counter(win.x, win.y).await?;
            self.cmd(cmd).await?;
            self.write_window_data(frame, win).await?;
        }
        self.set_update_area(0, 0, self.model.width(), self.model.height())
            .await
    }

    /// Send `win`'s bytes from `frame`, row by row, as RAM data after a RAM
    /// command. The rows are gathered into a [`FILL_CHUNK`]-byte buffer and
    /// sent one full buffer per SPI transaction, so a tall, narrow window
    /// doesn't cost one tiny transaction per row.
    async fn write_window_data(
        &mut self,
        frame: &[u8],
        win: PixelWindow,
    ) -> Result<(), Error<SPI::Error, DC::Error>> {
        let stride = self.model.byte_width();
        let (first, last) = win.byte_columns();
        let mut buf = [0u8; FILL_CHUNK];
        let mut len = 0;
        self.dc.set_high().map_err(Error::Pin)?;
        for row in win.y..win.y + win.h {
            let mut src = &frame[row * stride + first..=row * stride + last];
            while !src.is_empty() {
                let n = (FILL_CHUNK - len).min(src.len());
                buf[len..len + n].copy_from_slice(&src[..n]);
                len += n;
                src = &src[n..];
                if len == FILL_CHUNK {
                    self.spi.write(&buf).await.map_err(Error::Spi)?;
                    len = 0;
                }
            }
        }
        if len != 0 {
            self.spi.write(&buf[..len]).await.map_err(Error::Spi)?;
        }
        Ok(())
    }

    /// Refresh the panel from RAM using the waveform `display_mode` selects.
    ///
    /// A fast refresh ([`DisplayMode::Fast`]) drives the difference between
    /// the 0x24 and 0x26 planes and leaves 0x26 untouched: to fast-refresh
    /// again later, write the frame now on the glass to
    /// [`DisplayRam::Red`] once the refresh completes (BUSY low), as
    /// [`update_fast`](Self::update_fast) does.
    ///
    /// Fails with [`Error::MissingLut`], sending nothing, if `display_mode`
    /// is `Custom` and `custom_lut` is `None`; with `wait`, fails with
    /// [`Error::BusyTimeout`] if the refresh doesn't finish in time.
    pub async fn display_frame(&mut self, wait: bool) -> Result<(), Error<SPI::Error, DC::Error>> {
        self.refresh(self.display_mode, wait).await
    }

    /// [`display_frame`](Self::display_frame), with `mode` in place of
    /// `display_mode`.
    async fn refresh(
        &mut self,
        mode: DisplayMode,
        wait: bool,
    ) -> Result<(), Error<SPI::Error, DC::Error>> {
        let seq = match mode {
            DisplayMode::Custom if self.custom_lut.is_none() => return Err(Error::MissingLut),
            DisplayMode::Custom => cmd::UPDATE_SEQ_CUSTOM,
            DisplayMode::Slow => cmd::UPDATE_SEQ_FULL,
            DisplayMode::Fast => cmd::UPDATE_SEQ_FAST,
        };
        self.cmd(cmd::DISPLAY_UPDATE_CONTROL_2).await?;
        self.data_byte(seq).await?;
        self.cmd(cmd::MASTER_ACTIVATION).await?;
        if wait {
            self.wait_until_idle().await?;
        }
        Ok(())
    }

    /// Put the panel into deep sleep (~0 µA) and drive RST low to hold it
    /// there.
    ///
    /// Deep sleep mode 1 retains both RAM planes. Until the next
    /// [`init`](Self::init) (or `update_*` composite, which calls it) the
    /// panel ignores the bus: commands and frame writes sent meanwhile are
    /// lost without an error, and BUSY waits return at once.
    pub async fn sleep(&mut self) -> Result<(), Error<SPI::Error, DC::Error>> {
        self.awake = false;
        self.cmd(cmd::DEEP_SLEEP_MODE).await?;
        self.data_byte(cmd::DEEP_SLEEP_MODE_1).await?;
        self.rst.set_low().map_err(Error::Pin)
    }

    // ------------------------------------------------------------------
    // Convenience composites
    // ------------------------------------------------------------------
    //
    // The composites leave the 0x26 "previous image" plane holding the
    // image now on the glass, so the next `update_fast` has a correct base.
    // They always use their own waveform and ignore (and leave alone)
    // `display_mode` and `custom_lut`. A wrong-length frame fails before the
    // panel is woken; after any other error the panel is left as it is (not
    // put to sleep).

    /// Full-refresh cycle: init → write `frame` to both RAM planes → full
    /// refresh → sleep.
    ///
    /// Do one after power-up, before any [`update_fast`](Self::update_fast):
    /// the "previous image" plane is undefined until something writes it.
    /// A full refresh also clears the ghosting fast refreshes build up, so
    /// do one periodically.
    pub async fn update_slow(&mut self, frame: &[u8]) -> Result<(), Error<SPI::Error, DC::Error>> {
        check_frame_len(&self.model, frame)?;
        self.init_with(DisplayMode::Slow).await?;
        self.send_frame_to(frame, DisplayRam::Both).await?;
        self.refresh(DisplayMode::Slow, true).await?;
        self.sleep().await
    }

    /// Fast-refresh cycle: init → write `frame` to 0x24 → fast refresh →
    /// write `frame` to 0x26 → sleep.
    ///
    /// The fast refresh draws the difference from the "previous image"
    /// plane, which the last [`update_slow`](Self::update_slow) /
    /// `update_fast` left holding the image on the glass. Start with an
    /// `update_slow` after power-up, and repeat one periodically to clear
    /// ghosting.
    pub async fn update_fast(&mut self, frame: &[u8]) -> Result<(), Error<SPI::Error, DC::Error>> {
        check_frame_len(&self.model, frame)?;
        self.init_with(DisplayMode::Fast).await?;
        self.send_frame_to(frame, DisplayRam::Bw).await?;
        self.refresh(DisplayMode::Fast, true).await?;
        self.send_frame_to(frame, DisplayRam::Red).await?;
        self.sleep().await
    }

    /// Fast-refresh cycle for one window: init → write the part of `frame`
    /// inside `window` to 0x24 → fast refresh → write the same window to
    /// 0x26 → sleep.
    ///
    /// `frame` and `window` are as for
    /// [`send_window_to`](Self::send_window_to): the full frame, and a
    /// window in panel pixels, clipped to the panel and widened to whole
    /// bytes. A window with nothing on the panel does nothing (the panel
    /// isn't woken) and returns `Ok(())`.
    ///
    /// Everything that changed in `frame` since the last update must be
    /// inside `window`. Changes outside it aren't sent: both planes keep the
    /// old pixels there, so the panel stays consistent, and the next
    /// [`update_fast`](Self::update_fast) / [`update_slow`](Self::update_slow)
    /// shows them.
    ///
    /// The refresh is a whole-panel fast refresh (the controller has no
    /// windowed refresh), so it takes as long as `update_fast`'s; the saving
    /// is bus traffic, two window-sized writes instead of two full frames.
    /// As with `update_fast`, start with an `update_slow` after power-up,
    /// and repeat one periodically to clear ghosting.
    pub async fn update_window(
        &mut self,
        frame: &[u8],
        window: Rectangle,
    ) -> Result<(), Error<SPI::Error, DC::Error>> {
        check_frame_len(&self.model, frame)?;
        if self.model.clip(window).is_none() {
            return Ok(());
        }
        self.init_with(DisplayMode::Fast).await?;
        self.send_window_to(frame, window, DisplayRam::Bw).await?;
        self.refresh(DisplayMode::Fast, true).await?;
        self.send_window_to(frame, window, DisplayRam::Red).await?;
        self.sleep().await
    }
}
