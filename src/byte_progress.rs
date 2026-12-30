//! Byte-level progress for archive creation and extraction, shown as a
//! percentage in the progress chips.

use std::{
    cell::{Cell, RefCell},
    io::{self, Read},
};

/// A progress update that can carry a percentage.
pub(crate) trait ProgressUpdate: Copy {
    fn with_percent(self, percent: Option<u8>) -> Self;
}

/// Counts the bytes of the entries processed so far against a known total,
/// and passes progress updates on with the percentage filled in.
///
/// Bytes are counted per entry: [`ByteMeter::start_entry`] announces how
/// big the entry is, reads through [`ByteMeter::wrap`] are counted up to
/// that size, and [`ByteMeter::finish_entry`] books exactly that size. So a
/// backend that seeks back or reads part of an entry again cannot count
/// bytes twice, and an entry that is skipped or read only partly still
/// counts in full once it is done.
pub(crate) struct ByteMeter<'a, U> {
    /// 0 while the size of the work is unknown: no percentage then.
    total: Cell<u64>,
    /// Bytes of the finished entries.
    finished: Cell<u64>,
    /// Size of the current entry, and how much of it has been read.
    entry_size: Cell<u64>,
    entry_read: Cell<u64>,
    update: Cell<U>,
    emitted_percent: Cell<Option<u8>>,
    emit: RefCell<&'a mut dyn FnMut(U)>,
}

impl<'a, U: ProgressUpdate> ByteMeter<'a, U> {
    pub(crate) fn new(initial: U, emit: &'a mut dyn FnMut(U)) -> Self {
        Self {
            total: Cell::new(0),
            finished: Cell::new(0),
            entry_size: Cell::new(0),
            entry_read: Cell::new(0),
            update: Cell::new(initial),
            emitted_percent: Cell::new(None),
            emit: RefCell::new(emit),
        }
    }

    pub(crate) fn set_total(&self, total: u64) {
        self.total.set(total);
    }

    pub(crate) fn start_entry(&self, size: u64) {
        self.entry_size.set(size);
        self.entry_read.set(0);
    }

    /// Books the entry without reporting: the update that follows, with
    /// the new item count, carries the new percentage too.
    pub(crate) fn finish_entry(&self) {
        self.finished
            .set(self.finished.get().saturating_add(self.entry_size.get()));
        self.entry_size.set(0);
        self.entry_read.set(0);
    }

    /// At most 99 while the work runs: buffered reads and finishing the
    /// archive can still take time after the last byte is counted.
    pub(crate) fn percent(&self) -> Option<u8> {
        let total = u128::from(self.total.get());
        let done = u128::from(self.finished.get()) + u128::from(self.entry_read.get());
        let percent = (done * 100).checked_div(total)?;
        Some(percent.min(99) as u8)
    }

    /// Passes on an entry-level update.
    pub(crate) fn report(&self, update: U) {
        self.update.set(update);
        let percent = self.percent();
        self.emitted_percent.set(percent);
        (self.emit.borrow_mut())(update.with_percent(percent));
    }

    fn advance(&self, bytes: u64) {
        let read = self.entry_read.get().saturating_add(bytes);
        self.entry_read.set(read.min(self.entry_size.get()));
        self.report_if_changed();
    }

    fn report_if_changed(&self) {
        if self.percent() != self.emitted_percent.get() {
            self.report(self.update.get());
        }
    }

    /// Counts what is read from `inner` towards the current entry.
    pub(crate) fn wrap<T>(&self, inner: T) -> Metered<'_, 'a, U, T> {
        Metered { inner, meter: self }
    }
}

pub(crate) struct Metered<'m, 'a, U, T> {
    inner: T,
    meter: &'m ByteMeter<'a, U>,
}

impl<U: ProgressUpdate, T: Read> Read for Metered<'_, '_, U, T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.meter.advance(read as u64);
        Ok(read)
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

    fn read_all(meter: &ByteMeter<'_, Update>, data: &[u8]) {
        io::copy(&mut meter.wrap(data), &mut io::sink()).unwrap();
    }

    #[test]
    fn reports_each_percentage_once() {
        let mut seen = Vec::new();
        let mut emit = |update: Update| seen.push(update.0);
        let meter = ByteMeter::new(Update(None), &mut emit);
        meter.set_total(1000);
        meter.start_entry(400);
        read_all(&meter, &[0; 390]);
        read_all(&meter, &[0; 1]);
        read_all(&meter, &[0; 9]);
        meter.finish_entry();
        meter.start_entry(600);
        read_all(&meter, &[0; 600]);
        meter.finish_entry();
        assert_eq!(seen, [Some(39), Some(40), Some(99)]);
    }

    #[test]
    fn rereading_an_entry_does_not_count_twice() {
        let mut seen = Vec::new();
        let mut emit = |update: Update| seen.push(update.0);
        let meter = ByteMeter::new(Update(None), &mut emit);
        meter.set_total(200);
        meter.start_entry(100);
        // A backend that reads the entry, seeks back and reads it again.
        read_all(&meter, &[0; 100]);
        read_all(&meter, &[0; 100]);
        assert_eq!(meter.percent(), Some(50));
        meter.finish_entry();
        assert_eq!(meter.percent(), Some(50));
        assert_eq!(seen, [Some(50)]);
    }

    #[test]
    fn a_finished_entry_is_reported_with_the_next_update() {
        let mut seen = Vec::new();
        let mut emit = |update: Update| seen.push(update);
        let meter = ByteMeter::new(Update(None), &mut emit);
        meter.set_total(100);
        meter.start_entry(50);
        meter.finish_entry();
        // Nothing yet: the caller reports the new item count next.
        meter.report(Update(None));
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, Some(50));
    }

    #[test]
    fn a_skipped_entry_still_counts_once_done() {
        let mut emit = |_: Update| {};
        let meter = ByteMeter::new(Update(None), &mut emit);
        meter.set_total(300);
        meter.start_entry(100);
        meter.finish_entry();
        meter.start_entry(200);
        read_all(&meter, &[0; 50]);
        assert_eq!(meter.percent(), Some(50));
    }

    #[test]
    fn no_percentage_without_a_total() {
        let mut emit = |_: Update| {};
        let meter = ByteMeter::new(Update(None), &mut emit);
        meter.start_entry(10);
        read_all(&meter, &[0; 10]);
        assert_eq!(meter.percent(), None);
    }
}
