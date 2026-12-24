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
