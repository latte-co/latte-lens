//! Local Unix PTY driver with `/dev/tty` isolation, `Condvar` streaming drain, and `killpg` teardown.

use std::fs::File;
use std::io::{self, Read as _, Write as _};
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Condvar, Mutex, Once};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::pty::{Winsize, openpty};
use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::{Pid, setsid};

use crate::evidence::CleanupReceipt;
use crate::input;
use crate::modes::TerminalModesSummary;
use crate::screen::{DEFAULT_SCROLLBACK, TerminalEmulator, TerminalScreen};
use crate::visual::CastEvent;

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
}

impl Default for PtyOptions {
    fn default() -> Self {
        Self {
            rows: 30,
            cols: 120,
            scrollback: DEFAULT_SCROLLBACK,
            record_cast: false,
        }
    }
}

/// Complete post-exit report returned by [`PtySession::finish`].
#[derive(Clone, Debug)]
pub struct PtyExitReport {
    /// Child process exit status.
    pub status: ExitStatus,
    /// All raw ANSI bytes captured before EOF.
    pub output: Vec<u8>,
    /// Final representative TUI screen (captured prior to quit or `?1049l`).
    pub final_screen: TerminalScreen,
    /// Paired terminal-mode restoration summary.
    pub modes: TerminalModesSummary,
    /// Process and PTY teardown receipt.
    pub cleanup: CleanupReceipt,
    /// Recorded asciicast v2 events (empty unless `record_cast` was enabled).
    pub cast_events: Vec<CastEvent>,
}

struct SharedCapture {
    emulator: Mutex<TerminalEmulator>,
    changed: Condvar,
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
    /// # Errors
    /// Returns an `io::Error` if dimensions are zero, PTY allocation fails, or spawn fails.
    pub fn spawn_with_options(mut command: Command, options: PtyOptions) -> io::Result<Self> {
        if options.rows == 0 || options.cols == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "PTY rows and cols must be non-zero",
            ));
        }
        static DETACH_HOST_TTY: Once = Once::new();
        // Detach the test process from any interactive caller's `/dev/tty` so Crossterm
        // queries the test PTY slave instead of the developer's terminal.
        DETACH_HOST_TTY.call_once(|| {
            let _ = setsid();
        });

        let winsize = Winsize {
            ws_row: options.rows,
            ws_col: options.cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pty = openpty(Some(&winsize), None).map_err(io::Error::from)?;
        let master = File::from(pty.master);
        let input = master.try_clone()?;
        let slave_stdout = pty.slave.try_clone()?;
        let slave_stderr = pty.slave.try_clone()?;
        command
            .stdin(Stdio::from(pty.slave))
            .stdout(Stdio::from(slave_stdout))
            .stderr(Stdio::from(slave_stderr));
        command.process_group(0);

        let child = command.spawn()?;
        let pid = child.id();
        let process_group = i32::try_from(pid).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "child pid overflows i32 pgid")
        })?;

        let mut emulator =
            TerminalEmulator::with_scrollback(options.rows, options.cols, options.scrollback);
        if options.record_cast {
            emulator.enable_recording();
        }
        let capture = Arc::new(SharedCapture {
            emulator: Mutex::new(emulator),
            changed: Condvar::new(),
        });
        let reader_capture = Arc::clone(&capture);
        let reader = thread::spawn(move || {
            let mut stream = master;
            let mut buffer = [0_u8; 8192];
            loop {
                match stream.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        let mut guard = reader_capture
                            .emulator
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard.process(&buffer[..count]);
                        drop(guard);
                        reader_capture.changed.notify_all();
                    }
                }
            }
            let mut guard = reader_capture
                .emulator
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.finish_recording();
            drop(guard);
            reader_capture.changed.notify_all();
        });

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
                io::ErrorKind::BrokenPipe,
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
                io::ErrorKind::InvalidInput,
                "PTY rows and cols must be non-zero",
            ));
        }
        {
            let mut guard = self
                .capture
                .emulator
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.resize(rows, cols);
        }
        self.capture.changed.notify_all();

        let Some(input) = self.input.as_ref() else {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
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
        self.capture
            .emulator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .screen()
    }

    /// Returns the best representative TUI screen (pre-quit snapshot, last alt-screen, or live).
    #[must_use]
    pub fn export_screen(&self) -> TerminalScreen {
        if let Some(snapshot) = &self.pre_quit_screen {
            return snapshot.clone();
        }
        self.capture
            .emulator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .export_screen()
    }

    /// Returns the current terminal-mode lifecycle summary.
    #[must_use]
    pub fn modes(&self) -> TerminalModesSummary {
        self.capture
            .emulator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .modes()
            .summary()
    }

    /// Returns a copy of all raw terminal output bytes observed so far.
    #[must_use]
    pub fn output(&self) -> Vec<u8> {
        self.capture
            .emulator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .raw_bytes()
            .to_vec()
    }

    /// Returns a copy of all recorded asciicast v2 events so far.
    #[must_use]
    pub fn cast_events(&self) -> Vec<CastEvent> {
        self.capture
            .emulator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .cast_events()
            .to_vec()
    }

    /// Waits until `predicate` matches the current visible screen or `timeout` elapses.
    pub fn wait_for_screen(
        &self,
        timeout: Duration,
        mut predicate: impl FnMut(&TerminalScreen) -> bool,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        let mut guard = self
            .capture
            .emulator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            let snapshot = guard.screen();
            if predicate(&snapshot) {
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
                let final_snapshot = guard.screen();
                return predicate(&final_snapshot);
            }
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
        let mut guard = self
            .capture
            .emulator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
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
        let mut guard = self
            .capture
            .emulator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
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

    /// Sends `SIGINT` to the child process group.
    ///
    /// # Errors
    /// Returns an `io::Error` if delivering `SIGINT` fails.
    pub fn send_sigint(&self) -> io::Result<()> {
        kill(Pid::from_raw(self.process_group), Signal::SIGINT).map_err(io::Error::from)
    }

    /// Waits for clean exit within `timeout`, drains to EOF, and returns a [`PtyExitReport`].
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
                    io::ErrorKind::TimedOut,
                    format!(
                        "PTY child exceeded {timeout:?}:\n{}",
                        self.export_screen().frame_dump()
                    ),
                ));
            }
            thread::sleep(Duration::from_millis(10));
        };
        self.child.take();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        let reaped = self.reap_lingering_group(Duration::from_secs(1));
        let final_screen = self.export_screen();
        let modes = self.modes();
        let output = self.output();
        let cast_events = self.cast_events();
        let cleanup = CleanupReceipt {
            pid: self.pid,
            process_exited: true,
            returncode: status.code(),
            forced_termination: self.forced_termination,
            process_group_reaped: reaped,
            pty_closed: true,
        };
        Ok(PtyExitReport {
            status,
            output,
            final_screen,
            modes,
            cleanup,
            cast_events,
        })
    }

    fn terminate_group(&mut self) {
        self.forced_termination = true;
        let group = Pid::from_raw(self.process_group);
        let _ = killpg(group, Signal::SIGTERM);
        let grace = Instant::now() + Duration::from_secs(2);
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
        let _ = self.reap_lingering_group(Duration::from_secs(1));
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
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
        let _ = self.reap_lingering_group(Duration::from_secs(1));
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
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
