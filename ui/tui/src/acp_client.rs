//! A single ACP v1 turn over a user-selected subprocess's stdio.
use std::{io::Write, process::Stdio, time::Duration};

use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{ChildStdin, ChildStdout, Command},
    time::timeout,
};

struct Client {
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    session: Option<String>,
    streamed: bool,
}

impl Client {
    async fn send(&mut self, message: Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(&message)?;
        bytes.push(b'\n');
        self.input.write_all(&bytes).await?;
        Ok(())
    }

    async fn call(&mut self, id: u32, method: &str, params: Value) -> Result<Value> {
        self.send(json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}))
            .await?;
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
                } else if name == "session/update"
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
                        let mut out = std::io::stdout().lock();
                        out.write_all(text.as_bytes())?;
                        out.flush()?;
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
                3,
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
                std::io::stdout().write_all(text.as_bytes())?;
            }
        }
        Ok(())
    }
}

#[tokio::main(flavor = "current_thread")]
pub(crate) async fn run(program: &str, args: &[String], prompt: &str) -> Result<()> {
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
        output: BufReader::new(child.stdout.take().context("missing agent stdout")?).lines(),
        session: None,
        streamed: false,
    };
    let result = tokio::select! {
        result = client.turn(prompt) => result,
        signal = tokio::signal::ctrl_c() => {
            if let Some(sid) = &client.session {
                let cancel = json!({"jsonrpc":"2.0", "method":"session/cancel", "params":{"sessionId":sid}});
                let _ = timeout(Duration::from_secs(1), client.send(cancel)).await;
            }
            signal.context("cannot listen for Ctrl+C").and(Err(anyhow::anyhow!("ACP turn cancelled")))
        }
    };
    drop(client.input);
    let exit = timeout(Duration::from_secs(1), child.wait()).await;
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
