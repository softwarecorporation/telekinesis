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

fn fake_exec(
    home: &std::path::Path,
    turns: usize,
    replies: Vec<Option<serde_json::Value>>,
) -> (std::process::Output, usize) {
    fake_exec_with_listing(home, turns, replies, &["404 Not Found"])
}

fn fake_exec_with_listing(
    home: &std::path::Path,
    turns: usize,
    replies: Vec<Option<serde_json::Value>>,
    listing_responses: &'static [&str],
) -> (std::process::Output, usize) {
    use serde_json::json;
    use std::io::{BufRead, BufReader, Read};
    use std::net::{TcpListener, TcpStream};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}/v1");
    let server = std::thread::spawn(move || {
        let mut requests = 0;
        let mut listings = 0;
        loop {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut request = String::new();
            while !request.ends_with("\r\n\r\n") {
                if reader.read_line(&mut request).unwrap() == 0 {
                    return (requests, listings);
                }
            }
            if request.starts_with("GET ") {
                let status = listing_responses[listings];
                listings += 1;
                let body = if status == "200 OK" {
                    r#"{"data":[{"id":"glm-5.3","reasoning":true,"capabilities":{"effort":{"supported":true}}}]}"#
                } else {
                    ""
                };
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
                continue;
            }
            let size = request
                .to_lowercase()
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            let mut body = vec![0; size];
            reader.read_exact(&mut body).unwrap();
            if listing_responses.contains(&"200 OK") {
                let chat: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(chat["reasoning_effort"], "low");
            }
            let delta = &replies[requests];
            requests += 1;
            let reason = match delta {
                Some(d) if d["tool_calls"].is_array() => Some("tool_calls"),
                Some(_) => Some("stop"),
                None => None,
            };
            let delta = delta
                .clone()
                .unwrap_or_else(|| json!({"content":"partial"}));
            let chunk = json!({
                "choices":[{"index":0,"delta":delta,"finish_reason":reason}],
                "usage":{"prompt_tokens":10,"completion_tokens":2}
            });
            let mut body = format!("data: {chunk}\n\n");
            if reason.is_some() {
                body.push_str("data: [DONE]\n\n");
            }
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    let output = Command::new(env!("CARGO_BIN_EXE_tk"))
        .env_clear()
        .env("HOME", home)
        .current_dir(home)
        .env("OPENAI_BASE_URL", url)
        .env("OPENAI_API_KEY", "local-test")
        .env("TK_EXEC_METRICS", "1")
        .env("TK_MAX_TURNS", turns.to_string())
        .args([
            "exec",
            "--json",
            "--provider",
            "openai",
            "--model",
            "glm-5.3",
        ])
        .args(["--effort", "low", "test"])
        .output()
        .unwrap();
    // Wake accept even when the client correctly skips the replay replies.
    drop(TcpStream::connect(addr).unwrap());
    let (requests, listings) = server.join().unwrap();
    assert_eq!(listings, listing_responses.len());
    (output, requests)
}

#[test]
fn exec_recovers_capabilities_only_after_transient_listing_errors() {
    for statuses in [
        &["500 Internal Server Error", "200 OK"][..],
        &["503 Service Unavailable\r\nRetry-After: 30"],
        &["501 Not Implemented"],
    ] {
        let home = tempfile::tempdir().unwrap();
        let (output, requests) = fake_exec_with_listing(
            home.path(),
            1,
            vec![Some(serde_json::json!({"content":"done"}))],
            statuses,
        );
        assert!(output.status.success(), "{output:?}");
        assert_eq!(requests, 1);
    }
}

#[test]
fn exec_does_not_replay_tools_after_unexpected_eof() {
    use serde_json::json;
    let home = tempfile::tempdir().unwrap();
    let append = |id: &str| {
        Some(json!({"tool_calls":[{
            "index":0, "id":id, "type":"function",
            "function":{"name":"bash", "arguments":json!({"command":"printf x >> actions"}).to_string()}
        }]}))
    };
    let (output, requests) = fake_exec(
        home.path(),
        2,
        vec![
            append("call_1"),
            None,
            None,
            None,
            append("call_2"),
            Some(json!({"content":"replayed"})),
        ],
    );
    assert_eq!(
        std::fs::read(home.path().join("actions")).unwrap(),
        b"x",
        "{output:?}"
    );
    assert_eq!(requests, 4, "{output:?}");
    assert_eq!(output.status.code(), Some(1));
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["ok"], false);
    assert_eq!(result["text"], "");
    assert_eq!(result["usage"]["tool_calls"], 1);
    assert!(result["error"].as_str().unwrap().contains("unexpected EOF"));
}

#[test]
fn exec_closes_managed_processes_on_success_and_turn_limit() {
    use serde_json::json;
    let tool = |name: &str, arguments: serde_json::Value| {
        Some(json!({"tool_calls":[{
            "index":0, "id":name, "type":"function",
            "function":{"name":name, "arguments":arguments.to_string()}
        }]}))
    };
    for finished in [true, false] {
        let home = tempfile::tempdir().unwrap();
        let mut replies = vec![
            tool(
                "exec",
                json!({
                    "action":"spawn", "program":"/bin/sh",
                    "args":["-c", "echo $$ > child.pid; exec sleep 10"]
                }),
            ),
            // Wait for the program to start before ending the turn.
            tool(
                "bash",
                json!({
                    "command":"while [ ! -s child.pid ]; do sleep 0.01; done; cp child.pid ready",
                    "timeout":3
                }),
            ),
        ];
        if finished {
            replies.push(Some(json!({"content":"finished"})));
        }
        let turns = replies.len();
        let (output, requests) = fake_exec(home.path(), turns, replies);
        assert_eq!(requests, turns, "{output:?}");
        assert_eq!(output.status.success(), finished, "{output:?}");
        let pid = std::fs::read_to_string(home.path().join("ready")).unwrap();
        let probe = Command::new("kill")
            .args(["-0", pid.trim()])
            .output()
            .unwrap();
        assert!(
            !probe.status.success(),
            "child {} outlived tk exec",
            pid.trim()
        );
    }
}

#[test]
fn exec_stops_repeated_calls_before_the_turn_limit() {
    use serde_json::json;
    let home = tempfile::tempdir().unwrap();
    let replies = (0..8)
        .map(|n| {
            Some(json!({"tool_calls":[{
                "index":0, "id":format!("call_{n}"), "type":"function",
                "function":{"name":"ls", "arguments":"{}"}
            }]}))
        })
        .collect();
    let (output, requests) = fake_exec(home.path(), 8, replies);
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(requests, 4);
    assert!(result["error"].as_str().unwrap().contains("ls"), "{result}");
    assert_eq!(result["usage"]["tool_calls"], 4);
}

#[test]
fn exec_requires_a_final_answer_after_tools() {
    use serde_json::json;
    let tool = |text: &str| {
        json!({"content":text, "tool_calls":[{
            "index":0, "id":"call_1", "type":"function",
            "function":{"name":"ls", "arguments":"{}"}
        }]})
    };
    for (first, last, expected) in [
        (tool(""), None, ""),
        (tool("Checking."), None, ""),
        (tool("Checking."), Some("  "), ""),
        (tool("Checking."), Some("42\n"), "42"),
    ] {
        let home = tempfile::tempdir().unwrap();
        let replies = std::iter::once(first)
            .chain(last.map(|text| json!({"content":text})))
            .map(Some)
            .collect::<Vec<_>>();
        let turns = replies.len();
        let (output, requests) = fake_exec(home.path(), turns, replies);
        assert_eq!(requests, turns);
        let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let success = !expected.is_empty();
        assert_eq!(
            output.status.code(),
            Some(if success { 0 } else { 1 }),
            "{output:?}"
        );
        assert_eq!(result["ok"], success, "{output:?}");
        assert_eq!(result["text"], expected);
        assert_eq!(result["usage"]["roles"][0]["requests"], turns, "{output:?}");
        assert_eq!(result["usage"]["roles"][0]["input_tokens"], turns * 10);
        assert_eq!(result["usage"]["tool_calls"], 1);
        if success {
            assert!(result["error"].is_null());
        } else {
            assert!(result["error"].as_str().unwrap().contains("final response"));
        }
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
