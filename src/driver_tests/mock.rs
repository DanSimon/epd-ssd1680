//! Recording, fallible test doubles for the SPI device, GPIO pins and delay,
//! plus a decoder that turns their shared event log into the command/data
//! stream the panel would see.

extern crate std;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::vec::Vec;

/// One raw hardware interaction, in the order the driver performed it.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// CS driven to the given level (`false` = asserted) by the SPI device,
    /// at the start and end of each transaction.
    Cs(bool),
    /// DC driven to the given level (`false` = command, `true` = data).
    Dc(bool),
    /// RST driven to the given level (`false` = in reset).
    Rst(bool),
    /// One `Operation::Write` inside a transaction and the bytes it carried.
    Write(Vec<u8>),
    /// One blocking `InputPin::is_high`/`is_low` read of BUSY and the level returned.
    BusyRead(bool),
    /// One completed async `Wait::wait_for_low` on BUSY.
    #[cfg_attr(not(feature = "async"), allow(dead_code))]
    BusyWaitLow,
}

/// One step of the decoded stream: what the controller sees, independent of
/// how the driver framed it into SPI transactions.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// A command byte (DC low).
    Cmd(u8),
    /// Data bytes (DC high); consecutive data writes are merged.
    Data(Vec<u8>),
    /// RST driven to the given level.
    Rst(bool),
    /// The driver waited for BUSY to go low.
    WaitIdle,
}

/// Shared, append-only log of [`Event`]s written by every mock of one driver.
#[derive(Clone, Default)]
pub struct Log(Rc<RefCell<Vec<Event>>>);

impl Log {
    /// Append one event.
    fn push(&self, e: Event) {
        self.0.borrow_mut().push(e);
    }

    /// Remove and return every event logged so far.
    pub fn take_events(&self) -> Vec<Event> {
        core::mem::take(&mut *self.0.borrow_mut())
    }

    /// Remove every event logged so far and return them decoded (see [`decode`]).
    pub fn take_ops(&self) -> Vec<Op> {
        decode(&self.take_events())
    }
}

/// Decode raw events into the [`Op`] stream.
///
/// Panics on framing errors the panel would not tolerate: an SPI write while
/// CS is deasserted or before DC was ever set, or a multi-byte command write.
/// A run of blocking BUSY reads ending in a low read decodes to one
/// [`Op::WaitIdle`], the same as one async `wait_for_low`, so the blocking and
/// async drivers produce comparable streams.
pub fn decode(events: &[Event]) -> Vec<Op> {
    let mut ops = Vec::new();
    let mut cs: Option<bool> = None;
    let mut dc: Option<bool> = None;
    for e in events {
        match e {
            Event::Cs(level) => cs = Some(*level),
            Event::Dc(level) => dc = Some(*level),
            Event::Rst(level) => ops.push(Op::Rst(*level)),
            Event::BusyRead(true) => {}
            Event::BusyRead(false) | Event::BusyWaitLow => ops.push(Op::WaitIdle),
            Event::Write(bytes) => {
                assert_eq!(
                    cs,
                    Some(false),
                    "SPI write with CS not asserted: {bytes:02X?}"
                );
                match dc {
                    None => panic!("SPI write before DC was set: {bytes:02X?}"),
                    Some(false) => {
                        assert_eq!(bytes.len(), 1, "multi-byte command write: {bytes:02X?}");
                        ops.push(Op::Cmd(bytes[0]));
                    }
                    Some(true) => match ops.last_mut() {
                        Some(Op::Data(prev)) => prev.extend_from_slice(bytes),
                        _ => ops.push(Op::Data(bytes.clone())),
                    },
                }
            }
        }
    }
    ops
}

/// The error every mock returns when told to fail, naming the mock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MockError {
    Spi,
    Dc,
    Rst,
    Busy,
}

impl embedded_hal::spi::Error for MockError {
    fn kind(&self) -> embedded_hal::spi::ErrorKind {
        embedded_hal::spi::ErrorKind::Other
    }
}

impl embedded_hal::digital::Error for MockError {
    fn kind(&self) -> embedded_hal::digital::ErrorKind {
        embedded_hal::digital::ErrorKind::Other
    }
}

/// Shared fault switch: set it to a mock's [`MockError`] and that mock's
/// next call (or a later one, with [`fail_after`](Self::fail_after)) fails
/// with it (logging nothing), then the switch clears.
#[derive(Clone, Default)]
pub struct Fault {
    which: Rc<Cell<Option<MockError>>>,
    /// Calls of that mock still to succeed before the failing one.
    skip: Rc<Cell<usize>>,
}

impl Fault {
    /// Make the next call of the mock `which` names fail.
    pub fn fail_next(&self, which: MockError) {
        self.fail_after(which, 0);
    }

    /// Let `calls` more calls of the mock `which` names succeed, then make
    /// the one after them fail.
    pub fn fail_after(&self, which: MockError, calls: usize) {
        self.which.set(Some(which));
        self.skip.set(calls);
    }

    /// `Err(me)` if the switch is set to `me` and no calls are left to skip
    /// (clearing it), else `Ok`.
    fn check(&self, me: MockError) -> Result<(), MockError> {
        if self.which.get() != Some(me) {
            return Ok(());
        }
        match self.skip.get() {
            0 => {
                self.which.set(None);
                Err(me)
            }
            n => {
                self.skip.set(n - 1);
                Ok(())
            }
        }
    }
}

/// SPI device that logs each transaction as CS asserted, one
/// [`Event::Write`] per write operation, then CS released. Any operation
/// other than a write panics: the drivers only write.
/// A failed transaction logs nothing.
pub struct MockSpi {
    pub log: Log,
    pub fault: Fault,
}

impl MockSpi {
    /// Log one transaction's operations, framed by CS, unless told to fail.
    fn log_transaction(
        &mut self,
        operations: &[embedded_hal::spi::Operation<'_, u8>],
    ) -> Result<(), MockError> {
        use embedded_hal::spi::Operation;
        self.fault.check(MockError::Spi)?;
        self.log.push(Event::Cs(false));
        for op in operations {
            match op {
                Operation::Write(words) => self.log.push(Event::Write(words.to_vec())),
                _ => panic!("the drivers only write"),
            }
        }
        self.log.push(Event::Cs(true));
        Ok(())
    }
}

impl embedded_hal::spi::ErrorType for MockSpi {
    type Error = MockError;
}

impl embedded_hal::spi::SpiDevice for MockSpi {
    fn transaction(
        &mut self,
        operations: &mut [embedded_hal::spi::Operation<'_, u8>],
    ) -> Result<(), MockError> {
        self.log_transaction(operations)
    }
}

#[cfg(feature = "async")]
impl embedded_hal_async::spi::SpiDevice for MockSpi {
    async fn transaction(
        &mut self,
        operations: &mut [embedded_hal::spi::Operation<'_, u8>],
    ) -> Result<(), MockError> {
        self.log_transaction(operations)
    }
}

/// Which line an [`MockOutput`] drives, so its level changes log the right [`Event`].
#[derive(Clone, Copy)]
pub enum Line {
    Dc,
    Rst,
}

/// Output pin that logs every level change as a [`Line`]-specific [`Event`].
/// A failed level change logs nothing.
pub struct MockOutput {
    pub line: Line,
    pub log: Log,
    pub fault: Fault,
}

impl MockOutput {
    /// Log the pin being driven to `level`, unless told to fail.
    fn set(&mut self, level: bool) -> Result<(), MockError> {
        let (me, event) = match self.line {
            Line::Dc => (MockError::Dc, Event::Dc(level)),
            Line::Rst => (MockError::Rst, Event::Rst(level)),
        };
        self.fault.check(me)?;
        self.log.push(event);
        Ok(())
    }
}

impl embedded_hal::digital::ErrorType for MockOutput {
    type Error = MockError;
}

impl embedded_hal::digital::OutputPin for MockOutput {
    fn set_low(&mut self) -> Result<(), MockError> {
        self.set(false)
    }

    fn set_high(&mut self) -> Result<(), MockError> {
        self.set(true)
    }
}

/// BUSY input that replays a script of levels, then reads low forever, or
/// reads high forever while `stuck` is set.
///
/// Blocking reads pop one level each; an async `wait_for_low` pops levels
/// until it reaches a low one (i.e. it "waits out" the scripted busy period),
/// or, when stuck, never completes. A failed read or wait logs nothing.
pub struct MockBusy {
    pub script: Rc<RefCell<VecDeque<bool>>>,
    pub stuck: Rc<Cell<bool>>,
    pub log: Log,
    pub fault: Fault,
}

impl MockBusy {
    /// Pop the next scripted level, defaulting to low (idle); high while stuck.
    fn next_level(&mut self) -> bool {
        self.stuck.get() || self.script.borrow_mut().pop_front().unwrap_or(false)
    }
}

impl embedded_hal::digital::ErrorType for MockBusy {
    type Error = MockError;
}

impl embedded_hal::digital::InputPin for MockBusy {
    fn is_high(&mut self) -> Result<bool, MockError> {
        self.fault.check(MockError::Busy)?;
        let level = self.next_level();
        self.log.push(Event::BusyRead(level));
        Ok(level)
    }

    fn is_low(&mut self) -> Result<bool, MockError> {
        self.is_high().map(|h| !h)
    }
}

#[cfg(feature = "async")]
impl embedded_hal_async::digital::Wait for MockBusy {
    async fn wait_for_high(&mut self) -> Result<(), MockError> {
        unimplemented!("the drivers only wait for BUSY low")
    }

    async fn wait_for_low(&mut self) -> Result<(), MockError> {
        self.fault.check(MockError::Busy)?;
        if self.stuck.get() {
            core::future::pending::<()>().await;
        }
        while self.next_level() {}
        self.log.push(Event::BusyWaitLow);
        Ok(())
    }

    async fn wait_for_rising_edge(&mut self) -> Result<(), MockError> {
        unimplemented!("the drivers only wait for BUSY low")
    }

    async fn wait_for_falling_edge(&mut self) -> Result<(), MockError> {
        unimplemented!("the drivers only wait for BUSY low")
    }

    async fn wait_for_any_edge(&mut self) -> Result<(), MockError> {
        unimplemented!("the drivers only wait for BUSY low")
    }
}

/// Delay that returns immediately, adding the time it was asked for to a
/// shared total (in nanoseconds). Not logged as an [`Event`].
pub struct MockDelay(pub Rc<Cell<u64>>);

impl MockDelay {
    /// Add `ns` to the total.
    fn add(&mut self, ns: u32) {
        self.0.set(self.0.get() + u64::from(ns));
    }
}

impl embedded_hal::delay::DelayNs for MockDelay {
    fn delay_ns(&mut self, ns: u32) {
        self.add(ns);
    }
}

#[cfg(feature = "async")]
impl embedded_hal_async::delay::DelayNs for MockDelay {
    // Counted in the body, so a delay future that is never polled adds nothing.
    async fn delay_ns(&mut self, ns: u32) {
        self.add(ns);
    }
}

/// Run a future to completion on the current thread.
///
/// The mocks never return `Pending` except a stuck BUSY wait, which the
/// driver races against a (mock, instant) delay, so one poll always finishes
/// the driver's future; a `Pending` means a mock grew a real wait and is
/// reported as a bug.
#[cfg(feature = "async")]
pub fn block_on<F: core::future::Future>(fut: F) -> F::Output {
    use core::task::{Context, Poll, Waker};
    let mut fut = core::pin::pin!(fut);
    match fut.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(out) => out,
        Poll::Pending => panic!("driver future pended; the mocks should never block"),
    }
}
