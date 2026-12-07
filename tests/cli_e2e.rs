use std::{
    io::Write,
    process::{Command, Stdio},
};

#[test]
fn help_and_version_are_available_without_entering_the_tui() {
    let binary = env!("CARGO_BIN_EXE_latte-lens");
    let help = Command::new(binary).arg("--help").output().unwrap();
    assert!(help.status.success());
    let help = String::from_utf8_lossy(&help.stdout);
    assert!(help.contains("A repository viewer built for multi-agent terminals"));
    assert!(help.contains("[PATH]"));
    assert!(help.contains("ps"));
    assert!(!help.contains("hook"));

    let version = Command::new(binary).arg("--version").output().unwrap();
    assert!(version.status.success());
    assert_eq!(
        String::from_utf8_lossy(&version.stdout).trim(),
        concat!("latte-lens ", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn invalid_path_fails_before_terminal_initialization() {
    let binary = env!("CARGO_BIN_EXE_latte-lens");
    let missing = tempfile::tempdir().unwrap().path().join("missing");
    let output = Command::new(binary).arg(&missing).output().unwrap();

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot open"));
}

#[test]
fn typoed_path_suggests_similar_directory_entries() {
    let binary = env!("CARGO_BIN_EXE_latte-lens");
    let sandbox = tempfile::tempdir().expect("sandbox");
    std::fs::write(sandbox.path().join("AGENTS.md"), b"hello").expect("write");
    let output = Command::new(binary)
        .arg("AGENTS.md2")
        .current_dir(sandbox.path())
        .output()
        .expect("run latte-lens with a typoed path");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("cannot open AGENTS.md2"));
    assert!(stderr.contains("Did you mean 'AGENTS.md'?"));
    assert!(String::from_utf8_lossy(&output.stdout).is_empty());
}

#[test]
fn missing_parent_directory_is_reported_without_suggestions() {
    let binary = env!("CARGO_BIN_EXE_latte-lens");
    let sandbox = tempfile::tempdir().expect("sandbox");
    let output = Command::new(binary)
        .arg("no/such/dir/file.md")
        .current_dir(sandbox.path())
        .output()
        .expect("run latte-lens with a missing parent directory");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("no/such/dir/file.md does not exist"));
    assert!(stderr.contains("directory"));
    assert!(!stderr.contains("Did you mean"));
}

#[cfg(unix)]
#[test]
fn ps_reports_no_instances_in_an_isolated_runtime_dir() {
    let binary = env!("CARGO_BIN_EXE_latte-lens");
    let sandbox = tempfile::tempdir().expect("sandbox");
    let output = Command::new(binary)
        .arg("ps")
        .env("LATTE_LENS_RUNTIME_DIR", sandbox.path())
        .output()
        .expect("run latte-lens ps");

    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("no running instances"));
}

#[cfg(unix)]
#[test]
fn ps_json_reports_an_empty_document_without_instances() {
    let binary = env!("CARGO_BIN_EXE_latte-lens");
    let sandbox = tempfile::tempdir().expect("sandbox");
    let output = Command::new(binary)
        .arg("ps")
        .arg("--json")
        .env("LATTE_LENS_RUNTIME_DIR", sandbox.path())
        .output()
        .expect("run latte-lens ps --json");

    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "[]");
}

#[cfg(unix)]
#[test]
fn attach_with_a_missing_path_reports_the_lookup_failure() {
    let binary = env!("CARGO_BIN_EXE_latte-lens");
    let sandbox = tempfile::tempdir().expect("sandbox");
    let output = Command::new(binary)
        .args(["--attach", "definitely-missing-thing"])
        .env("LATTE_LENS_RUNTIME_DIR", sandbox.path())
        .output()
        .expect("run latte-lens --attach");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("cannot open definitely-missing-thing"));
    assert!(stderr.contains("does not exist"));
}

#[test]
fn legacy_hook_cli_exits_zero_silently_for_upgraded_agent_configs() {
    let binary = env!("CARGO_BIN_EXE_latte-lens");
    let cases: &[&[&str]] = &[
        &[
            "hook",
            "--observer",
            "anthropic/claude-code-hook",
            "--event",
            "UserPromptSubmit",
            "--workspace",
            "/tmp/example-workspace",
        ],
        &[
            "hook",
            "--observer",
            "anthropic/claude-code-hook",
            "--event",
            "PreToolUse",
            "--workspace",
            "/tmp/example-workspace",
        ],
        &[
            "hook",
            "--observer",
            "openai/codex-hook",
            "--event",
            "SessionStart",
            "--workspace",
            ".",
        ],
        &["hook", "--unexpected-legacy-flag"],
    ];

    for args in cases {
        let mut child = Command::new(binary)
            .args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn legacy hook compatibility command");
        if let Err(error) = child
            .stdin
            .take()
            .expect("stdin")
            .write_all(br#"{"session_id":"legacy","hook_event_name":"PreToolUse"}"#)
        {
            assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe);
        }
        let output = child.wait_with_output().expect("wait for legacy hook");
        assert!(
            output.status.success(),
            "legacy hook {:?} exited with {:?}: stderr={}",
            args,
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());
    }
}
