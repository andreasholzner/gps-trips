//! US-116: progress reports from the long-running console programs
//! (`backup`, `qmapshack_export`, `places_build`), so the owner sees what a
//! run is doing and that it has not hung.
//!
//! A run is a series of steps. Each step is one line, named when it starts.
//! To a log file (cron, a redirect) only that name is written. In a terminal
//! the line also shows how far the step has got: its count, the data it
//! has downloaded, and the time it has taken. A background thread redraws
//! the line in place a few times a second, so the time also moves while a
//! step waits on something that reports nothing, such as `osmium`.
//!
//! The commands report on stderr. Their summary stays on stdout and their
//! errors on stderr, as before, so redirecting stdout still captures only
//! the summary.

use std::fmt::Write as _;
use std::io::{IsTerminal, Write};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

/// How often a terminal line is redrawn.
const REDRAW_EVERY: Duration = Duration::from_millis(250);

/// Clears the terminal line the cursor is on and returns to its start.
const CLEAR_LINE: &str = "\r\x1b[2K";

/// Where a run reports its steps. Cloning shares it.
#[derive(Clone)]
pub struct Progress {
    inner: Arc<Mutex<Inner>>,
}

struct Inner {
    /// `None` for a run that reports nothing.
    out: Option<Box<dyn Write + Send>>,
    /// Whether `out` is a terminal, where the line is drawn in place.
    live: bool,
    step: Option<Step>,
}

/// The step under way.
struct Step {
    title: String,
    started: Instant,
    counter: Option<Counter>,
}

/// What a step counts, and how far it has got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Counter {
    /// What is counted, as a plural, for a count without a total.
    pub noun: &'static str,
    /// How many there are, if known up front.
    pub total: Option<u64>,
    pub done: u64,
    /// Bytes downloaded so far.
    pub bytes: u64,
}

impl Progress {
    /// Reports to stderr, drawing in place when stderr is a terminal.
    pub fn stderr() -> Self {
        let live = std::io::stderr().is_terminal();
        Self::new(Box::new(std::io::stderr()), live)
    }

    /// Reports to `out`; `live` when it is a terminal.
    pub fn new(out: Box<dyn Write + Send>, live: bool) -> Self {
        let progress = Self::with(Inner {
            out: Some(out),
            live,
            step: None,
        });
        if live {
            let weak = Arc::downgrade(&progress.inner);
            std::thread::spawn(move || redraw_until_dropped(&weak));
        }
        progress
    }

    /// Reports nothing.
    pub fn silent() -> Self {
        Self::with(Inner {
            out: None,
            live: false,
            step: None,
        })
    }

    fn with(inner: Inner) -> Self {
        Self {
            inner: Arc::new(Mutex::new(inner)),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // A panic while drawing leaves nothing half-done that matters.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Ends the step under way, if any, and starts the one named `title`.
    pub fn step(&self, title: impl Into<String>) {
        let mut inner = self.lock();
        inner.end_step();
        inner.step = Some(Step {
            title: title.into(),
            started: Instant::now(),
            counter: None,
        });
        if inner.live {
            inner.draw();
        } else {
            let line = format!("{}…\n", inner.step.as_ref().map_or("", |s| &s.title));
            inner.write(&line);
        }
    }

    /// Has the step under way count `noun`, of which there are `total` if
    /// that is known.
    pub fn count(&self, noun: &'static str, total: Option<u64>) {
        if let Some(step) = self.lock().step.as_mut() {
            step.counter = Some(Counter {
                noun,
                total,
                done: 0,
                bytes: 0,
            });
        }
    }

    /// One more counted, which took `bytes` to download.
    pub fn advance(&self, bytes: u64) {
        if let Some(counter) = self.lock().step.as_mut().and_then(|s| s.counter.as_mut()) {
            counter.done += 1;
            counter.bytes += bytes;
        }
    }

    /// Ends the step under way. Call it before writing anything else to the
    /// terminal, such as the command's summary.
    pub fn finish(&self) {
        self.lock().end_step();
    }

    /// Runs `write` with the terminal line cleared, and draws it again
    /// after: for a log line written between redraws.
    pub fn suspend<T>(&self, write: impl FnOnce() -> T) -> T {
        let mut inner = self.lock();
        let live = inner.live && inner.step.is_some();
        if live {
            inner.write(CLEAR_LINE);
        }
        let result = write();
        if live {
            inner.draw();
        }
        result
    }

    /// A writer for `tracing` that writes each log line to stdout with the
    /// terminal line out of its way.
    pub fn log_writer(&self) -> LogWriter {
        LogWriter {
            progress: self.clone(),
            buf: Vec::new(),
        }
    }
}

impl Inner {
    fn write(&mut self, text: &str) {
        if let Some(out) = self.out.as_mut() {
            // Progress is a courtesy: a closed stderr must not end the run.
            let _ = out.write_all(text.as_bytes());
            let _ = out.flush();
        }
    }

    /// Draws the step's line in place.
    fn draw(&mut self) {
        if let Some(step) = &self.step {
            let line = format!(
                "{CLEAR_LINE}{}",
                live_line(&step.title, step.counter.as_ref(), step.started.elapsed())
            );
            self.write(&line);
        }
    }

    /// Leaves the step's line on the screen as it ended.
    fn end_step(&mut self) {
        if self.live && self.step.is_some() {
            self.draw();
            self.write("\n");
        }
        self.step = None;
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.end_step();
    }
}

fn redraw_until_dropped(inner: &Weak<Mutex<Inner>>) {
    loop {
        std::thread::sleep(REDRAW_EVERY);
        let Some(inner) = inner.upgrade() else { return };
        inner.lock().unwrap_or_else(|e| e.into_inner()).draw();
    }
}

/// Collects one `tracing` event and writes it when dropped; see
/// [`Progress::log_writer`].
pub struct LogWriter {
    progress: Progress,
    buf: Vec<u8>,
}

impl Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let buf = std::mem::take(&mut self.buf);
        self.progress.suspend(|| {
            let mut stdout = std::io::stdout().lock();
            stdout.write_all(&buf)?;
            stdout.flush()
        })
    }
}

impl Drop for LogWriter {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

/// A step's line in a terminal: its title, how far it has got, and the
/// time it has taken, e.g.
/// `Fetching 1528 of 1840 photo files… 312/1528, 41.2 MB, 2.1 MB/s, 9:40 left, 2:28`.
pub fn live_line(title: &str, counter: Option<&Counter>, elapsed: Duration) -> String {
    let mut line = format!("{title}… ");
    if let Some(counter) = counter {
        match counter.total {
            Some(total) => {
                let _ = write!(line, "{}/{total}, ", counter.done);
            }
            None => {
                let _ = write!(line, "{} {}, ", counter.done, counter.noun);
            }
        }
        if counter.bytes > 0 {
            let _ = write!(line, "{}, ", size(counter.bytes));
            if elapsed >= Duration::from_secs(1) {
                let rate = counter.bytes as f64 / elapsed.as_secs_f64();
                let _ = write!(line, "{}/s, ", size(rate as u64));
            }
        }
        if let Some(left) = time_left(counter, elapsed) {
            let _ = write!(line, "{} left, ", clock(left));
        }
    }
    line.push_str(&clock(elapsed));
    line
}

/// How long the rest of a counted step should take, at the pace so far;
/// `None` until there is a pace to go by, and once it is done.
fn time_left(counter: &Counter, elapsed: Duration) -> Option<Duration> {
    let total = counter.total?;
    if counter.done == 0 || counter.done >= total || elapsed < Duration::from_secs(1) {
        return None;
    }
    Some(elapsed.mul_f64((total - counter.done) as f64 / counter.done as f64))
}

/// `bytes` in decimal units, as file managers show them.
fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["kB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1000.0;
    let mut unit = 0;
    while value >= 1000.0 && unit + 1 < UNITS.len() {
        value /= 1000.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// A duration as `m:ss`, or `h:mm:ss` from an hour on.
fn clock(duration: Duration) -> String {
    let secs = duration.as_secs();
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counter(total: Option<u64>, done: u64, bytes: u64) -> Counter {
        Counter {
            noun: "features",
            total,
            done,
            bytes,
        }
    }

    #[test]
    fn us116_a_step_without_a_count_shows_its_time() {
        assert_eq!(
            live_line(
                "Filtering norway.osm.pbf with osmium",
                None,
                Duration::from_secs(75)
            ),
            "Filtering norway.osm.pbf with osmium… 1:15"
        );
    }

    #[test]
    fn us116_a_count_without_a_total_names_what_it_counts() {
        assert_eq!(
            live_line(
                "Reading norway.osm.pbf",
                Some(&counter(None, 12345, 0)),
                Duration::ZERO
            ),
            "Reading norway.osm.pbf… 12345 features, 0:00"
        );
    }

    #[test]
    fn us116_a_download_shows_its_size_rate_and_time_left() {
        let photos = counter(Some(400), 100, 50_000_000);
        assert_eq!(
            live_line("Fetching photos", Some(&photos), Duration::from_secs(25)),
            "Fetching photos… 100/400, 50.0 MB, 2.0 MB/s, 1:15 left, 0:25"
        );
    }

    #[test]
    fn us116_rate_and_time_left_wait_for_a_pace_to_go_by() {
        assert_eq!(
            live_line(
                "Fetching",
                Some(&counter(Some(4), 0, 0)),
                Duration::from_secs(3)
            ),
            "Fetching… 0/4, 0:03"
        );
        assert_eq!(
            live_line(
                "Fetching",
                Some(&counter(Some(4), 1, 900)),
                Duration::from_millis(400)
            ),
            "Fetching… 1/4, 900 B, 0:00"
        );
    }

    #[test]
    fn us116_a_finished_count_has_no_time_left() {
        assert_eq!(
            live_line(
                "Writing 2 trips",
                Some(&counter(Some(2), 2, 0)),
                Duration::from_secs(4)
            ),
            "Writing 2 trips… 2/2, 0:04"
        );
    }

    #[test]
    fn us116_sizes_and_times_are_read_at_a_glance() {
        assert_eq!(size(999), "999 B");
        assert_eq!(size(1_500), "1.5 kB");
        assert_eq!(size(41_234_567), "41.2 MB");
        assert_eq!(size(3_000_000_000), "3.0 GB");
        assert_eq!(clock(Duration::from_secs(9)), "0:09");
        assert_eq!(clock(Duration::from_secs(3_725)), "1:02:05");
    }

    #[test]
    fn us116_a_silent_progress_writes_nothing_and_keeps_counting_harmless() {
        let progress = Progress::silent();
        progress.advance(10);
        progress.step("A step");
        progress.count("things", None);
        progress.advance(10);
        progress.finish();
    }
}
