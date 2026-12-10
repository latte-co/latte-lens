use std::fs;
use std::path::Path;

use super::{create_isolated_temp_dir, file_uri};

// Only the pure helpers run on Windows; every browser test needs a `#!/bin/sh` stub.
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::time::{Duration, Instant};

#[cfg(unix)]
use super::{
    PngCapture, ThemePreset, export_screen_png, find_chrome_binary, screenshot_with_timeout,
};
#[cfg(unix)]
use crate::screen::TerminalScreen;

#[cfg(unix)]
const SHORT_TIMEOUT: Duration = Duration::from_millis(300);

/// Writes an executable `#!/bin/sh` stub and returns its path.
#[cfg(unix)]
fn chrome_stub(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;

    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write chrome stub");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod stub");
    path
}

/// Stub that writes the `--screenshot=` target and records every argument, one per line.
#[cfg(unix)]
fn capturing_stub(dir: &Path, capture: &Path) -> PathBuf {
    chrome_stub(
        dir,
        "fake-chrome-capture",
        &format!(
            "for arg in \"$@\"; do\n\
             \x20 case \"$arg\" in --screenshot=*) printf 'PNG' > \"${{arg#--screenshot=}}\" ;; esac\n\
             \x20 printf '%s\\n' \"$arg\" >> '{}'\n\
             done",
            capture.display()
        ),
    )
}

#[test]
fn page_uris_percent_encode_everything_but_uri_syntax() {
    // A space, a fragment separator, a query separator, a literal percent, and non-ASCII text all
    // change how a URL is read; none of them may reach Chrome unescaped.
    assert_eq!(
        file_uri("/tmp/a b#c?d%/\u{6846}\u{67b6}/frame.html", false),
        "file:///tmp/a%20b%23c%3Fd%25/%E6%A1%86%E6%9E%B6/frame.html"
    );
    assert_eq!(
        file_uri("/plain/frame.html", false),
        "file:///plain/frame.html"
    );

    // A backslash is a separator on Windows, not a character to escape, and a UNC share is the
    // authority of the URL.
    assert_eq!(
        file_uri(r"C:\Users\a b\frame.html", true),
        "file:///C:/Users/a%20b/frame.html"
    );
    assert_eq!(
        file_uri(r"\\server\share\frame.html", true),
        "file://server/share/frame.html"
    );
}

#[test]
fn isolated_temp_dir_is_private_and_unique() {
    let root = tempfile::tempdir().expect("tempdir");
    let first = create_isolated_temp_dir(root.path(), "probe").expect("first dir");
    let second = create_isolated_temp_dir(root.path(), "probe").expect("second dir");

    assert_ne!(first, second);
    for dir in [&first, &second] {
        assert!(dir.is_dir());
        assert!(dir.parent() == Some(root.path()));
        assert!(
            dir.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("probe-"))
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;

            let mode = fs::metadata(dir).expect("metadata").permissions().mode();
            assert_eq!(mode & 0o777, 0o700, "scratch directory must stay private");
        }

        fs::remove_dir_all(dir).expect("remove scratch dir");
    }
}

#[test]
fn isolated_temp_dir_reports_an_unusable_root() {
    assert!(create_isolated_temp_dir(Path::new("/nonexistent/latte-term-test"), "probe").is_err());
}

#[cfg(unix)]
#[test]
fn export_screen_png_executes_isolated_chrome_and_handles_failure() {
    let temp = tempfile::tempdir().expect("tempdir");
    let screen = TerminalScreen::from_bytes(b"PNG_TEST", 2, 16);

    // 1. Fake Chrome stub that extracts `--screenshot=<path>` and writes a dummy PNG file.
    let ok_stub = chrome_stub(
        temp.path(),
        "fake-chrome-ok",
        "for arg in \"$@\"; do\n\
         \x20 case \"$arg\" in --screenshot=*) out=${arg#--screenshot=}; printf 'PNG' > \"$out\" ;; esac\n\
         done\n\
         exit 0",
    );
    let png_out = temp.path().join("nested").join("shot.png");
    export_screen_png(
        &screen,
        &png_out,
        ThemePreset::LatteDark,
        Some("stub"),
        true,
        Some(&ok_stub),
    )
    .expect("stub png export succeeds");
    assert_eq!(fs::read(&png_out).expect("read png"), b"PNG");

    // 2. Failing Chrome stub returns an io::Error cleanly.
    let fail_stub = chrome_stub(temp.path(), "fake-chrome-fail", "echo boom >&2\nexit 1");
    let err = export_screen_png(
        &screen,
        &temp.path().join("fail.png"),
        ThemePreset::LatteDark,
        None,
        false,
        Some(&fail_stub),
    )
    .expect_err("failing chrome must return error");
    assert!(err.to_string().contains("boom"));
    let _ = find_chrome_binary(None);
}

#[cfg(unix)]
#[test]
fn png_export_percent_encodes_the_page_uri_and_passes_an_isolated_profile() {
    let temp = tempfile::tempdir().expect("tempdir");
    // Spaces, a fragment separator, and non-ASCII text all have to survive the `file://` URL.
    let scratch_root = temp.path().join("a b#c");
    fs::create_dir(&scratch_root).expect("create scratch root");
    let capture = temp.path().join("chrome-args.txt");
    let stub = capturing_stub(&scratch_root, &capture);
    let screen = TerminalScreen::from_bytes(b"URI_TEST", 2, 16);
    let png_out = temp.path().join("shot.png");

    screenshot_with_timeout(
        &screen,
        &PngCapture {
            output_path: &png_out,
            preset: ThemePreset::LatteDark,
            title: Some("stub"),
            window_chrome: true,
        },
        Some(&stub),
        Duration::from_secs(5),
        &scratch_root,
    )
    .expect("stub png export succeeds");

    assert_eq!(fs::read(&png_out).expect("read png"), b"PNG");
    let args: Vec<String> = fs::read_to_string(&capture)
        .expect("read captured args")
        .lines()
        .map(str::to_owned)
        .collect();
    let scratch_prefix = format!("file://{}/a%20b%23c/latte-term-png-", temp.path().display());
    let profile_prefix = format!("{}/a b#c/latte-term-png-", temp.path().display());

    let page_uri = args.last().expect("page URI is the final argument");
    assert!(
        page_uri.starts_with(&scratch_prefix) && page_uri.ends_with("/frame.html"),
        "page URI must be percent-encoded and inside the scratch directory: {page_uri}"
    );
    assert!(
        args.iter().any(|arg| {
            arg.strip_prefix("--user-data-dir=")
                .is_some_and(|profile| profile.starts_with(&profile_prefix))
        }),
        "Chrome must get a throwaway --user-data-dir inside the scratch directory: {args:?}"
    );
}

#[cfg(unix)]
#[test]
fn png_export_kills_a_hanging_chrome_and_removes_its_scratch_directory() {
    let temp = tempfile::tempdir().expect("tempdir");
    let scratch_root = temp.path().join("scratch");
    fs::create_dir(&scratch_root).expect("create scratch root");
    // `exec` makes `sleep` the process that gets killed, so nothing outlives the test.
    let hanging = chrome_stub(
        scratch_root.parent().unwrap(),
        "fake-chrome-hang",
        "exec sleep 30",
    );
    let screen = TerminalScreen::from_bytes(b"HANG_TEST", 2, 16);

    let started = Instant::now();
    let png_out = temp.path().join("hang.png");
    let err = screenshot_with_timeout(
        &screen,
        &PngCapture {
            output_path: &png_out,
            preset: ThemePreset::LatteDark,
            title: None,
            window_chrome: false,
        },
        Some(&hanging),
        SHORT_TIMEOUT,
        &scratch_root,
    )
    .expect_err("a hanging chrome must be killed");
    let elapsed = started.elapsed();

    assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
    assert!(
        elapsed < Duration::from_secs(10),
        "the export blocked for {elapsed:?}"
    );
    assert!(
        fs::read_dir(&scratch_root)
            .expect("scratch root")
            .next()
            .is_none(),
        "the scratch directory must be removed after a timeout"
    );
}

#[cfg(unix)]
#[test]
fn png_export_keeps_chrome_failures_bounded_and_cleans_up() {
    let temp = tempfile::tempdir().expect("tempdir");
    let scratch_root = temp.path().join("scratch");
    fs::create_dir(&scratch_root).expect("create scratch root");
    // Invalid UTF-8 right before the diagnostic: decoding it lossily must not cost the diagnostic.
    let noisy = chrome_stub(
        temp.path(),
        "fake-chrome-noisy",
        "head -c 4000 /dev/zero | tr '\\0' x >&2; printf '\\377\\376' >&2; echo boom >&2; exit 1",
    );
    let screen = TerminalScreen::from_bytes(b"NOISE_TEST", 2, 16);

    let png_out = temp.path().join("noisy.png");
    let err = screenshot_with_timeout(
        &screen,
        &PngCapture {
            output_path: &png_out,
            preset: ThemePreset::LatteDark,
            title: None,
            window_chrome: false,
        },
        Some(&noisy),
        Duration::from_secs(5),
        &scratch_root,
    )
    .expect_err("failing chrome must return error");

    let message = err.to_string();
    assert!(message.contains("boom"), "{message}");
    assert!(message.len() < 3000, "stderr must be bounded: {message}");
    assert!(
        fs::read_dir(&scratch_root)
            .expect("scratch root")
            .next()
            .is_none(),
        "the scratch directory must be removed after a failure"
    );
}
