#![cfg(unix)]

use std::io::{pipe, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn prompt_error(args: &[&str], input: &[u8]) -> serde_json::Value {
    let (reader, mut writer) = pipe().unwrap();
    writer.write_all(input).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_tk"))
        .args(args)
        .args(["--provider", "missing-test-provider"])
        .stdin(reader)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Keep the writer open: argv prompts must not wait for data or EOF.
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("{args:?} blocked on stdin");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn idle_stdin_does_not_block_argv_validation() {
    for args in [&["--json", ""][..], &["exec", "--json", ""]] {
        assert_eq!(prompt_error(args, b"")["error"], "empty prompt");
    }
}

#[test]
fn mixed_prompts_report_json_failure() {
    for args in [&["--json", "hello"][..], &["exec", "--json", "hello"]] {
        let result = prompt_error(args, b"x");
        assert_eq!(result["ok"], false);
        assert_eq!(
            result["error"],
            "Provide a prompt as arguments or on stdin, not both"
        );
    }
}

#[test]
fn json_usage_errors_replace_help_but_keep_exit_code() {
    for args in [&["exec", "--json", "-", "hello"][..], &["--bad", "--json"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_tk"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["ok"], false);
        assert_eq!(
            String::from_utf8(output.stderr).unwrap().trim(),
            format!("error: {}", result["error"].as_str().unwrap())
        );
    }
}

#[test]
fn version_flags_after_separator_are_literal_prompt_words() {
    for flag in ["--version", "-v"] {
        let output = Command::new(env!("CARGO_BIN_EXE_tk"))
            .args(["--json", "-", "--", flag])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        let error: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(error["error"].as_str().unwrap().contains("Use - alone"));
    }
}

#[test]
fn literal_json_keeps_plain_usage_error() {
    for args in [
        ["exec", "-", "--", "--json"],
        ["exec", "--model", "--json", "--bad"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_tk"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.starts_with(b"telekinesis (tk)"));
    }
}

#[test]
fn json_reports_model_mode_initialization_failure() {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join(".telekinesis");
    std::fs::create_dir(&config).unwrap();
    let prefs = serde_json::json!({"plugins": {"model_mode": {
        "enabled": true,
        "main": {"provider": "missing-test-provider", "model": "test"}
    }}});
    std::fs::write(config.join("prefs.json"), prefs.to_string()).unwrap();
    for args in [&["exec", "--json", "hello"][..], &["--json", "hello"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_tk"))
            .env_clear()
            .env("HOME", home.path())
            .current_dir(home.path())
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            result,
            serde_json::json!({
                "ok": false, "text": "", "usage": null,
                "error": "model_mode.main: provider missing-test-provider is not configured"
            })
        );
    }
}
