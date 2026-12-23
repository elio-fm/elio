//! Byte-level progress and cancellation for long file operations, shown as a
//! percentage in the progress chips.

use std::{
    cell::{Cell, RefCell},
    io::{self, Read, Write},
};

/// A progress update that can carry a percentage.
pub(crate) trait ProgressUpdate: Copy {
    fn with_percent(self, percent: Option<u8>) -> Self;
}

/// Counts processed bytes against a known total. Passes progress updates on
/// with the percentage filled in, and stops the operation once cancelled.
pub(crate) struct ByteMeter<'a, U> {
    done: Cell<u64>,
    /// 0 while the size of the work is unknown, so there is no percentage.
    total: Cell<u64>,
    update: Cell<U>,
    emitted_percent: Cell<Option<u8>>,
    emit: RefCell<&'a mut dyn FnMut(U)>,
    cancelled: RefCell<&'a mut dyn FnMut() -> bool>,
    stopped: Cell<bool>,
}

impl<'a, U: ProgressUpdate> ByteMeter<'a, U> {
    pub(crate) fn new(
        initial: U,
        emit: &'a mut dyn FnMut(U),
        cancelled: &'a mut dyn FnMut() -> bool,
    ) -> Self {
        Self {
            done: Cell::new(0),
            total: Cell::new(0),
            update: Cell::new(initial),
            emitted_percent: Cell::new(None),
            emit: RefCell::new(emit),
            cancelled: RefCell::new(cancelled),
            stopped: Cell::new(false),
        }
    }

    pub(crate) fn set_total(&self, total: u64) {
        self.total.set(total);
    }

    /// Corrects the count at an item boundary: skipped and failed items, and
    /// files that changed size, would otherwise shift the rest.
    pub(crate) fn set_done(&self, done: u64) {
        self.done.set(done);
    }

    pub(crate) fn percent(&self) -> Option<u8> {
        let total = u128::from(self.total.get());
        let percent = (u128::from(self.done.get()) * 100).checked_div(total)?;
        Some(percent.min(100) as u8)
    }

    /// Passes on an item-level update.
    pub(crate) fn report(&self, update: U) {
        self.update.set(update);
        let percent = self.percent();
        self.emitted_percent.set(percent);
        (self.emit.borrow_mut())(update.with_percent(percent));
    }

    /// Adds processed bytes, reporting when the percentage changes. Fails once
    /// the operation is cancelled, which ends the copy or stream in progress.
    pub(crate) fn advance(&self, bytes: u64) -> io::Result<()> {
        self.done.set(self.done.get().saturating_add(bytes));
        if self.percent() != self.emitted_percent.get() {
            self.report(self.update.get());
        }
        if self.is_cancelled() {
            // Not `Interrupted`: `io::copy` would retry that.
            return Err(io::Error::other("cancelled"));
        }
        Ok(())
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        if !self.stopped.get() && (self.cancelled.borrow_mut())() {
            self.stopped.set(true);
        }
        self.stopped.get()
    }

    /// Whether a cancellation has already been noticed, i.e. acted upon.
    pub(crate) fn stopped(&self) -> bool {
        self.stopped.get()
    }

    /// Counts everything read from or written to `inner`.
    pub(crate) fn wrap<T>(&self, inner: T) -> Metered<'_, 'a, U, T> {
        Metered { inner, meter: self }
    }
}

pub(crate) struct Metered<'m, 'a, U, T> {
    inner: T,
    meter: &'m ByteMeter<'a, U>,
}

impl<U, T> Metered<'_, '_, U, T> {
    pub(crate) fn into_inner(self) -> T {
        self.inner
    }
}

impl<U: ProgressUpdate, T: Read> Read for Metered<'_, '_, U, T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.meter.advance(read as u64)?;
        Ok(read)
    }
}

impl<U: ProgressUpdate, T: Write> Write for Metered<'_, '_, U, T> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.meter.advance(written as u64)?;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy)]
    struct Update(Option<u8>);

    impl ProgressUpdate for Update {
        fn with_percent(self, percent: Option<u8>) -> Self {
            Self(percent)
        }
    }

    #[test]
    fn reports_each_percentage_once_and_caps_it() {
        let mut seen = Vec::new();
        let mut emit = |update: Update| seen.push(update.0);
        let mut cancelled = || false;
        let meter = ByteMeter::new(Update(None), &mut emit, &mut cancelled);
        meter.advance(5).unwrap();
        meter.set_done(0);
        meter.set_total(1000);
        for bytes in [390, 1, 9, 599, 1, 500] {
            meter.advance(bytes).unwrap();
        }
        assert_eq!(seen, [Some(39), Some(40), Some(99), Some(100)]);
    }

    #[test]
    fn cancelling_fails_the_stream() {
        let mut emit = |_: Update| {};
        let mut cancelled = || true;
        let meter = ByteMeter::new(Update(None), &mut emit, &mut cancelled);
        assert!(!meter.stopped());
        let result = io::copy(&mut meter.wrap(&b"data"[..]), &mut io::sink());
        assert!(result.is_err());
        assert!(meter.stopped());
    }
}
