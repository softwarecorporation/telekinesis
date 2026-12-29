//! A single ACP v1 turn over a user-selected subprocess's stdio.
use std::{io::Cursor, process::Stdio, time::Duration};

use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{ChildStdin, ChildStdout, Command},
    time::{timeout, timeout_at, Instant},
};

const PROMPT_ID: u32 = 3;

struct Client {
    input: ChildStdin,
    pending: Cursor<Vec<u8>>,
    output: Lines<BufReader<ChildStdout>>,
    stdout: tokio::io::Stdout,
    session: Option<String>,
    streamed: bool,
}

impl Client {
    async fn print(&mut self, text: &str) -> Result<()> {
        self.stdout.write_all(text.as_bytes()).await?;
        self.stdout.flush().await?;
        Ok(())
    }

    async fn send(&mut self, message: Value) -> Result<()> {
        // SIGINT drops the turn future. Resume its frame at the saved offset
        // before writing session/cancel, under the same cancellation timeout.
        self.input.write_all_buf(&mut self.pending).await?;
        let mut bytes = serde_json::to_vec(&message)?;
        bytes.push(b'\n');
        self.pending = Cursor::new(bytes);
        self.input.write_all_buf(&mut self.pending).await?;
        self.pending = Cursor::default();
        Ok(())
    }

    async fn call(&mut self, id: u32, method: &str, params: Value) -> Result<Value> {
        self.send(json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}))
            .await?;
        self.response(id, method, true).await
    }

    async fn response(&mut self, id: u32, method: &str, stream: bool) -> Result<Value> {
        loop {
            let line = self
                .output
                .next_line()
                .await?
                .with_context(|| format!("agent closed stdout during {method}"))?;
            let msg: Value = serde_json::from_str(&line).context("invalid ACP JSON")?;
            ensure!(msg["jsonrpc"] == "2.0", "invalid ACP JSON-RPC version");
            if let Some(name) = msg["method"].as_str() {
                if let Some(request_id) = msg.get("id") {
                    let reply = if name == "session/request_permission" {
                        json!({"jsonrpc":"2.0", "id":request_id, "result":{"outcome":{"outcome":"cancelled"}}})
                    } else {
                        json!({"jsonrpc":"2.0", "id":request_id, "error":{"code":-32601,"message":"Method not found"}})
                    };
                    self.send(reply).await?;
                } else if stream
                    && name == "session/update"
                    && self.session.is_some()
                    && msg["params"]["sessionId"].as_str() == self.session.as_deref()
                {
                    let update = &msg["params"]["update"];
                    if update["sessionUpdate"] == "agent_message_chunk"
                        && update["content"]["type"] == "text"
                    {
                        let text = update["content"]["text"]
                            .as_str()
                            .context("missing ACP chunk text")?;
                        self.print(text).await?;
                        self.streamed |= !text.is_empty();
                    }
                }
                continue;
            }
            ensure!(msg["id"] == id, "unexpected response id during {method}");
            if let Some(error) = msg.get("error") {
                bail!("{method} failed ({}): {}", error["code"], error["message"]);
            }
            return msg.get("result").cloned().context("missing ACP result");
        }
    }

    async fn turn(&mut self, prompt: &str) -> Result<()> {
        let init = self
            .call(
                1,
                "initialize",
                json!({
                    "protocolVersion":1, "clientCapabilities":{},
                    "clientInfo":{"name":"telekinesis","version":env!("CARGO_PKG_VERSION")}
                }),
            )
            .await?;
        ensure!(
            init["protocolVersion"] == 1,
            "expected ACP protocol version 1"
        );
        let session = self
            .call(
                2,
                "session/new",
                json!({
                    "cwd":std::env::current_dir()?, "mcpServers":[]
                }),
            )
            .await?;
        let sid = session["sessionId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("missing ACP sessionId")?;
        self.session = Some(sid.to_owned());
        // The original tk host takes a plain string and returns final content.
        let legacy =
            init["serverInfo"]["name"] == "telekinesis" && init.get("agentCapabilities").is_none();
        let content = if legacy {
            json!(prompt)
        } else {
            json!([{"type":"text", "text":prompt}])
        };
        let result = self
            .call(
                PROMPT_ID,
                "session/prompt",
                json!({"sessionId":sid, "prompt":content}),
            )
            .await?;
        if let Some(reason) = result.get("stopReason") {
            ensure!(reason == "end_turn", "ACP turn stopped: {reason}");
        } else {
            ensure!(
                legacy && result["content"].is_string(),
                "missing ACP stopReason"
            );
        }
        if legacy && !self.streamed {
            if let Some(text) = result["content"].as_str() {
                self.print(text).await?;
            }
        }
        Ok(())
    }
}

pub(crate) fn run(program: &str, args: &[String], prompt: &str) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(run_turn(program, args, prompt));
    // Tokio writes stdout on a blocking worker. The one-shot CLI must not join
    // that worker on cancellation if the pipe reader has stopped consuming.
    runtime.shutdown_background();
    result
}

async fn run_turn(program: &str, args: &[String], prompt: &str) -> Result<()> {
    let mut command = Command::new(program);
    // Let tk receive terminal SIGINT first so the agent can read session/cancel.
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("cannot start ACP agent {program}"))?;
    #[cfg(unix)]
    let group = child
        .id()
        .and_then(|id| rustix::process::Pid::from_raw(id as i32))
        .context("missing ACP process group")?;
    let mut client = Client {
        input: child.stdin.take().context("missing agent stdin")?,
        pending: Cursor::default(),
        output: BufReader::new(child.stdout.take().context("missing agent stdout")?).lines(),
        stdout: tokio::io::stdout(),
        session: None,
        streamed: false,
    };
    let mut cancelling = false;
    let result = tokio::select! {
        result = client.turn(prompt) => result,
        signal = tokio::signal::ctrl_c() => {
            if let Some(sid) = &client.session {
                let cancel = json!({"jsonrpc":"2.0", "method":"session/cancel", "params":{"sessionId":sid}});
                cancelling = matches!(timeout(Duration::from_secs(1), client.send(cancel)).await, Ok(Ok(())));
            }
            signal.context("cannot listen for Ctrl+C").and(Err(anyhow::anyhow!("ACP turn cancelled")))
        }
    };
    let deadline = Instant::now() + Duration::from_secs(1);
    if cancelling {
        // Keep the protocol live for tool cleanup, discarding late output.
        let _ = timeout_at(
            deadline,
            client.response(PROMPT_ID, "session/prompt", false),
        )
        .await;
    }
    drop(client.input);
    let exit = timeout_at(deadline, child.wait()).await;
    // A cancelled agent can exit on EOF without stopping its tools.
    #[cfg(unix)]
    if result.is_err() || !matches!(&exit, Ok(Ok(status)) if status.success()) {
        use rustix::process::{kill_process_group, Signal};
        if let Err(error) = kill_process_group(group, Signal::KILL) {
            if error != rustix::io::Errno::SRCH {
                eprintln!("cannot stop ACP process group: {error}");
            }
        }
    }
    match exit {
        Ok(status) => {
            result?;
            let status = status?;
            ensure!(status.success(), "ACP agent exited with {status}");
        }
        Err(_) => {
            child.kill().await?;
            result?;
        }
    }
    Ok(())
}
