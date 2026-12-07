//! Local Unix PTY driver with `/dev/tty` isolation, a stoppable streaming drain, and `killpg` teardown.

mod tty_detach;

use std::fs::File;
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::os::fd::AsFd as _;
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, poll};
use nix::pty::{Winsize, openpty};
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;

use crate::evidence::CleanupReceipt;
use crate::input;
use crate::modes::TerminalModesSummary;
use crate::screen::{DEFAULT_SCROLLBACK, TerminalEmulator, TerminalScreen};
use crate::visual::CastEvent;
use tty_detach::detach_from_controlling_terminal;

/// How long the drain thread blocks in `poll` before re-checking for a stop request.
const READER_POLL_INTERVAL_MILLIS: u16 = 50;

/// Grace period for a well-behaved process tree to reach EOF once the child has exited.
const EOF_GRACE: Duration = Duration::from_secs(1);

/// Upper bound on waiting for the drain thread to acknowledge a stop request.
const READER_STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// Time `SIGKILL`ed process-group members get to disappear before teardown reports failure.
const GROUP_REAP_TIMEOUT: Duration = Duration::from_secs(1);

/// Grace period between `SIGTERM` and `SIGKILL` during forced termination.
const TERMINATE_GRACE: Duration = Duration::from_secs(2);

/// Configuration options when launching a [`PtySession`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PtyOptions {
    /// Initial terminal height in rows.
    pub rows: u16,
    /// Initial terminal width in columns.
    pub cols: u16,
    /// Scrollback line capacity for the embedded VT100 parser.
    pub scrollback: usize,
    /// Whether to record asciicast v2 output/resize events during the session.
    pub record_cast: bool,
    /// Detach the test process from its controlling terminal so the spawned program cannot reach
    /// the caller's `/dev/tty`.
    ///
    /// Enabled by default. The first spawn changes the whole test process; see
    /// [`PtySession::spawn_with_options`]. Disable it only when the spawned program never opens
    /// `/dev/tty`, or when the test binary leads its own process group and cannot be detached.
    pub isolate_tty: bool,
}

impl Default for PtyOptions {
    fn default() -> Self {
        Self {
            rows: 30,
            cols: 120,
            scrollback: DEFAULT_SCROLLBACK,
            record_cast: false,
            isolate_tty: true,
        }
    }
}

/// Complete post-exit report returned by [`PtySession::finish`].
#[derive(Clone, Debug)]
pub struct PtyExitReport {
    /// Child process exit status.
    pub status: ExitStatus,
    /// All raw ANSI bytes captured before the drain thread stopped.
    pub output: Vec<u8>,
    /// Final representative TUI screen (captured prior to quit or `?1049l`).
    pub final_screen: TerminalScreen,
    /// Paired terminal-mode restoration summary.
    pub modes: TerminalModesSummary,
    /// Process and PTY teardown receipt.
    pub cleanup: CleanupReceipt,
    /// Recorded asciicast v2 events (empty unless `record_cast` was enabled).
    pub cast_events: Vec<CastEvent>,
    /// Whether the drain thread reached EOF, meaning every process had released the PTY slave.
    ///
    /// `false` means a process outside the child's process group still held the slave when
    /// teardown stopped waiting: output written after that point is lost, and that process keeps
    /// running because it is not part of the session's process group.
    pub reached_eof: bool,
}

struct SharedCapture {
    emulator: Mutex<TerminalEmulator>,
    changed: Condvar,
    /// Incremented under the emulator lock whenever the emulated terminal may have changed.
    generation: AtomicU64,
    /// Set by the session to ask the drain thread to stop reading.
    stop: AtomicBool,
    /// Set by the drain thread, under the emulator lock, once it has closed the PTY master.
    reader_done: AtomicBool,
}

impl SharedCapture {
    fn lock(&self) -> MutexGuard<'_, TerminalEmulator> {
        self.emulator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn process(&self, bytes: &[u8]) {
        let mut guard = self.lock();
        guard.process(bytes);
        self.generation.fetch_add(1, Ordering::Release);
        drop(guard);
        self.changed.notify_all();
    }

    /// Marks the drain as finished. Callers must have closed the PTY master first.
    fn finish(&self) {
        let mut guard = self.lock();
        guard.finish_recording();
        self.reader_done.store(true, Ordering::Release);
        drop(guard);
        self.changed.notify_all();
    }

    /// Waits for the drain thread to finish, returning `false` if `timeout` elapses first.
    fn wait_for_reader(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut guard = self.lock();
        while !self.reader_done.load(Ordering::Acquire) {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let waited = self
                .changed
                .wait_timeout(guard, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard = waited.0;
        }
        true
    }
}

/// Real POSIX PTY session hosting a compiled product binary in its own process group.
pub struct PtySession {
    input: Option<File>,
    capture: Arc<SharedCapture>,
    child: Option<Child>,
    reader: Option<JoinHandle<()>>,
    pid: u32,
    process_group: i32,
    forced_termination: bool,
    pre_quit_screen: Option<TerminalScreen>,
}

impl PtySession {
    /// Spawns `command` inside a default `30x120` PTY session.
    ///
    /// # Errors
    /// Returns an `io::Error` if PTY creation or child spawn fails.
    pub fn spawn(command: Command) -> io::Result<Self> {
        Self::spawn_with_options(command, PtyOptions::default())
    }

    /// Spawns `command` inside a `rows x cols` PTY session.
    ///
    /// # Errors
    /// Returns an `io::Error` if PTY creation or child spawn fails.
    pub fn spawn_with_size(command: Command, rows: u16, cols: u16) -> io::Result<Self> {
        Self::spawn_with_options(
            command,
            PtyOptions {
                rows,
                cols,
                ..PtyOptions::default()
            },
        )
    }

    /// Spawns `command` with explicit [`PtyOptions`].
    ///
    /// # `/dev/tty` isolation
    /// With [`PtyOptions::isolate_tty`] (the default) the first spawn in this process moves the
    /// *test binary* into a new session. That change is process-wide and irreversible: terminal
    /// generated signals such as Ctrl-C no longer reach the test binary afterwards. It is skipped
    /// when the process has no controlling terminal, as in CI. A per-child detachment would need
    /// `pre_exec`, which is `unsafe` and therefore outside this crate.
    ///
    /// # Errors
    /// Returns an `io::Error` if dimensions are zero, the process leads its own process group and
    /// cannot be detached, PTY allocation fails, or spawn fails.
    pub fn spawn_with_options(mut command: Command, options: PtyOptions) -> io::Result<Self> {
        if options.rows == 0 || options.cols == 0 {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "PTY rows and cols must be non-zero",
            ));
        }
        if options.isolate_tty {
            detach_from_controlling_terminal()?;
        }

        let winsize = Winsize {
            ws_row: options.rows,
            ws_col: options.cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pty = openpty(Some(&winsize), None).map_err(io::Error::from)?;
        // `openpty` does not set close-on-exec on every platform, and a descriptor that is still
        // open at spawn time is inherited by the whole child process tree. Hand over
        // close-on-exec duplicates and drop the originals so the child keeps only its stdio.
        let master = File::from(pty.master.try_clone()?);
        let input = master.try_clone()?;
        let slave_stdin = pty.slave.try_clone()?;
        let slave_stdout = pty.slave.try_clone()?;
        let slave_stderr = pty.slave.try_clone()?;
        drop(pty);

        command
            .stdin(Stdio::from(slave_stdin))
            .stdout(Stdio::from(slave_stdout))
            .stderr(Stdio::from(slave_stderr));
        command.process_group(0);
        let child = command.spawn()?;
        let pid = child.id();
        let process_group = i32::try_from(pid)
            .map_err(|_| io::Error::new(ErrorKind::InvalidData, "child pid overflows i32 pgid"))?;

        let mut emulator =
            TerminalEmulator::with_scrollback(options.rows, options.cols, options.scrollback);
        if options.record_cast {
            emulator.enable_recording();
        }
        let capture = Arc::new(SharedCapture {
            emulator: Mutex::new(emulator),
            changed: Condvar::new(),
            generation: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            reader_done: AtomicBool::new(false),
        });
        let reader_capture = Arc::clone(&capture);
        let reader = thread::spawn(move || drain_pty(master, &reader_capture));

        Ok(Self {
            input: Some(input),
            capture,
            child: Some(child),
            reader: Some(reader),
            pid,
            process_group,
            forced_termination: false,
            pre_quit_screen: None,
        })
    }

    /// Returns the child process ID.
    #[must_use]
    pub const fn pid(&self) -> u32 {
        self.pid
    }

    /// Returns the child's dedicated Unix process group ID.
    #[must_use]
    pub const fn process_group(&self) -> i32 {
        self.process_group
    }

    /// Writes raw bytes to the PTY slave input.
    ///
    /// # Errors
    /// Returns an `io::Error` if the PTY input handle is closed or writing fails.
    pub fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        let Some(input) = self.input.as_mut() else {
            return Err(io::Error::new(
                ErrorKind::BrokenPipe,
                "PTY input stream is closed",
            ));
        };
        input.write_all(bytes)?;
        input.flush()
    }

    /// Sends a bracketed-paste sequence containing `text`.
    ///
    /// # Errors
    /// Returns an `io::Error` if writing to the PTY fails.
    pub fn paste_bracketed(&mut self, text: &str) -> io::Result<()> {
        self.write(&input::bracketed_paste(text))
    }

    /// Sends an SGR 1006 left click at zero-based `(col, row)`.
    ///
    /// # Errors
    /// Returns an `io::Error` if writing to the PTY fails.
    pub fn click(&mut self, col: u16, row: u16) -> io::Result<()> {
        self.write(&input::sgr_mouse_click(col, row))
    }

    /// Sends an SGR 1006 double-click at zero-based `(col, row)`.
    ///
    /// # Errors
    /// Returns an `io::Error` if writing to the PTY fails.
    pub fn double_click(&mut self, col: u16, row: u16) -> io::Result<()> {
        self.write(&input::sgr_mouse_double_click(col, row))
    }

    /// Sends an SGR 1006 drag from `(start_col, start_row)` to `(end_col, end_row)`.
    ///
    /// # Errors
    /// Returns an `io::Error` if writing to the PTY fails.
    pub fn drag(
        &mut self,
        start_col: u16,
        start_row: u16,
        end_col: u16,
        end_row: u16,
    ) -> io::Result<()> {
        self.write(&input::sgr_mouse_drag(
            start_col, start_row, end_col, end_row,
        ))
    }

    /// Sends an SGR 1006 Alt-hover move at zero-based `(col, row)`.
    ///
    /// # Errors
    /// Returns an `io::Error` if writing to the PTY fails.
    pub fn alt_move(&mut self, col: u16, row: u16) -> io::Result<()> {
        self.write(&input::sgr_mouse_alt_move(col, row))
    }

    /// Sends an SGR 1006 Alt-click at zero-based `(col, row)`.
    ///
    /// # Errors
    /// Returns an `io::Error` if writing to the PTY fails.
    pub fn alt_click(&mut self, col: u16, row: u16) -> io::Result<()> {
        self.write(&input::sgr_mouse_alt_click(col, row))
    }

    /// Sends an SGR 1006 scroll-up wheel event at zero-based `(col, row)`.
    ///
    /// # Errors
    /// Returns an `io::Error` if writing to the PTY fails.
    pub fn scroll_up(&mut self, col: u16, row: u16) -> io::Result<()> {
        self.write(&input::sgr_mouse_scroll_up(col, row))
    }

    /// Sends an SGR 1006 scroll-down wheel event at zero-based `(col, row)`.
    ///
    /// # Errors
    /// Returns an `io::Error` if writing to the PTY fails.
    pub fn scroll_down(&mut self, col: u16, row: u16) -> io::Result<()> {
        self.write(&input::sgr_mouse_scroll_down(col, row))
    }

    /// Resizes the PTY and embedded VT screen to `rows x cols` while preserving `TerminalModes`,
    /// then notifies the child process group with `SIGWINCH`.
    ///
    /// # Errors
    /// Returns an `io::Error` if dimensions are zero, `stty` fails, or `SIGWINCH` fails.
    pub fn resize(&mut self, rows: u16, cols: u16) -> io::Result<()> {
        if rows == 0 || cols == 0 {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "PTY rows and cols must be non-zero",
            ));
        }
        {
            let mut guard = self.capture.lock();
            guard.resize(rows, cols);
            self.capture.generation.fetch_add(1, Ordering::Release);
        }
        self.capture.changed.notify_all();

        let Some(input) = self.input.as_ref() else {
            return Err(io::Error::new(
                ErrorKind::BrokenPipe,
                "PTY input stream is closed",
            ));
        };
        let status = Command::new("stty")
            .args(["rows", &rows.to_string(), "cols", &cols.to_string()])
            .stdin(Stdio::from(input.try_clone()?))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if !status.success() {
            return Err(io::Error::other(format!(
                "stty resize to {rows}x{cols} failed with {status}"
            )));
        }
        killpg(Pid::from_raw(self.process_group), Signal::SIGWINCH).map_err(io::Error::from)
    }

    /// Captures and stores the current live screen right before sending quit keys.
    pub fn capture_pre_quit_screen(&mut self) -> TerminalScreen {
        let snapshot = self.screen();
        self.pre_quit_screen = Some(snapshot.clone());
        snapshot
    }

    /// Returns a cloned snapshot of the current visible screen.
    #[must_use]
    pub fn screen(&self) -> TerminalScreen {
        self.capture.lock().screen()
    }

    /// Returns the best representative TUI screen (pre-quit snapshot, last alt-screen, or live).
    #[must_use]
    pub fn export_screen(&self) -> TerminalScreen {
        if let Some(snapshot) = &self.pre_quit_screen {
            return snapshot.clone();
        }
        self.capture.lock().export_screen()
    }

    /// Returns the current terminal-mode lifecycle summary.
    #[must_use]
    pub fn modes(&self) -> TerminalModesSummary {
        self.capture.lock().modes().summary()
    }

    /// Returns a copy of all raw terminal output bytes observed so far.
    #[must_use]
    pub fn output(&self) -> Vec<u8> {
        self.capture.lock().raw_bytes().to_vec()
    }

    /// Returns a copy of all recorded asciicast v2 events so far.
    #[must_use]
    pub fn cast_events(&self) -> Vec<CastEvent> {
        self.capture.lock().cast_events().to_vec()
    }

    /// Returns the current screen together with the generation it was taken at.
    fn snapshot(&self) -> (TerminalScreen, u64) {
        let guard = self.capture.lock();
        let generation = self.capture.generation.load(Ordering::Acquire);
        (guard.screen(), generation)
    }

    /// Waits until `predicate` matches the current visible screen or `timeout` elapses.
    ///
    /// The predicate runs without holding the emulator lock, so it may read the session again.
    pub fn wait_for_screen(
        &self,
        timeout: Duration,
        mut predicate: impl FnMut(&TerminalScreen) -> bool,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            let (snapshot, generation) = self.snapshot();
            if predicate(&snapshot) {
                return true;
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let mut guard = self.capture.lock();
            // The state moved on while the predicate ran: re-evaluate instead of waiting for a
            // wakeup that has already fired.
            if self.capture.generation.load(Ordering::Acquire) == generation {
                let waited = self
                    .capture
                    .changed
                    .wait_timeout(guard, remaining)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard = waited.0;
            }
            drop(guard);
        }
    }

    /// Waits until every marker in `present` is visible and every marker in `absent` is hidden.
    #[must_use]
    pub fn wait_for_screen_text(
        &self,
        present: &[&str],
        absent: &[&str],
        timeout: Duration,
    ) -> bool {
        self.wait_for_screen(timeout, |screen| {
            let text = screen.text();
            present.iter().all(|marker| text.contains(marker))
                && absent.iter().all(|marker| !text.contains(marker))
        })
    }

    /// Waits until raw byte sequence `needle` appears anywhere in captured PTY output.
    #[must_use]
    pub fn wait_for_output(&self, needle: &[u8], timeout: Duration) -> bool {
        if needle.is_empty() {
            return true;
        }
        let deadline = Instant::now() + timeout;
        let mut guard = self.capture.lock();
        loop {
            if guard
                .raw_bytes()
                .windows(needle.len())
                .any(|window| window == needle)
            {
                return true;
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let waited = self
                .capture
                .changed
                .wait_timeout(guard, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard = waited.0;
            if waited.1.timed_out() {
                return guard
                    .raw_bytes()
                    .windows(needle.len())
                    .any(|window| window == needle);
            }
        }
    }

    /// Waits until total raw output length exceeds `previous_len`.
    #[must_use]
    pub fn wait_for_growth(&self, previous_len: usize, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut guard = self.capture.lock();
        while guard.raw_bytes().len() <= previous_len {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let waited = self
                .capture
                .changed
                .wait_timeout(guard, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard = waited.0;
            if waited.1.timed_out() {
                return guard.raw_bytes().len() > previous_len;
            }
        }
        true
    }

    /// Returns `true` if the child process has not exited yet.
    ///
    /// # Errors
    /// Returns an `io::Error` if polling child status fails.
    pub fn is_running(&mut self) -> io::Result<bool> {
        let Some(child) = self.child.as_mut() else {
            return Ok(false);
        };
        Ok(child.try_wait()?.is_none())
    }

    /// Sends `SIGINT` to the child's process group, like a terminal delivering Ctrl-C to its
    /// foreground job.
    ///
    /// # Errors
    /// Returns an `io::Error` if delivering `SIGINT` fails.
    pub fn send_sigint(&self) -> io::Result<()> {
        killpg(Pid::from_raw(self.process_group), Signal::SIGINT).map_err(io::Error::from)
    }

    /// Waits for clean exit within `timeout`, drains the PTY, and returns a [`PtyExitReport`].
    ///
    /// Teardown is bounded: the child's process group is reaped before the drain thread is joined,
    /// and the thread is stopped if a process outside that group keeps the PTY open. See
    /// [`PtyExitReport::reached_eof`] for how that case is reported.
    ///
    /// If the child does not exit within `timeout`, terminates the entire process group before
    /// returning `io::ErrorKind::TimedOut`.
    ///
    /// # Errors
    /// Returns an `io::Error` on timeout or wait failure.
    pub fn finish(mut self, timeout: Duration) -> io::Result<PtyExitReport> {
        self.input.take();
        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Some(child) = self.child.as_mut() {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
            } else {
                return Err(io::Error::other("PTY child already reaped"));
            }
            if Instant::now() >= deadline {
                self.terminate_group();
                return Err(io::Error::new(
                    ErrorKind::TimedOut,
                    format!(
                        "PTY child exceeded {timeout:?}:\n{}",
                        self.export_screen().frame_dump()
                    ),
                ));
            }
            thread::sleep(Duration::from_millis(10));
        };
        self.child.take();
        let reached_eof = self.settle_reader(EOF_GRACE);
        let reaped = self.reap_lingering_group(GROUP_REAP_TIMEOUT);
        let final_screen = self.export_screen();
        let modes = self.modes();
        let output = self.output();
        let cast_events = self.cast_events();
        let pty_closed = self.capture.reader_done.load(Ordering::Acquire);
        let cleanup = CleanupReceipt {
            pid: self.pid,
            process_exited: true,
            returncode: status.code(),
            forced_termination: self.forced_termination,
            process_group_reaped: reaped,
            pty_closed,
        };
        Ok(PtyExitReport {
            status,
            output,
            final_screen,
            modes,
            cleanup,
            cast_events,
            reached_eof,
        })
    }

    /// Joins the drain thread within a bounded time and reports whether it reached EOF.
    ///
    /// The order is the safety property: the process group is gone before the thread is joined,
    /// and the thread is stoppable, so a process that keeps the slave open can only delay
    /// teardown, never hang it.
    fn settle_reader(&mut self, eof_grace: Duration) -> bool {
        if self.reader.is_none() {
            return true;
        }
        // A well-behaved process tree releases the slave as soon as it exits.
        if self.wait_for_reader(eof_grace) {
            return true;
        }
        // Something in the child's process group is still alive: kill it before waiting again.
        let _ = self.reap_lingering_group(GROUP_REAP_TIMEOUT);
        if self.wait_for_reader(EOF_GRACE) {
            return true;
        }
        // A process outside the child's process group still holds the slave. Stop reading instead
        // of blocking forever; that process is not part of the session and outlives it.
        self.capture.stop.store(true, Ordering::Release);
        let stopped = self.capture.wait_for_reader(READER_STOP_TIMEOUT);
        // A drain thread that ignores the stop request is detached instead of joined.
        if let Some(reader) = self.reader.take()
            && stopped
        {
            let _ = reader.join();
        }
        false
    }

    /// Waits up to `timeout` for the drain thread and joins it once it has finished.
    fn wait_for_reader(&mut self, timeout: Duration) -> bool {
        if !self.capture.wait_for_reader(timeout) {
            return false;
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        true
    }

    fn terminate_group(&mut self) {
        self.forced_termination = true;
        let group = Pid::from_raw(self.process_group);
        let _ = killpg(group, Signal::SIGTERM);
        let grace = Instant::now() + TERMINATE_GRACE;
        if let Some(child) = self.child.as_mut() {
            while Instant::now() < grace {
                if child.try_wait().ok().flatten().is_some() {
                    break;
                }
                thread::sleep(Duration::from_millis(15));
            }
            if child.try_wait().ok().flatten().is_none() {
                let _ = killpg(group, Signal::SIGKILL);
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        self.child.take();
        // Reap before joining the drain thread; see `settle_reader`.
        let _ = self.reap_lingering_group(GROUP_REAP_TIMEOUT);
        self.settle_reader(Duration::ZERO);
    }

    fn reap_lingering_group(&mut self, timeout: Duration) -> bool {
        let group = Pid::from_raw(self.process_group);
        if matches!(killpg(group, None), Err(Errno::ESRCH)) {
            return true;
        }
        self.forced_termination = true;
        let _ = killpg(group, Signal::SIGKILL);
        wait_until(timeout, || matches!(killpg(group, None), Err(Errno::ESRCH)))
    }
}

impl Drop for PtySession {
    fn drop(&mut self) {
        self.input.take();
        let needs_kill = self
            .child
            .as_mut()
            .and_then(|child| child.try_wait().ok())
            .is_some_and(|status| status.is_none());
        if needs_kill {
            self.terminate_group();
            return;
        }
        let _ = self.reap_lingering_group(GROUP_REAP_TIMEOUT);
        self.settle_reader(Duration::ZERO);
    }
}

enum Readiness {
    Data,
    Idle,
    Failed,
}

/// Blocks until the PTY master is readable or [`READER_POLL_INTERVAL_MILLIS`] elapses.
///
/// Bounding the block is what lets a stop request be noticed even while the slave stays silent.
fn wait_for_readable(master: &File) -> Readiness {
    let mut fds = [PollFd::new(master.as_fd(), PollFlags::POLLIN)];
    match poll(&mut fds, READER_POLL_INTERVAL_MILLIS) {
        // A hang-up also marks the descriptor readable; the following read reports it. Only a
        // reported `POLLIN` leads to a read: polling again is free, a blocking read is not.
        Ok(_) if fds[0].any().unwrap_or(false) => Readiness::Data,
        Ok(_) | Err(Errno::EINTR) => Readiness::Idle,
        Err(_) => Readiness::Failed,
    }
}

/// Reads the PTY master into `capture` until EOF, a read error, or a stop request.
///
/// The master is closed before the capture is marked finished, which is what makes the
/// `pty_closed` receipt truthful.
fn drain_pty(mut master: File, capture: &SharedCapture) {
    let mut buffer = [0_u8; 8192];
    while !capture.stop.load(Ordering::Acquire) {
        match wait_for_readable(&master) {
            Readiness::Idle => continue,
            Readiness::Failed => break,
            Readiness::Data => {}
        }
        let count = match master.read(&mut buffer) {
            // `0` means every slave descriptor is closed; retry transient interrupts.
            Ok(0) => break,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
            Ok(count) => count,
        };
        capture.process(&buffer[..count]);
    }
    drop(master);
    capture.finish();
}

/// Polls `predicate` until it returns `true` or `timeout` expires.
pub fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if predicate() {
            return true;
        }
        thread::sleep(Duration::from_millis(15));
    }
    predicate()
}

/// Asserts that every process in `pgid` has exited (`ESRCH`), issuing a fallback `SIGKILL` first
/// if anything survived past `timeout`.
///
/// # Panics
/// Panics if `pgid` is still alive after `timeout`.
pub fn assert_process_group_gone(pgid: i32, timeout: Duration) {
    let gone = wait_until(timeout, || {
        matches!(killpg(Pid::from_raw(pgid), None), Err(Errno::ESRCH))
    });
    if !gone {
        let _ = killpg(Pid::from_raw(pgid), Signal::SIGKILL);
    }
    assert!(gone, "process group {pgid} survived its terminal boundary");
}

#[cfg(test)]
mod tests;
