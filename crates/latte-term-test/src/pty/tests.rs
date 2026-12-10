use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;

use super::{PtyOptions, PtySession, assert_process_group_gone, wait_until};

/// Name of [`sleeper_helper`] inside this crate's unit-test binary.
const SLEEPER_HELPER_TEST: &str = "pty::tests::sleeper_helper";
/// Environment variable that turns [`sleeper_helper`] into a disposable long-running process.
const SLEEPER_PID_FILE: &str = "LATTE_TERM_TEST_SLEEPER_PID_FILE";
/// Environment variable that makes [`sleeper_helper`] leave its process group before sleeping.
const SLEEPER_ESCAPE_GROUP: &str = "LATTE_TERM_TEST_SLEEPER_ESCAPE_GROUP";

/// Re-executed by the teardown tests below as a disposable descendant process.
///
/// It does nothing in a normal test run. When [`SLEEPER_PID_FILE`] is set it leaves its process
/// group, publishes its pid, and sleeps until the test kills it.
#[test]
fn sleeper_helper() {
    let Some(pid_file) = std::env::var_os(SLEEPER_PID_FILE) else {
        return;
    };
    if std::env::var_os(SLEEPER_ESCAPE_GROUP).is_some() {
        let _ = nix::unistd::setsid();
    }
    let _ = fs::write(pid_file, std::process::id().to_string());
    thread::sleep(Duration::from_secs(60));
}

/// Spawns `/bin/sh` running `script` with the test binary as `$0`, inside a `10x40` PTY.
fn spawn_script(script: &str, env: &[(&str, String)]) -> PtySession {
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", script])
        .arg(std::env::current_exe().expect("test binary path"));
    for (key, value) in env {
        command.env(key, value);
    }
    PtySession::spawn_with_size(command, 10, 40).expect("spawn sh pty")
}

/// Returns the shell command that runs [`sleeper_helper`] as a background job, plus the
/// environment the helper needs.
fn sleeper_job(pid_file: &Path, escape_group: bool) -> (String, Vec<(&'static str, String)>) {
    let mut env = vec![(SLEEPER_PID_FILE, pid_file.display().to_string())];
    if escape_group {
        env.push((SLEEPER_ESCAPE_GROUP, "1".to_owned()));
    }
    (
        format!("\"$0\" --exact {SLEEPER_HELPER_TEST} --test-threads=1 &"),
        env,
    )
}

fn temp_pid_file(name: &str) -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join(name);
    (temp, path)
}

/// Waits until the helper has published its pid, which it does only after leaving the group.
fn wait_for_pid_file(path: &Path, timeout: Duration) -> Pid {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(text) = fs::read_to_string(path)
            && let Ok(pid) = text.trim().parse::<i32>()
        {
            return Pid::from_raw(pid);
        }
        assert!(
            Instant::now() < deadline,
            "pid file {} was never written",
            path.display()
        );
        thread::sleep(Duration::from_millis(15));
    }
}

fn wait_for_process_exit(pid: Pid, timeout: Duration) -> bool {
    wait_until(timeout, || matches!(kill(pid, None), Err(Errno::ESRCH)))
}

#[test]
fn finish_reaps_lingering_descendants_instead_of_blocking_on_the_slave() {
    let (_temp, pid_file) = temp_pid_file("lingering.pid");
    let script = format!(
        "sleep 6 & echo $! > '{}'; printf EXITING",
        pid_file.display()
    );
    let session = spawn_script(&script, &[]);
    let pgid = session.process_group();
    assert!(session.wait_for_output(b"EXITING", Duration::from_secs(5)));
    let sleeper = wait_for_pid_file(&pid_file, Duration::from_secs(5));

    // A sleeper in the child's group keeps the slave open: waiting for EOF would block on it.
    let started = Instant::now();
    let report = session
        .finish(Duration::from_secs(5))
        .expect("child exited");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(4),
        "finish blocked {elapsed:?} on a lingering descendant"
    );

    assert!(report.status.success());
    assert!(report.cleanup.process_group_reaped);
    assert!(
        report.cleanup.forced_termination,
        "the lingering sleeper must be killed"
    );
    assert!(
        report.reached_eof,
        "the slave must be released once the sleeper is gone"
    );
    assert!(
        wait_for_process_exit(sleeper, Duration::from_secs(3)),
        "sleeper {sleeper} survived teardown"
    );
    assert_process_group_gone(pgid, Duration::from_secs(3));
}

#[test]
fn finish_stops_draining_when_an_escaped_process_keeps_the_slave_open() {
    let (_temp, pid_file) = temp_pid_file("escaped.pid");
    let (job, env) = sleeper_job(&pid_file, true);
    let session = spawn_script(&format!("{job} printf ESCAPING"), &env);
    let pgid = session.process_group();
    assert!(
        session.wait_for_output(b"ESCAPING", Duration::from_secs(5)),
        "{}",
        session.screen().frame_dump()
    );
    let escaped = wait_for_pid_file(&pid_file, Duration::from_secs(5));

    let started = Instant::now();
    let report = session.finish(Duration::from_secs(5));
    // The helper left the child's process group, so teardown cannot reap it: clean it up here.
    let _ = kill(escaped, Signal::SIGKILL);
    let report = report.expect("child exited");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(4),
        "finish blocked {elapsed:?} on a process outside the child's process group"
    );

    assert!(report.status.success());
    assert!(report.cleanup.process_group_reaped);
    assert!(
        !report.reached_eof,
        "EOF is unreachable while a process outside the group holds the slave"
    );
    assert!(
        report.cleanup.pty_closed,
        "the master must be closed even when the drain was stopped early"
    );
    assert_process_group_gone(pgid, Duration::from_secs(3));
}

#[test]
fn drop_returns_promptly_when_an_escaped_process_keeps_the_slave_open() {
    let (_temp, pid_file) = temp_pid_file("escaped-drop.pid");
    let (job, env) = sleeper_job(&pid_file, true);
    let session = spawn_script(&format!("{job} printf ESCAPING_DROP; sleep 30"), &env);
    let pgid = session.process_group();
    assert!(session.wait_for_output(b"ESCAPING_DROP", Duration::from_secs(5)));
    let escaped = wait_for_pid_file(&pid_file, Duration::from_secs(5));

    // The leader is still running, so `Drop` takes the forced-termination path.
    let started = Instant::now();
    drop(session);
    let _ = kill(escaped, Signal::SIGKILL);
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(5),
        "Drop blocked {elapsed:?} on a process outside the child's process group"
    );
    assert_process_group_gone(pgid, Duration::from_secs(3));
}

/// Parses the descriptor numbers printed by `ls -1 /dev/fd`.
fn listed_descriptors(output: &[u8]) -> BTreeSet<u32> {
    String::from_utf8_lossy(output)
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

#[test]
fn spawned_child_inherits_only_the_pty_stdio() {
    // `exec` replaces the shell, so the listing shows `ls` itself plus whatever leaked in. Shells
    // keep private descriptors of their own, which is why a plain child is the baseline.
    const PROBE: &str = "exec ls -1 /dev/fd";
    let control = Command::new("/bin/sh")
        .args(["-c", PROBE])
        .output()
        .expect("control probe");
    assert!(control.status.success());
    let baseline = listed_descriptors(&control.stdout);

    let session = spawn_script(PROBE, &[]);
    let report = session.finish(Duration::from_secs(5)).expect("probe exits");
    assert!(report.status.success());
    let child = listed_descriptors(&report.output);

    let leaked: Vec<u32> = child.difference(&baseline).copied().collect();
    assert!(
        leaked.is_empty(),
        "child inherited descriptors {leaked:?}:\n{}",
        String::from_utf8_lossy(&report.output)
    );
}

#[test]
fn isolate_tty_can_be_disabled_for_programs_that_never_open_dev_tty() {
    let options = PtyOptions {
        isolate_tty: false,
        ..PtyOptions::default()
    };
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "printf NO_ISOLATION"]);
    let session = PtySession::spawn_with_options(command, options).expect("spawn sh pty");
    assert!(session.wait_for_output(b"NO_ISOLATION", Duration::from_secs(5)));
    let report = session.finish(Duration::from_secs(5)).expect("clean exit");
    assert!(report.reached_eof);
    assert!(report.cleanup.pty_closed);
}

#[test]
fn wait_for_screen_predicate_may_read_the_session() {
    let session = spawn_script("printf READY_REENTRANT; sleep 30", &[]);
    // Reading the session from inside the predicate must not deadlock against the wait itself.
    let matched = session.wait_for_screen(Duration::from_secs(5), |screen| {
        screen.contains("READY_REENTRANT")
            && session.screen().size() == (10, 40)
            && session.output().windows(5).any(|window| window == b"READY")
    });
    assert!(matched, "{}", session.screen().frame_dump());
}

#[test]
fn send_sigint_reaches_the_whole_process_group() {
    // A foreground child inherits the default `SIGINT` disposition from its non-interactive shell.
    let mut session = spawn_script(
        "(printf SLEEPER_UP; exec sleep 8); printf UNREACHABLE_AFTER_SIGINT",
        &[],
    );
    let pgid = session.process_group();
    assert!(session.wait_for_output(b"SLEEPER_UP", Duration::from_secs(5)));

    session.send_sigint().expect("send SIGINT");
    assert!(
        wait_until(Duration::from_secs(5), || {
            !session.is_running().expect("poll child")
        }),
        "shell did not exit after SIGINT"
    );

    // Only a group-wide signal also reaches the sleeper: teardown then finds nothing left to kill.
    let started = Instant::now();
    let report = session
        .finish(Duration::from_secs(5))
        .expect("child exited");
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "the sleeper survived SIGINT and kept the slave open"
    );
    assert!(
        !report.cleanup.forced_termination,
        "teardown had to kill a process SIGINT should have reached"
    );
    assert_process_group_gone(pgid, Duration::from_secs(3));
}

#[test]
fn pty_session_drives_io_resize_modes_and_reaps_descendant_process_group() {
    // Invalid dimensions fail closed before spawning.
    let zero_err = PtySession::spawn_with_size(Command::new("/bin/sh"), 0, 80)
        .err()
        .expect("zero rows must fail");
    assert_eq!(zero_err.kind(), std::io::ErrorKind::InvalidInput);

    // 1. Clean interactive PTY exit exercising mouse, paste, resize, growth, and modes.
    // Use strictly POSIX `stty -echo` + `read -r` so Ubuntu's `/bin/sh` (`dash`) works identically.
    let mut cmd = Command::new("/bin/sh");
    cmd.args([
        "-c",
        "stty -echo; printf '\\033[?1049h\\033[?1000h\\033[>1uREADY_PTY'; \
         IFS= read -r _done; \
         printf '\\033[<u\\033[?1000l\\033[?1049l'",
    ]);
    let mut session = PtySession::spawn_with_options(
        cmd,
        PtyOptions {
            rows: 10,
            cols: 40,
            scrollback: 64,
            record_cast: true,
            ..PtyOptions::default()
        },
    )
    .expect("spawn sh pty");
    assert!(session.pid() > 0);
    assert!(session.wait_for_output(b"", Duration::from_millis(10)));
    assert!(session.wait_for_screen_text(&["READY_PTY"], &["MISSING"], Duration::from_secs(5)));
    assert!(!session.wait_for_screen_text(&["NEVER_VISIBLE"], &[], Duration::from_millis(25)));
    assert!(!session.wait_for_output(b"NEVER_BYTES", Duration::from_millis(25)));
    let current_len = session.output().len();
    assert!(!session.wait_for_growth(current_len + 100, Duration::from_millis(25)));
    assert!(session.is_running().expect("is_running"));

    // Exercise resize validation, live resize, paste, and all SGR mouse helpers.
    assert!(session.resize(0, 40).is_err());
    session.resize(12, 50).expect("resize pty");
    session.paste_bracketed("abc").expect("paste");
    session.click(1, 1).expect("click");
    session.double_click(1, 1).expect("double_click");
    session.drag(1, 1, 3, 1).expect("drag");
    session.alt_move(2, 2).expect("alt_move");
    session.alt_click(2, 2).expect("alt_click");
    session.scroll_up(2, 2).expect("scroll_up");
    session.scroll_down(2, 2).expect("scroll_down");
    assert!(!session.cast_events().is_empty());
    assert!(session.export_screen().contains("READY_PTY"));

    session.capture_pre_quit_screen();
    session.write(b"Q\n").expect("write quit line");
    let report = session.finish(Duration::from_secs(5)).expect("clean exit");
    assert!(report.status.success());
    assert!(report.modes.restored);
    assert!(report.cleanup.process_group_reaped);
    assert!(report.final_screen.contains("READY_PTY"));

    // 2. Default spawn + SIGINT + finish timeout forced termination path.
    let mut sleeper = Command::new("/bin/sh");
    sleeper.args(["-c", "trap '' INT; printf 'SLEEPING'; sleep 30"]);
    let timeout_session = PtySession::spawn(sleeper).expect("default spawn");
    let timeout_pgid = timeout_session.process_group();
    assert!(timeout_session.wait_for_output(b"SLEEPING", Duration::from_secs(5)));
    timeout_session.send_sigint().expect("send sigint");
    let timeout_err = timeout_session
        .finish(Duration::from_millis(50))
        .expect_err("sleeping child must time out");
    assert_eq!(timeout_err.kind(), std::io::ErrorKind::TimedOut);
    assert_process_group_gone(timeout_pgid, Duration::from_secs(3));

    // 3. Forced Drop teardown kills both direct child AND sleeping descendant in same pgid.
    let (temp, pid_file) = temp_pid_file("descendant.pid");
    let script = format!(
        "sleep 60 & echo $! > '{}'; printf DESCENDANT_READY; sleep 60",
        pid_file.display()
    );
    let session = spawn_script(&script, &[]);
    let pgid = session.process_group();
    assert!(session.wait_for_output(b"DESCENDANT_READY", Duration::from_secs(5)));
    let descendant = wait_for_pid_file(&pid_file, Duration::from_secs(5));
    drop(session);
    assert_process_group_gone(pgid, Duration::from_secs(3));
    assert!(
        wait_for_process_exit(descendant, Duration::from_secs(3)),
        "descendant {descendant} must be terminated on Drop"
    );
    drop(temp);
}
