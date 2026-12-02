//! Command-sequence tests: drive `Epd` and `EpdAsync` against recording mocks
//! and assert the exact command/data stream each operation sends the panel,
//! and the errors each returns when a mock fails or BUSY never drops.
//!
//! Every test runs the same expectations against both drivers (the async one
//! through a trivial executor), so the two cannot drift apart unnoticed.

extern crate std;

mod mock;

use std::boxed::Box;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::vec;
use std::vec::Vec;

use crate::epd::{
    BUSY_POLL_MS, BUSY_SETTLE_MS, BUSY_TIMEOUT_DEFAULT_MS, BorderMode, DisplayMode, DisplayRam,
    DriverState, EPD27, EPD29, EPD154, EPD213, EPD266, Epd, EpdModel, Error, FILL_CHUNK,
};
use embedded_graphics::prelude::{Point, Size};
use embedded_graphics::primitives::Rectangle;
use mock::{Event, Fault, Line, Log, MockBusy, MockDelay, MockError, MockOutput, MockSpi, Op};

// ---------------------------------------------------------------------------
// Harness: one interface over both drivers
// ---------------------------------------------------------------------------

/// The drivers' error type over the mocks.
type DrvError = Error<MockError, MockError>;

/// A driver call's result.
type R<T = ()> = Result<T, DrvError>;

/// Driver settings applied right after construction.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Config {
    display_mode: DisplayMode,
    custom_lut: Option<&'static [u8; 159]>,
    border_mode: BorderMode,
    vcom_sense_duration_secs: u8,
    busy_timeout_ms: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            display_mode: DisplayMode::Slow,
            custom_lut: None,
            border_mode: BorderMode::HiZ,
            vcom_sense_duration_secs: 10,
            busy_timeout_ms: BUSY_TIMEOUT_DEFAULT_MS,
        }
    }
}

/// Copy a [`Config`] onto either driver (both have the same public fields).
macro_rules! apply_config {
    ($epd:expr, $cfg:expr) => {{
        $epd.display_mode = $cfg.display_mode;
        $epd.custom_lut = $cfg.custom_lut;
        $epd.border_mode = $cfg.border_mode;
        $epd.vcom_sense_duration_secs = $cfg.vcom_sense_duration_secs;
        $epd.busy_timeout_ms = $cfg.busy_timeout_ms;
    }};
}

/// Shared BUSY script handle.
type Script = Rc<RefCell<VecDeque<bool>>>;

/// The test's handles onto one driver's mocks.
struct Handles {
    log: Log,
    script: Script,
    /// While set, BUSY reads high and never drops.
    stuck: Rc<Cell<bool>>,
    fault: Fault,
    /// Total time the driver has delayed for, in nanoseconds.
    delay_ns: Rc<Cell<u64>>,
}

impl Handles {
    /// Hold BUSY high from now on.
    fn stick_busy(&self) {
        self.stuck.set(true);
    }

    /// Total delay since the last call, in whole milliseconds, then reset it.
    fn take_delay_ms(&self) -> u64 {
        self.delay_ns.take() / 1_000_000
    }
}

/// The peripherals a driver is built from and [`Owned::release`] returns.
type Parts = (MockSpi, MockOutput, MockOutput, MockBusy, MockDelay);

/// Fresh mocks for one driver, all logging to one [`Log`], and the test's
/// handles onto them.
fn mocks() -> (Handles, Parts) {
    let h = Handles {
        log: Log::default(),
        script: Script::default(),
        stuck: Rc::default(),
        fault: Fault::default(),
        delay_ns: Rc::default(),
    };
    let out = |line| MockOutput {
        line,
        log: h.log.clone(),
        fault: h.fault.clone(),
    };
    let parts = (
        MockSpi {
            log: h.log.clone(),
            fault: h.fault.clone(),
        },
        out(Line::Dc),
        out(Line::Rst),
        MockBusy {
            script: h.script.clone(),
            stuck: h.stuck.clone(),
            log: h.log.clone(),
            fault: h.fault.clone(),
        },
        MockDelay(h.delay_ns.clone()),
    );
    (h, parts)
}

/// A driver wired to mocks. Each operation has a `try_` form returning the
/// driver's result and a plain form that unwraps it.
trait Harness {
    fn name(&self) -> &'static str;
    fn handles(&self) -> &Handles;
    /// The driver's current `display_mode` field.
    fn display_mode(&self) -> DisplayMode;

    fn try_reset(&mut self) -> R;
    fn try_init(&mut self) -> R;
    fn try_wait_until_idle(&mut self) -> R;
    fn try_is_busy(&mut self) -> R<bool>;
    fn try_send_lut(&mut self) -> R;
    fn try_send_border_mode(&mut self) -> R;
    fn try_sense_vcom(&mut self, wait: bool) -> R;
    fn try_clear(&mut self, color: u8) -> R;
    fn try_clear_to(&mut self, color: u8, ram: DisplayRam) -> R;
    fn try_send_frame(&mut self, frame: &[u8]) -> R;
    fn try_send_frame_to(&mut self, frame: &[u8], ram: DisplayRam) -> R;
    fn try_display_frame(&mut self, wait: bool) -> R;
    fn try_sleep(&mut self) -> R;
    fn try_update_slow(&mut self, frame: &[u8]) -> R;
    fn try_update_fast(&mut self, frame: &[u8]) -> R;
    fn try_send_window(&mut self, frame: &[u8], window: Rectangle) -> R;
    fn try_send_window_to(&mut self, frame: &[u8], window: Rectangle, ram: DisplayRam) -> R;
    fn try_update_window(&mut self, frame: &[u8], window: Rectangle) -> R;

    fn log(&self) -> &Log {
        &self.handles().log
    }
    /// Queue BUSY levels for the driver's next reads/waits.
    fn script_busy(&self, levels: &[bool]) {
        self.handles().script.borrow_mut().extend(levels);
    }
    fn busy_script_len(&self) -> usize {
        self.handles().script.borrow().len()
    }
    /// Unwrap a driver result, naming the driver on failure.
    fn ok(&self, r: R) {
        if let Err(e) = r {
            panic!("{} driver: {e:?}", self.name());
        }
    }

    fn reset(&mut self) {
        let r = self.try_reset();
        self.ok(r)
    }
    fn init(&mut self) {
        let r = self.try_init();
        self.ok(r)
    }
    fn wait_until_idle(&mut self) {
        let r = self.try_wait_until_idle();
        self.ok(r)
    }
    fn send_lut(&mut self) {
        let r = self.try_send_lut();
        self.ok(r)
    }
    fn send_border_mode(&mut self) {
        let r = self.try_send_border_mode();
        self.ok(r)
    }
    fn sense_vcom(&mut self, wait: bool) {
        let r = self.try_sense_vcom(wait);
        self.ok(r)
    }
    fn clear(&mut self, color: u8) {
        let r = self.try_clear(color);
        self.ok(r)
    }
    fn clear_to(&mut self, color: u8, ram: DisplayRam) {
        let r = self.try_clear_to(color, ram);
        self.ok(r)
    }
    fn send_frame(&mut self, frame: &[u8]) {
        let r = self.try_send_frame(frame);
        self.ok(r)
    }
    fn send_frame_to(&mut self, frame: &[u8], ram: DisplayRam) {
        let r = self.try_send_frame_to(frame, ram);
        self.ok(r)
    }
    fn display_frame(&mut self, wait: bool) {
        let r = self.try_display_frame(wait);
        self.ok(r)
    }
    fn sleep(&mut self) {
        let r = self.try_sleep();
        self.ok(r)
    }
    fn update_slow(&mut self, frame: &[u8]) {
        let r = self.try_update_slow(frame);
        self.ok(r)
    }
    fn update_fast(&mut self, frame: &[u8]) {
        let r = self.try_update_fast(frame);
        self.ok(r)
    }
    fn send_window(&mut self, frame: &[u8], window: Rectangle) {
        let r = self.try_send_window(frame, window);
        self.ok(r)
    }
    fn send_window_to(&mut self, frame: &[u8], window: Rectangle, ram: DisplayRam) {
        let r = self.try_send_window_to(frame, window, ram);
        self.ok(r)
    }
    fn update_window(&mut self, frame: &[u8], window: Rectangle) {
        let r = self.try_update_window(frame, window);
        self.ok(r)
    }
}

/// A driver built and consumed by value: how [`Driver`] builds and
/// configures its driver, and for the tests [`Harness`] can't express
/// because `release` takes `self`.
trait Owned: Sized + core::fmt::Debug {
    const NAME: &'static str;
    fn build(model: EpdModel, parts: Parts) -> Self;
    fn release(self) -> Parts;
    fn busy_pin(&mut self) -> &mut MockBusy;
    fn configure(&mut self, cfg: Config);
    fn config(&self) -> Config;
    fn init(&mut self);
    fn wait_until_idle(&mut self);
    fn save_state(&self) -> DriverState;
    fn load_state(&mut self, state: DriverState);
}

/// Implement [`Owned`] for a driver type; `$run` turns a driver call's
/// result into its value (`block_on` for the async driver).
macro_rules! impl_owned {
    ($ty:ty, $name:literal, $new:path, |$f:ident| $run:expr) => {
        impl Owned for $ty {
            const NAME: &'static str = $name;
            fn build(model: EpdModel, (spi, dc, rst, busy, d): Parts) -> Self {
                $new(model, spi, dc, rst, busy, d)
            }
            fn release(self) -> Parts {
                <$ty>::release(self)
            }
            fn busy_pin(&mut self) -> &mut MockBusy {
                <$ty>::busy_pin(self)
            }
            fn configure(&mut self, cfg: Config) {
                apply_config!(self, cfg);
            }
            fn config(&self) -> Config {
                Config {
                    display_mode: self.display_mode,
                    custom_lut: self.custom_lut,
                    border_mode: self.border_mode,
                    vcom_sense_duration_secs: self.vcom_sense_duration_secs,
                    busy_timeout_ms: self.busy_timeout_ms,
                }
            }
            fn init(&mut self) {
                let $f = <$ty>::init(self);
                $run.unwrap()
            }
            fn wait_until_idle(&mut self) {
                let $f = <$ty>::wait_until_idle(self);
                $run.unwrap()
            }
            fn save_state(&self) -> DriverState {
                <$ty>::save_state(self)
            }
            fn load_state(&mut self, state: DriverState) {
                <$ty>::load_state(self, state)
            }
        }
    };
}

type BlockingEpd = Epd<MockSpi, MockOutput, MockOutput, MockBusy, MockDelay>;
impl_owned!(BlockingEpd, "blocking", Epd::new, |f| f);

#[cfg(feature = "async")]
type AsyncEpd = crate::epd_async::EpdAsync<MockSpi, MockOutput, MockOutput, MockBusy, MockDelay>;
#[cfg(feature = "async")]
impl_owned!(AsyncEpd, "async", crate::epd_async::EpdAsync::new, |f| {
    mock::block_on(f)
});

/// A driver under test and the handles onto its mocks.
struct Driver<E> {
    epd: E,
    h: Handles,
}

impl<E: Owned> Driver<E> {
    fn new(model: EpdModel, cfg: Config) -> Self {
        let (h, parts) = mocks();
        let mut epd = E::build(model, parts);
        epd.configure(cfg);
        Self { epd, h }
    }
}

/// Implement [`Harness`] for `Driver<$ty>`; `$run` turns a driver call's
/// future (or result) into its result.
macro_rules! impl_harness {
    ($ty:ty, $name:literal, |$f:ident| $run:expr) => {
        impl Harness for Driver<$ty> {
            fn name(&self) -> &'static str {
                $name
            }
            fn handles(&self) -> &Handles {
                &self.h
            }
            fn display_mode(&self) -> DisplayMode {
                self.epd.display_mode
            }
            fn try_reset(&mut self) -> R {
                let $f = self.epd.reset();
                $run
            }
            fn try_init(&mut self) -> R {
                let $f = self.epd.init();
                $run
            }
            fn try_wait_until_idle(&mut self) -> R {
                let $f = self.epd.wait_until_idle();
                $run
            }
            fn try_is_busy(&mut self) -> R<bool> {
                // Not async on either driver.
                self.epd.is_busy()
            }
            fn try_send_lut(&mut self) -> R {
                let $f = self.epd.send_lut();
                $run
            }
            fn try_send_border_mode(&mut self) -> R {
                let $f = self.epd.send_border_mode();
                $run
            }
            fn try_sense_vcom(&mut self, wait: bool) -> R {
                let $f = self.epd.sense_vcom(wait);
                $run
            }
            fn try_clear(&mut self, color: u8) -> R {
                let $f = self.epd.clear(color);
                $run
            }
            fn try_clear_to(&mut self, color: u8, ram: DisplayRam) -> R {
                let $f = self.epd.clear_to(color, ram);
                $run
            }
            fn try_send_frame(&mut self, frame: &[u8]) -> R {
                let $f = self.epd.send_frame(frame);
                $run
            }
            fn try_send_frame_to(&mut self, frame: &[u8], ram: DisplayRam) -> R {
                let $f = self.epd.send_frame_to(frame, ram);
                $run
            }
            fn try_display_frame(&mut self, wait: bool) -> R {
                let $f = self.epd.display_frame(wait);
                $run
            }
            fn try_sleep(&mut self) -> R {
                let $f = self.epd.sleep();
                $run
            }
            fn try_update_slow(&mut self, frame: &[u8]) -> R {
                let $f = self.epd.update_slow(frame);
                $run
            }
            fn try_update_fast(&mut self, frame: &[u8]) -> R {
                let $f = self.epd.update_fast(frame);
                $run
            }
            fn try_send_window(&mut self, frame: &[u8], window: Rectangle) -> R {
                let $f = self.epd.send_window(frame, window);
                $run
            }
            fn try_send_window_to(
                &mut self,
                frame: &[u8],
                window: Rectangle,
                ram: DisplayRam,
            ) -> R {
                let $f = self.epd.send_window_to(frame, window, ram);
                $run
            }
            fn try_update_window(&mut self, frame: &[u8], window: Rectangle) -> R {
                let $f = self.epd.update_window(frame, window);
                $run
            }
        }
    };
}

impl_harness!(BlockingEpd, "blocking", |f| f);
#[cfg(feature = "async")]
impl_harness!(AsyncEpd, "async", |f| mock::block_on(f));

/// Every driver variant this build has, freshly constructed for `model`.
fn drivers(model: EpdModel, cfg: Config) -> Vec<Box<dyn Harness>> {
    #[allow(unused_mut)] // only pushed to with the async feature
    let mut v: Vec<Box<dyn Harness>> = vec![Box::new(Driver::<BlockingEpd>::new(model, cfg))];
    #[cfg(feature = "async")]
    v.push(Box::new(Driver::<AsyncEpd>::new(model, cfg)));
    v
}

/// [`drivers`], each already `init()`ed with its log and delay total cleared.
fn initialized(model: EpdModel, cfg: Config) -> Vec<Box<dyn Harness>> {
    let mut v = drivers(model, cfg);
    for d in &mut v {
        d.init();
        d.log().take_events();
        d.handles().take_delay_ms();
    }
    v
}

/// Assert the decoded stream logged since the last check.
fn assert_ops(d: &dyn Harness, expected: &Expect, what: &str) {
    assert_eq!(
        d.log().take_ops(),
        expected.0,
        "{} driver: {what}",
        d.name()
    );
}

// ---------------------------------------------------------------------------
// Expected streams
// ---------------------------------------------------------------------------

/// Builder for an expected [`Op`] stream.
#[derive(Clone, Default)]
struct Expect(Vec<Op>);

/// Start an empty expected stream.
fn seq() -> Expect {
    Expect::default()
}

impl Expect {
    fn cmd(mut self, c: u8) -> Self {
        self.0.push(Op::Cmd(c));
        self
    }
    fn cmd_data(mut self, c: u8, data: &[u8]) -> Self {
        self.0.push(Op::Cmd(c));
        self.0.push(Op::Data(data.to_vec()));
        self
    }
    fn rst(mut self, level: bool) -> Self {
        self.0.push(Op::Rst(level));
        self
    }
    fn wait(mut self) -> Self {
        self.0.push(Op::WaitIdle);
        self
    }
    fn then(mut self, other: Expect) -> Self {
        self.0.extend(other.0);
        self
    }
}

/// The per-panel bytes `init()` sends, written out literally (not computed
/// from the model) so a geometry change shows up as a test diff.
struct Panel {
    model: EpdModel,
    /// Data after 0x01 (Driver Output Control): MUX lo, MUX hi, gate scan.
    driver_output: [u8; 3],
    /// Data after 0x44 (RAM X window): start, end byte address.
    x_window: [u8; 2],
    /// Last gate line, little-endian (end of the 0x45 Y window).
    y_end: [u8; 2],
    /// Data after 0x21 (Display Update Control 1).
    update_control_1: &'static [u8],
}

/// A panel with an X offset whose width isn't a whole number of bytes.
const SHIFTED: EpdModel = EPD213.with_x_offset(1);

/// Current `init()` geometry for every shipped panel, plus [`SHIFTED`].
///
/// A change to a shipped panel's row is a change in what the panel receives.
const PANELS: [Panel; 6] = [
    Panel {
        model: EPD154,
        driver_output: [0xC7, 0x00, 0x00],
        x_window: [0, 24],
        y_end: [0xC7, 0x00],
        update_control_1: &[0x00],
    },
    Panel {
        model: EPD213,
        driver_output: [0xF9, 0x00, 0x00],
        x_window: [0, 15],
        y_end: [0xF9, 0x00],
        update_control_1: &[0x00, 0x80],
    },
    Panel {
        model: SHIFTED,
        driver_output: [0xF9, 0x00, 0x00],
        x_window: [1, 16],
        y_end: [0xF9, 0x00],
        update_control_1: &[0x00, 0x80],
    },
    Panel {
        model: EPD266,
        driver_output: [0x27, 0x01, 0x00],
        x_window: [0, 18],
        y_end: [0x27, 0x01],
        update_control_1: &[0x00, 0x80],
    },
    Panel {
        model: EPD27,
        driver_output: [0x07, 0x01, 0x00],
        x_window: [0, 21],
        y_end: [0x07, 0x01],
        update_control_1: &[0x00, 0x00],
    },
    Panel {
        model: EPD29,
        driver_output: [0x27, 0x01, 0x00],
        x_window: [1, 16],
        y_end: [0x27, 0x01],
        update_control_1: &[0x00, 0x80],
    },
];

/// Look up a panel's expected geometry.
fn panel(model: EpdModel) -> &'static Panel {
    PANELS
        .iter()
        .find(|p| p.model == model)
        .expect("model missing from PANELS")
}

/// A 159-byte LUT whose byte `i` is `i`, so each register's slice is
/// recognizable in the stream.
static TEST_LUT: [u8; 159] = {
    let mut lut = [0u8; 159];
    let mut i = 0;
    while i < 159 {
        lut[i] = i as u8;
        i += 1;
    }
    lut
};

/// What `send_lut()` sends for [`TEST_LUT`].
fn lut_seq() -> Expect {
    seq()
        .cmd_data(0x32, &TEST_LUT[..153])
        .cmd_data(0x3F, &[153])
        .cmd_data(0x03, &[154])
        .cmd_data(0x04, &[155, 156, 157])
        .cmd_data(0x2C, &[158])
}

/// What `init()` sends: hardware reset, software reset, then configuration.
/// `lut` is the LUT upload expected before the final wait, if any.
fn init_seq(model: EpdModel, border: u8, lut: Option<Expect>) -> Expect {
    panel_init_seq(panel(model), border, lut)
}

/// [`init_seq`] for the bytes in `p`, which needn't be one of [`PANELS`].
fn panel_init_seq(p: &Panel, border: u8, lut: Option<Expect>) -> Expect {
    seq()
        .rst(true)
        .rst(false)
        .rst(true)
        .wait()
        .cmd(0x12)
        .wait()
        .cmd_data(0x01, &p.driver_output)
        .cmd_data(0x18, &[0x80])
        .cmd_data(0x11, &[0x03])
        .cmd_data(0x44, &p.x_window)
        .cmd_data(0x45, &[0x00, 0x00, p.y_end[0], p.y_end[1]])
        .cmd_data(0x4E, &[p.x_window[0]])
        .cmd_data(0x4F, &[0x00, 0x00])
        .cmd_data(0x21, p.update_control_1)
        .cmd_data(0x3C, &[border])
        .then(lut.unwrap_or_default())
        .wait()
}

/// `init()` with the default border (HiZ, 0xC0).
fn default_init_seq(model: EpdModel) -> Expect {
    init_seq(model, 0xC0, None)
}

/// What a RAM address counter reset (0x4E/0x4F to the window origin) sends.
fn counter_seq(model: EpdModel) -> Expect {
    seq()
        .cmd_data(0x4E, &[panel(model).x_window[0]])
        .cmd_data(0x4F, &[0x00, 0x00])
}

/// What a full-plane write of `data` to RAM command `ram_cmd` sends: a
/// counter reset, then the command and its data.
fn plane_seq(model: EpdModel, ram_cmd: u8, data: &[u8]) -> Expect {
    counter_seq(model).cmd_data(ram_cmd, data)
}

/// What `display_frame()` sends for Display Update Control 2 byte `mode`.
fn display_seq(mode: u8, wait: bool) -> Expect {
    let s = seq().cmd_data(0x22, &[mode]).cmd(0x20);
    if wait { s.wait() } else { s }
}

/// What `sleep()` sends: deep sleep mode 1, then RST held low.
fn sleep_seq() -> Expect {
    seq().cmd_data(0x10, &[0x01]).rst(false)
}

/// A full-size frame for `model` with a recognizable byte pattern.
fn test_frame(model: EpdModel) -> Vec<u8> {
    (0..model.frame_len()).map(|i| (i % 251) as u8).collect()
}

/// A rectangle at `(x, y)`, `w` × `h` pixels.
fn rect(x: i32, y: i32, w: u32, h: u32) -> Rectangle {
    Rectangle::new(Point::new(x, y), Size::new(w, h))
}

/// The bytes of `frame` in byte columns `cols` (inclusive, no `x_offset`)
/// of rows `rows`, row after row.
fn window_bytes(
    model: EpdModel,
    frame: &[u8],
    cols: (usize, usize),
    rows: core::ops::Range<usize>,
) -> Vec<u8> {
    let bw = model.byte_width();
    rows.flat_map(|r| frame[r * bw + cols.0..=r * bw + cols.1].iter().copied())
        .collect()
}

/// What restoring the full-panel RAM window sends: 0x44/0x45 and the counter
/// exactly as `init()` sends them.
fn full_window_seq(model: EpdModel) -> Expect {
    let p = panel(model);
    seq()
        .cmd_data(0x44, &p.x_window)
        .cmd_data(0x45, &[0x00, 0x00, p.y_end[0], p.y_end[1]])
        .then(counter_seq(model))
}

/// What `send_window_to` sends for one window: 0x44 data `x`, 0x45 data `y`,
/// then for each RAM command in `planes` the counter (0x4E `x[0]`, 0x4F the
/// first two bytes of `y`), the command and `data`, then the full-window
/// restore.
fn window_seq(model: EpdModel, x: [u8; 2], y: [u8; 4], planes: &[u8], data: &[u8]) -> Expect {
    let mut s = seq().cmd_data(0x44, &x).cmd_data(0x45, &y);
    for &ram in planes {
        s = s
            .cmd_data(0x4E, &[x[0]])
            .cmd_data(0x4F, &y[..2])
            .cmd_data(ram, data);
    }
    s.then(full_window_seq(model))
}

// ---------------------------------------------------------------------------
// reset / init / set_update_area
// ---------------------------------------------------------------------------

#[test]
fn reset_pulses_rst_low() {
    for mut d in drivers(EPD213, Config::default()) {
        d.reset();
        assert_ops(&*d, &seq().rst(true).rst(false).rst(true), "reset");
    }
}

#[test]
fn init_sends_panel_geometry_for_every_model() {
    for p in &PANELS {
        for mut d in drivers(p.model, Config::default()) {
            d.init();
            assert_ops(&*d, &default_init_seq(p.model), "init");
        }
    }
}

#[test]
fn init_in_custom_mode_uploads_the_lut() {
    let cfg = Config {
        display_mode: DisplayMode::Custom,
        custom_lut: Some(&TEST_LUT),
        ..Config::default()
    };
    for model in [EPD213, EPD29] {
        for mut d in drivers(model, cfg) {
            d.init();
            assert_ops(&*d, &init_seq(model, 0xC0, Some(lut_seq())), "init");
        }
    }
}

#[test]
fn init_outside_custom_mode_ignores_the_lut() {
    for mode in [DisplayMode::Slow, DisplayMode::Fast] {
        let cfg = Config {
            display_mode: mode,
            custom_lut: Some(&TEST_LUT),
            ..Config::default()
        };
        for mut d in drivers(EPD213, cfg) {
            d.init();
            assert_ops(&*d, &default_init_seq(EPD213), "init");
        }
    }
}

#[test]
fn init_sends_configured_border_mode() {
    let cfg = Config {
        border_mode: BorderMode::Vcom,
        ..Config::default()
    };
    for model in [EPD213, SHIFTED] {
        for mut d in drivers(model, cfg) {
            d.init();
            assert_ops(&*d, &init_seq(model, 0x80, None), "init");
        }
    }
}

// ---------------------------------------------------------------------------
// Standalone register writes
// ---------------------------------------------------------------------------

#[test]
fn send_border_mode_standalone() {
    let cfg = Config {
        border_mode: BorderMode::GsTransition {
            lut: 1,
            vcom_at_red: false,
        },
        ..Config::default()
    };
    for mut d in drivers(EPD213, cfg) {
        d.send_border_mode();
        assert_ops(&*d, &seq().cmd_data(0x3C, &[0x05]), "send_border_mode");
    }
}

#[test]
fn send_lut_standalone() {
    let cfg = Config {
        custom_lut: Some(&TEST_LUT),
        ..Config::default()
    };
    for mut d in drivers(EPD213, cfg) {
        d.send_lut();
        assert_ops(&*d, &lut_seq(), "send_lut");
    }
}

#[test]
fn sense_vcom_sends_control_duration_then_sense() {
    let cfg = Config {
        vcom_sense_duration_secs: 4,
        ..Config::default()
    };
    let cmds = seq()
        .cmd_data(0x2B, &[0x04, 0x63])
        .cmd_data(0x29, &[0x43])
        .cmd(0x28);
    for mut d in initialized(EPD213, cfg) {
        d.sense_vcom(true);
        assert_ops(&*d, &cmds.clone().wait(), "sense_vcom(true)");
        d.sense_vcom(false);
        assert_ops(&*d, &cmds, "sense_vcom(false)");
    }
}

// ---------------------------------------------------------------------------
// display_frame
// ---------------------------------------------------------------------------

#[test]
fn display_frame_update_control_byte_per_mode() {
    let cases = [
        (DisplayMode::Slow, None, 0xF7),
        (DisplayMode::Slow, Some(&TEST_LUT), 0xF7),
        (DisplayMode::Fast, None, 0xFF),
        (DisplayMode::Fast, Some(&TEST_LUT), 0xFF),
        (DisplayMode::Custom, Some(&TEST_LUT), 0xCF),
    ];
    for (mode, lut, byte) in cases {
        let cfg = Config {
            display_mode: mode,
            custom_lut: lut,
            ..Config::default()
        };
        for mut d in initialized(EPD213, cfg) {
            let what = std::format!("{mode:?}, lut {}", lut.is_some());
            d.display_frame(true);
            assert_ops(&*d, &display_seq(byte, true), &what);
            d.display_frame(false);
            assert_ops(&*d, &display_seq(byte, false), &what);
        }
    }
}

#[test]
fn busy_waits_are_skipped_while_asleep() {
    // Before the first init and after sleep the driver treats BUSY as idle
    // without reading it.
    for mut d in drivers(EPD213, Config::default()) {
        d.display_frame(true);
        assert_ops(&*d, &display_seq(0xF7, false), "before init");
        d.init();
        d.sleep();
        d.log().take_events();
        d.display_frame(true);
        assert_ops(&*d, &display_seq(0xF7, false), "after sleep");
    }
}

#[test]
fn wait_until_idle_waits_out_a_busy_period() {
    for mut d in initialized(EPD213, Config::default()) {
        d.script_busy(&[true, true, true, false, true]);
        d.wait_until_idle();
        assert_eq!(
            d.busy_script_len(),
            1,
            "{} stopped at the first low",
            d.name()
        );
        let events = d.log().take_events();
        assert_eq!(mock::decode(&events), [Op::WaitIdle], "{}", d.name());
        // The blocking driver sleeps once per high read; the async one's
        // timeout delay loses the race and is never polled.
        let polls = if d.name() == "blocking" { 3 } else { 0 };
        assert_eq!(
            d.handles().take_delay_ms(),
            u64::from(BUSY_SETTLE_MS + polls * BUSY_POLL_MS),
            "{} driver: delay",
            d.name()
        );
        if d.name() == "blocking" {
            let reads = [true, true, true, false].map(Event::BusyRead);
            assert_eq!(events, reads, "blocking polls once per level");
        }
    }
}

// ---------------------------------------------------------------------------
// RAM writes
// ---------------------------------------------------------------------------

#[test]
fn send_frame_writes_the_bw_plane() {
    for model in [EPD213, SHIFTED, EPD266] {
        let frame = test_frame(model);
        for mut d in drivers(model, Config::default()) {
            let bw = plane_seq(model, 0x24, &frame);
            let red = plane_seq(model, 0x26, &frame);
            d.send_frame(&frame);
            assert_ops(&*d, &bw, "send_frame");
            d.send_frame_to(&frame, DisplayRam::Bw);
            assert_ops(&*d, &bw, "send_frame_to(Bw)");
            d.send_frame_to(&frame, DisplayRam::Red);
            assert_ops(&*d, &red, "send_frame_to(Red)");
            d.send_frame_to(&frame, DisplayRam::Both);
            assert_ops(&*d, &bw.clone().then(red), "send_frame_to(Both)");
        }
    }
}

#[test]
fn clear_fills_the_selected_planes_in_chunks() {
    // EPD213 is 4000 bytes (62 full chunks + a remainder); EPD266 is 5624.
    for (model, len) in [(EPD213, 16 * 250), (EPD266, 19 * 296)] {
        let fill = vec![0xFF; len];
        let bw = plane_seq(model, 0x24, &fill);
        let red = plane_seq(model, 0x26, &fill);
        let cases = [
            (None, bw.clone(), 1),
            (Some(DisplayRam::Bw), bw.clone(), 1),
            (Some(DisplayRam::Red), red.clone(), 1),
            (Some(DisplayRam::Both), bw.clone().then(red.clone()), 2),
        ];
        for (ram, expected, planes) in cases {
            let what = std::format!("clear_to({ram:?})");
            for mut d in drivers(model, Config::default()) {
                match ram {
                    None => d.clear(0xFF),
                    Some(ram) => d.clear_to(0xFF, ram),
                }
                let events = d.log().take_events();
                assert_eq!(
                    mock::decode(&events),
                    expected.0,
                    "{} driver: {what}",
                    d.name()
                );
                // Each plane: 0x4E + byte, 0x4F + two bytes, the RAM command,
                // then the fill in FILL_CHUNK-byte writes.
                let writes = events
                    .iter()
                    .filter(|e| matches!(e, Event::Write(_)))
                    .count();
                let per_plane = 2 + 3 + 1 + len.div_ceil(FILL_CHUNK);
                assert_eq!(
                    writes,
                    planes * per_plane,
                    "{} driver: {what} SPI writes",
                    d.name()
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Window writes
// ---------------------------------------------------------------------------

#[test]
fn send_window_writes_an_unaligned_window_widened_to_whole_bytes() {
    // Columns 10..30 touch bytes 1..=3; rows 20..=22. test_frame byte i is
    // i % 251 and EPD213 rows are 16 bytes: row 20 byte 1 is 321 % 251 = 70.
    let frame = test_frame(EPD213);
    let data = [70, 71, 72, 86, 87, 88, 102, 103, 104];
    let expected = seq()
        .cmd_data(0x44, &[0x01, 0x03])
        .cmd_data(0x45, &[0x14, 0x00, 0x16, 0x00])
        .cmd_data(0x4E, &[0x01])
        .cmd_data(0x4F, &[0x14, 0x00])
        .cmd_data(0x24, &data)
        .cmd_data(0x44, &[0x00, 0x0F])
        .cmd_data(0x45, &[0x00, 0x00, 0xF9, 0x00])
        .cmd_data(0x4E, &[0x00])
        .cmd_data(0x4F, &[0x00, 0x00]);
    for mut d in drivers(EPD213, Config::default()) {
        d.send_window(&frame, rect(10, 20, 20, 3));
        assert_ops(&*d, &expected, "send_window");
        d.send_window_to(&frame, rect(10, 20, 20, 3), DisplayRam::Bw);
        assert_ops(&*d, &expected, "send_window_to(Bw)");
    }
}

#[test]
fn send_window_shifts_the_window_by_the_panel_x_offset() {
    let frame = test_frame(SHIFTED);
    let data = window_bytes(SHIFTED, &frame, (1, 3), 20..23);
    let expected = seq()
        .cmd_data(0x44, &[0x02, 0x04])
        .cmd_data(0x45, &[0x14, 0x00, 0x16, 0x00])
        .cmd_data(0x4E, &[0x02])
        .cmd_data(0x4F, &[0x14, 0x00])
        .cmd_data(0x24, &data)
        .cmd_data(0x44, &[0x01, 0x10])
        .cmd_data(0x45, &[0x00, 0x00, 0xF9, 0x00])
        .cmd_data(0x4E, &[0x01])
        .cmd_data(0x4F, &[0x00, 0x00]);
    for mut d in drivers(SHIFTED, Config::default()) {
        d.send_window(&frame, rect(10, 20, 20, 3));
        assert_ops(&*d, &expected, "send_window");
    }
}

#[test]
fn send_window_sends_the_high_bytes_of_rows_past_255() {
    // EPD29 (x_offset 1): column byte 2, rows 250..=269 (0xFA..=0x10D).
    let frame = test_frame(EPD29);
    let data = window_bytes(EPD29, &frame, (2, 2), 250..270);
    let expected = window_seq(
        EPD29,
        [0x03, 0x03],
        [0xFA, 0x00, 0x0D, 0x01],
        &[0x24],
        &data,
    );
    for mut d in drivers(EPD29, Config::default()) {
        d.send_window(&frame, rect(16, 250, 8, 20));
        assert_ops(&*d, &expected, "send_window");
    }
}

#[test]
fn send_window_to_sets_the_window_once_and_the_counter_per_plane() {
    let frame = test_frame(EPD213);
    let data = window_bytes(EPD213, &frame, (1, 3), 20..23);
    let window = rect(10, 20, 20, 3);
    let (x, y) = ([0x01, 0x03], [0x14, 0x00, 0x16, 0x00]);
    let cases = [
        (DisplayRam::Red, window_seq(EPD213, x, y, &[0x26], &data)),
        (
            DisplayRam::Both,
            window_seq(EPD213, x, y, &[0x24, 0x26], &data),
        ),
    ];
    for (ram, expected) in cases {
        for mut d in drivers(EPD213, Config::default()) {
            d.send_window_to(&frame, window, ram);
            assert_ops(&*d, &expected, &std::format!("send_window_to({ram:?})"));
        }
    }
}

#[test]
fn send_window_sends_the_window_in_chunks() {
    // EPD29 columns 0..16 (bytes 0..=1) on every row: a tall, narrow
    // window of 2 × 296 = 592 bytes, sent in ceil(592 / 64) = 10 writes.
    let frame = test_frame(EPD29);
    let data = window_bytes(EPD29, &frame, (0, 1), 0..296);
    assert_eq!(data.len(), 592);
    let expected = window_seq(
        EPD29,
        [0x01, 0x02],
        [0x00, 0x00, 0x27, 0x01],
        &[0x24, 0x26],
        &data,
    );
    for mut d in drivers(EPD29, Config::default()) {
        d.send_window_to(&frame, rect(0, 0, 16, 296), DisplayRam::Both);
        let events = d.log().take_events();
        assert_eq!(mock::decode(&events), expected.0, "{} driver", d.name());
        // 0x44 + 2 bytes, 0x45 + 4 bytes; per plane 0x4E + 1, 0x4F + 2, the
        // RAM command and the chunks; then the restore (8 + 5).
        let writes = events
            .iter()
            .filter(|e| matches!(e, Event::Write(_)))
            .count();
        let chunks = data.len().div_ceil(FILL_CHUNK);
        assert_eq!(chunks, 10);
        assert_eq!(
            writes,
            8 + 2 * (5 + 1 + chunks) + 13,
            "{} driver: SPI writes",
            d.name()
        );
    }
}

#[test]
fn send_window_clips_to_the_panel() {
    let frame = test_frame(EPD213);
    let cases = [
        // Past the right and bottom edges: columns 100..122, rows 240..250.
        (
            rect(100, 240, 50, 50),
            [0x0C, 0x0F],
            [0xF0, 0x00, 0xF9, 0x00],
            window_bytes(EPD213, &frame, (12, 15), 240..250),
        ),
        // Negative origin: columns 0..15, rows 0..7.
        (
            rect(-5, -3, 20, 10),
            [0x00, 0x01],
            [0x00, 0x00, 0x06, 0x00],
            window_bytes(EPD213, &frame, (0, 1), 0..7),
        ),
        // Larger than the panel: the whole frame.
        (
            rect(-10, -10, 500, 500),
            [0x00, 0x0F],
            [0x00, 0x00, 0xF9, 0x00],
            frame.clone(),
        ),
    ];
    for (window, x, y, data) in cases {
        let expected = window_seq(EPD213, x, y, &[0x24], &data);
        for mut d in drivers(EPD213, Config::default()) {
            d.send_window(&frame, window);
            assert_ops(&*d, &expected, &std::format!("send_window({window:?})"));
        }
    }
}

#[test]
fn a_full_panel_window_sends_the_same_plane_bytes_as_send_frame() {
    for model in [EPD213, SHIFTED, EPD266] {
        let frame = test_frame(model);
        let full = rect(0, 0, model.width() as u32, model.height() as u32);
        for mut d in drivers(model, Config::default()) {
            d.send_window(&frame, full);
            let ops = d.log().take_ops();
            let i = ops.iter().position(|op| *op == Op::Cmd(0x24)).unwrap();
            assert_eq!(ops[i + 1], Op::Data(frame.clone()), "{} driver", d.name());
        }
    }
}

#[test]
fn an_empty_window_sends_nothing() {
    let frame = test_frame(EPD213);
    let empty = [
        rect(10, 10, 0, 5),
        rect(10, 10, 5, 0),
        rect(122, 0, 10, 10),
        rect(0, 250, 10, 10),
        rect(-10, 0, 10, 10),
    ];
    for window in empty {
        for mut d in drivers(EPD213, Config::default()) {
            let what = std::format!("{} driver, {window:?}", d.name());
            assert_eq!(d.try_send_window(&frame, window), Ok(()), "{what}");
            for ram in [DisplayRam::Red, DisplayRam::Both] {
                assert_eq!(d.try_send_window_to(&frame, window, ram), Ok(()), "{what}");
            }
            assert_eq!(d.try_update_window(&frame, window), Ok(()), "{what}");
            assert_eq!(d.log().take_events(), [], "{what}: sent something");
            // update_window didn't wake the panel.
            assert_eq!(d.try_is_busy(), Ok(false), "{what}");
        }
    }
}

#[test]
fn an_spi_error_in_the_window_data_surfaces_and_stops_the_write() {
    let frame = test_frame(EPD213);
    for mut d in drivers(EPD213, Config::default()) {
        // Let 0x44 + 2 bytes, 0x45 + 4 bytes, 0x4E + 1, 0x4F + 2 and the RAM
        // command through (14 writes); fail the first data chunk.
        d.handles().fault.fail_after(MockError::Spi, 14);
        let r = d.try_send_window(&frame, rect(10, 20, 20, 3));
        assert_eq!(r, Err(Error::Spi(MockError::Spi)), "{} driver", d.name());
        // Nothing after the failed chunk: no restore of the full window.
        let expected = seq()
            .cmd_data(0x44, &[0x01, 0x03])
            .cmd_data(0x45, &[0x14, 0x00, 0x16, 0x00])
            .cmd_data(0x4E, &[0x01])
            .cmd_data(0x4F, &[0x14, 0x00])
            .cmd(0x24);
        assert_ops(&*d, &expected, "failed send_window");
    }
}

// ---------------------------------------------------------------------------
// sleep and the update composites
// ---------------------------------------------------------------------------

#[test]
fn sleep_enters_deep_sleep_and_holds_reset() {
    for mut d in initialized(EPD213, Config::default()) {
        d.sleep();
        assert_ops(&*d, &sleep_seq(), "sleep");
    }
}

/// Configs the composites must ignore: each `display_mode`, with a LUT set.
fn composite_configs() -> [Config; 3] {
    [DisplayMode::Slow, DisplayMode::Fast, DisplayMode::Custom].map(|mode| Config {
        display_mode: mode,
        custom_lut: Some(&TEST_LUT),
        ..Config::default()
    })
}

#[test]
fn update_slow_writes_both_planes_then_full_refreshes() {
    for model in [EPD213, SHIFTED] {
        let frame = test_frame(model);
        let expected = default_init_seq(model)
            .then(plane_seq(model, 0x24, &frame))
            .then(plane_seq(model, 0x26, &frame))
            .then(display_seq(0xF7, true))
            .then(sleep_seq());
        for cfg in composite_configs() {
            let mode = cfg.display_mode;
            for mut d in drivers(model, cfg) {
                d.update_slow(&frame);
                assert_ops(&*d, &expected, &std::format!("update_slow in {mode:?}"));
                assert_eq!(d.display_mode(), mode, "{} driver", d.name());
            }
        }
    }
}

#[test]
fn update_fast_refreshes_then_copies_the_frame_to_the_previous_plane() {
    for model in [EPD213, SHIFTED] {
        let frame = test_frame(model);
        let expected = default_init_seq(model)
            .then(plane_seq(model, 0x24, &frame))
            .then(display_seq(0xFF, true))
            .then(plane_seq(model, 0x26, &frame))
            .then(sleep_seq());
        for cfg in composite_configs() {
            let mode = cfg.display_mode;
            for mut d in drivers(model, cfg) {
                d.update_fast(&frame);
                assert_ops(&*d, &expected, &std::format!("update_fast in {mode:?}"));
                assert_eq!(d.display_mode(), mode, "{} driver", d.name());
            }
        }
    }
}

#[test]
fn update_window_refreshes_then_copies_the_window_to_the_previous_plane() {
    for model in [EPD213, SHIFTED] {
        let frame = test_frame(model);
        let data = window_bytes(model, &frame, (1, 3), 20..23);
        let off = model.x_offset();
        let (x, y) = ([1 + off, 3 + off], [0x14, 0x00, 0x16, 0x00]);
        let expected = default_init_seq(model)
            .then(window_seq(model, x, y, &[0x24], &data))
            .then(display_seq(0xFF, true))
            .then(window_seq(model, x, y, &[0x26], &data))
            .then(sleep_seq());
        for cfg in composite_configs() {
            let mode = cfg.display_mode;
            for mut d in drivers(model, cfg) {
                d.update_window(&frame, rect(10, 20, 20, 3));
                assert_ops(&*d, &expected, &std::format!("update_window in {mode:?}"));
                assert_eq!(d.display_mode(), mode, "{} driver", d.name());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// release, DriverState and transaction framing
// ---------------------------------------------------------------------------

/// A [`Config`] with every field off its default.
fn non_default_config() -> Config {
    Config {
        display_mode: DisplayMode::Custom,
        custom_lut: Some(&TEST_LUT),
        border_mode: BorderMode::Vcom,
        vcom_sense_duration_secs: 4,
        busy_timeout_ms: 1234,
    }
}

/// `release` gives back peripherals a new driver can use: it sends the same
/// `init` stream as the first.
fn release_returns_working_peripherals<T: Owned>(model: EpdModel) {
    let (Handles { log, .. }, parts) = mocks();
    let mut epd = T::build(model, parts);
    epd.init();
    assert_eq!(log.take_ops(), default_init_seq(model).0, "{}", T::NAME);

    let parts = epd.release();
    assert_eq!(log.take_events(), [], "{}: release sent something", T::NAME);
    let mut epd = T::build(model, parts);
    epd.init();
    assert_eq!(
        log.take_ops(),
        default_init_seq(model).0,
        "{}: rebuilt",
        T::NAME
    );
}

/// `save_state` → `release` → rebuild → `load_state` carries the mode
/// fields and the awake flag over; without `load_state` they reset.
fn driver_state_survives_a_rebuild<T: Owned>(model: EpdModel) {
    let cfg = non_default_config();
    let (Handles { log, script, .. }, parts) = mocks();
    let mut epd = T::build(model, parts);
    epd.configure(cfg);
    epd.init();
    let state = epd.save_state();
    assert!(state.is_awake(), "{}: awake after init", T::NAME);
    let parts = epd.release();
    log.take_events();

    // Rebuilt without the state: defaults, and BUSY waits are skipped.
    let mut fresh = T::build(model, parts);
    assert_eq!(fresh.config(), Config::default(), "{}: fresh", T::NAME);
    script.borrow_mut().extend([true, false]);
    fresh.wait_until_idle();
    assert_eq!(log.take_ops(), [], "{}: fresh driver waited", T::NAME);
    assert_eq!(
        script.borrow().len(),
        2,
        "{}: fresh driver read BUSY",
        T::NAME
    );
    script.borrow_mut().clear();

    // Rebuilt with the state: the fields match, and BUSY waits happen.
    let mut epd = T::build(model, fresh.release());
    epd.load_state(state);
    assert_eq!(epd.config(), cfg, "{}: restored", T::NAME);
    assert_eq!(epd.save_state(), state, "{}: state restored", T::NAME);
    script.borrow_mut().extend([true, false]);
    epd.wait_until_idle();
    assert_eq!(log.take_ops(), [Op::WaitIdle], "{}: restored", T::NAME);
    assert_eq!(script.borrow().len(), 0, "{}: BUSY not waited out", T::NAME);
}

/// A model built at run time, from a height only known then.
fn runtime_model(height: usize) -> EpdModel {
    EpdModel::new(64, height)
        .with_x_offset(2)
        .with_update_control_1(&[0x40])
}

/// A driver built from a model computed at run time (not a `const`) sends
/// that model's bytes.
fn init_sends_a_runtime_model<T: Owned>() {
    let height = std::hint::black_box(100);
    let expected = panel_init_seq(
        &Panel {
            model: runtime_model(height),
            driver_output: [0x63, 0x00, 0x00],
            x_window: [2, 9],
            y_end: [0x63, 0x00],
            update_control_1: &[0x40],
        },
        0xC0,
        None,
    );
    let (Handles { log, .. }, parts) = mocks();
    let mut epd = T::build(runtime_model(height), parts);
    epd.init();
    assert_eq!(log.take_ops(), expected.0, "{}", T::NAME);
}

/// `Debug` shows the model, the mode fields and the awake flag.
fn debug_shows_model_and_modes<T: Owned>() {
    let (_h, parts) = mocks();
    let mut epd = T::build(EPD29, parts);
    epd.configure(non_default_config());
    let text = std::format!("{epd:?}");
    for part in [
        "model: EpdModel { width: 128, height: 296, x_offset: 1",
        "display_mode: Custom",
        "custom_lut: Some(..)",
        "border_mode: Vcom",
        "vcom_sense_duration_secs: 4",
        "busy_timeout_ms: 1234",
        "awake: false",
    ] {
        assert!(text.contains(part), "{}: {part:?} not in {text}", T::NAME);
    }
}

/// `busy_pin` hands out the BUSY input the driver was built with.
fn busy_pin_is_the_drivers_input<T: Owned>() {
    use embedded_hal::digital::InputPin;
    let (Handles { script, .. }, parts) = mocks();
    let mut epd = T::build(EPD213, parts);
    script.borrow_mut().extend([true]);
    assert_eq!(epd.busy_pin().is_high(), Ok(true), "{}", T::NAME);
    assert_eq!(script.borrow().len(), 0, "{}", T::NAME);
}

#[test]
fn init_sends_a_runtime_model_for_every_driver() {
    init_sends_a_runtime_model::<BlockingEpd>();
    #[cfg(feature = "async")]
    init_sends_a_runtime_model::<AsyncEpd>();
}

#[test]
fn debug_shows_model_and_modes_for_every_driver() {
    debug_shows_model_and_modes::<BlockingEpd>();
    #[cfg(feature = "async")]
    debug_shows_model_and_modes::<AsyncEpd>();
}

#[test]
fn busy_pin_is_the_drivers_input_for_every_driver() {
    busy_pin_is_the_drivers_input::<BlockingEpd>();
    #[cfg(feature = "async")]
    busy_pin_is_the_drivers_input::<AsyncEpd>();
}

#[test]
fn release_returns_working_peripherals_for_every_driver() {
    release_returns_working_peripherals::<BlockingEpd>(EPD213);
    #[cfg(feature = "async")]
    release_returns_working_peripherals::<AsyncEpd>(EPD213);
}

#[test]
fn driver_state_survives_a_rebuild_for_every_driver() {
    driver_state_survives_a_rebuild::<BlockingEpd>(EPD213);
    #[cfg(feature = "async")]
    driver_state_survives_a_rebuild::<AsyncEpd>(EPD213);
}

#[test]
fn every_transaction_carries_exactly_one_write() {
    let frame = test_frame(EPD213);
    let cfg = Config {
        display_mode: DisplayMode::Custom,
        custom_lut: Some(&TEST_LUT),
        ..Config::default()
    };
    for mut d in drivers(EPD213, cfg) {
        d.init();
        d.sense_vcom(true);
        d.clear_to(0xFF, DisplayRam::Both);
        d.display_frame(true);
        d.update_slow(&frame);
        d.update_fast(&frame);
        d.send_window_to(&frame, rect(10, 20, 100, 30), DisplayRam::Both);
        d.update_window(&frame, rect(10, 20, 100, 30));
        let events = d.log().take_events();
        let mut transactions = 0;
        let mut i = 0;
        while i < events.len() {
            if events[i] == Event::Cs(false) {
                assert!(
                    matches!(events.get(i + 1), Some(Event::Write(_)))
                        && events.get(i + 2) == Some(&Event::Cs(true)),
                    "{} driver: transaction at event {i} is not one write: {:?}",
                    d.name(),
                    &events[i..events.len().min(i + 4)]
                );
                transactions += 1;
                i += 3;
            } else {
                assert!(
                    !matches!(events[i], Event::Write(_) | Event::Cs(true)),
                    "{} driver: event {i} outside a transaction: {:?}",
                    d.name(),
                    events[i]
                );
                i += 1;
            }
        }
        assert!(transactions > 0, "{} driver: no transactions", d.name());
    }
}

// ---------------------------------------------------------------------------
// BUSY timeouts
// ---------------------------------------------------------------------------

/// The default config with `busy_timeout_ms` set.
fn timeout_config(ms: u32) -> Config {
    Config {
        busy_timeout_ms: ms,
        ..Config::default()
    }
}

/// What `reset()` sends: RST high, low, high.
fn reset_seq() -> Expect {
    seq().rst(true).rst(false).rst(true)
}

#[test]
fn a_stuck_busy_times_out_after_busy_timeout_ms() {
    for ms in [100, 200] {
        for mut d in initialized(EPD213, timeout_config(ms)) {
            d.handles().stick_busy();
            assert_eq!(
                d.try_wait_until_idle(),
                Err(Error::BusyTimeout),
                "{}",
                d.name()
            );
            assert_eq!(
                d.handles().take_delay_ms(),
                u64::from(BUSY_SETTLE_MS + ms),
                "{} driver: delay for a {ms} ms timeout",
                d.name()
            );
            assert_ops(&*d, &seq(), "timed-out wait");
            // The driver still treats the panel as awake.
            assert_eq!(d.try_is_busy(), Ok(true), "{}", d.name());
        }
    }
}

#[test]
fn a_timeout_off_the_poll_interval_rounds_up_on_the_blocking_driver() {
    // 30 ms is not a multiple of BUSY_POLL_MS (20): the blocking driver
    // polls twice (40 ms) before giving up; the async delay is exact.
    for mut d in initialized(EPD213, timeout_config(30)) {
        d.handles().stick_busy();
        assert_eq!(
            d.try_wait_until_idle(),
            Err(Error::BusyTimeout),
            "{}",
            d.name()
        );
        let waited = if d.name() == "blocking" {
            2 * BUSY_POLL_MS
        } else {
            30
        };
        assert_eq!(
            d.handles().take_delay_ms(),
            u64::from(BUSY_SETTLE_MS + waited),
            "{} driver: delay for a 30 ms timeout",
            d.name()
        );
    }
}

#[test]
fn init_times_out_after_the_reset_pulses() {
    for mut d in drivers(EPD213, timeout_config(100)) {
        d.handles().stick_busy();
        assert_eq!(d.try_init(), Err(Error::BusyTimeout), "{}", d.name());
        assert_ops(&*d, &reset_seq(), "init");
    }
}

#[test]
fn display_frame_times_out_when_it_waits() {
    for mut d in initialized(EPD213, timeout_config(100)) {
        d.handles().stick_busy();
        assert_eq!(
            d.try_display_frame(true),
            Err(Error::BusyTimeout),
            "{}",
            d.name()
        );
        assert_ops(&*d, &display_seq(0xF7, false), "display_frame(true)");
        // No wait, no timeout.
        d.display_frame(false);
        assert_ops(&*d, &display_seq(0xF7, false), "display_frame(false)");
    }
}

#[test]
fn sense_vcom_timeout_includes_the_sense_duration() {
    let cfg = Config {
        vcom_sense_duration_secs: 4,
        busy_timeout_ms: 100,
        ..Config::default()
    };
    let cmds = seq()
        .cmd_data(0x2B, &[0x04, 0x63])
        .cmd_data(0x29, &[0x43])
        .cmd(0x28);
    for mut d in initialized(EPD213, cfg) {
        d.handles().stick_busy();
        assert_eq!(
            d.try_sense_vcom(true),
            Err(Error::BusyTimeout),
            "{}",
            d.name()
        );
        assert_eq!(
            d.handles().take_delay_ms(),
            u64::from(BUSY_SETTLE_MS + 100 + 4000),
            "{} driver: sense_vcom delay",
            d.name()
        );
        assert_ops(&*d, &cmds, "sense_vcom(true)");
        d.sense_vcom(false);
        assert_ops(&*d, &cmds, "sense_vcom(false)");
    }
}

#[test]
fn update_composites_time_out_and_leave_the_panel_awake() {
    let frame = test_frame(EPD213);
    for which in ["update_slow", "update_fast", "update_window"] {
        for mut d in drivers(EPD213, timeout_config(100)) {
            d.handles().stick_busy();
            let r = match which {
                "update_slow" => d.try_update_slow(&frame),
                "update_fast" => d.try_update_fast(&frame),
                _ => d.try_update_window(&frame, rect(10, 20, 20, 3)),
            };
            assert_eq!(r, Err(Error::BusyTimeout), "{} driver: {which}", d.name());
            // Stopped in init's first wait; no sleep afterwards.
            assert_ops(&*d, &reset_seq(), "timed-out update");
            assert_eq!(d.try_is_busy(), Ok(true), "{}", d.name());
        }
    }
}

#[test]
fn waits_while_asleep_never_time_out() {
    for mut d in drivers(EPD213, timeout_config(100)) {
        d.handles().stick_busy();
        // Before the first init.
        d.wait_until_idle();
        d.display_frame(true);
        d.sense_vcom(true);
        assert_eq!(d.try_is_busy(), Ok(false), "{}", d.name());
        d.log().take_events();
        // After sleep.
        d.handles().stuck.set(false);
        d.init();
        d.sleep();
        d.handles().stick_busy();
        d.log().take_events();
        d.display_frame(true);
        assert_ops(&*d, &display_seq(0xF7, false), "after sleep");
        assert_eq!(d.try_is_busy(), Ok(false), "{}", d.name());
    }
}

#[test]
fn is_busy_reads_the_pin_while_awake() {
    for mut d in initialized(EPD213, Config::default()) {
        d.script_busy(&[true, false]);
        assert_eq!(d.try_is_busy(), Ok(true), "{}", d.name());
        assert_eq!(d.try_is_busy(), Ok(false), "{}", d.name());
    }
}

// ---------------------------------------------------------------------------
// Checks made before anything is sent
// ---------------------------------------------------------------------------

#[test]
fn wrong_length_frames_are_rejected_before_anything_is_sent() {
    let expected = EPD213.frame_len();
    for actual in [expected - 1, expected + 1, 0] {
        let frame = vec![0xAA; actual];
        let err = Err(Error::BadFrameLength { expected, actual });
        for mut d in drivers(EPD213, Config::default()) {
            let what = std::format!("{} driver, {actual} bytes", d.name());
            assert_eq!(d.try_send_frame(&frame), err, "{what}: send_frame");
            for ram in [DisplayRam::Bw, DisplayRam::Red, DisplayRam::Both] {
                assert_eq!(d.try_send_frame_to(&frame, ram), err, "{what}: {ram:?}");
            }
            assert_eq!(d.try_update_slow(&frame), err, "{what}: update_slow");
            assert_eq!(d.try_update_fast(&frame), err, "{what}: update_fast");
            // Checked before the window, even an empty one.
            for window in [rect(10, 20, 20, 3), rect(0, 0, 0, 0)] {
                let w = std::format!("{what}, {window:?}");
                assert_eq!(d.try_send_window(&frame, window), err, "{w}: send_window");
                for ram in [DisplayRam::Bw, DisplayRam::Red, DisplayRam::Both] {
                    let r = d.try_send_window_to(&frame, window, ram);
                    assert_eq!(r, err, "{w}: send_window_to({ram:?})");
                }
                let r = d.try_update_window(&frame, window);
                assert_eq!(r, err, "{w}: update_window");
            }
            assert_eq!(d.log().take_events(), [], "{what}: sent something");
        }
    }
}

#[test]
fn custom_mode_without_a_lut_is_rejected_before_anything_is_sent() {
    let cfg = Config {
        display_mode: DisplayMode::Custom,
        custom_lut: None,
        ..Config::default()
    };
    for mut d in drivers(EPD213, cfg) {
        let name = d.name();
        assert_eq!(d.try_init(), Err(Error::MissingLut), "{name}: init");
        assert_eq!(d.try_send_lut(), Err(Error::MissingLut), "{name}: send_lut");
        for wait in [true, false] {
            assert_eq!(
                d.try_display_frame(wait),
                Err(Error::MissingLut),
                "{name}: display_frame({wait})"
            );
        }
        assert_eq!(d.log().take_events(), [], "{name}: sent something");
        // init failed before waking the panel.
        assert_eq!(d.try_is_busy(), Ok(false), "{name}");
    }
}

// ---------------------------------------------------------------------------
// Peripheral errors
// ---------------------------------------------------------------------------

#[test]
fn spi_and_pin_errors_surface() {
    for mut d in initialized(EPD213, Config::default()) {
        let name = d.name();
        let fault = |d: &dyn Harness, which| d.handles().fault.fail_next(which);

        fault(&*d, MockError::Spi);
        let r = d.try_send_border_mode();
        assert_eq!(r, Err(Error::Spi(MockError::Spi)), "{name}: SPI");
        fault(&*d, MockError::Spi);
        let r = d.try_clear(0xFF);
        assert_eq!(r, Err(Error::Spi(MockError::Spi)), "{name}: SPI in clear");

        fault(&*d, MockError::Dc);
        let r = d.try_send_border_mode();
        assert_eq!(r, Err(Error::Pin(MockError::Dc)), "{name}: DC");

        fault(&*d, MockError::Rst);
        assert_eq!(
            d.try_reset(),
            Err(Error::Pin(MockError::Rst)),
            "{name}: RST"
        );

        fault(&*d, MockError::Busy);
        let r = d.try_wait_until_idle();
        assert_eq!(r, Err(Error::Pin(MockError::Busy)), "{name}: BUSY wait");
        fault(&*d, MockError::Busy);
        let r = d.try_is_busy();
        assert_eq!(r, Err(Error::Pin(MockError::Busy)), "{name}: is_busy");

        fault(&*d, MockError::Rst);
        let r = d.try_sleep();
        assert_eq!(r, Err(Error::Pin(MockError::Rst)), "{name}: RST in sleep");

        // Each fault fails one call only.
        d.log().take_events();
        d.send_border_mode();
        assert_ops(&*d, &seq().cmd_data(0x3C, &[0xC0]), "after the faults");
    }
}
