//! Optional, trusted Pi JavaScript extensions in a separately installed Bun process.
//! Rotary still owns tool scheduling, policy, approval and the conversation loop.

use anyhow::{bail, Context, Result};
use parking_lot::Mutex;
use rx4::agent::{ToolDefinition, ToolEffect, ToolResult};
use rx4::{Agent, HookDecision, HookEvent, HookRegistry};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Arc, Weak};
use std::time::Duration;

const MAX_FRAME: usize = 1024 * 1024;

/// No defaults enable JavaScript, install dependencies, or discover project code.
#[derive(Clone, Debug)]
pub struct RuntimeConfig {
    pub bun: PathBuf,
    /// Module exporting real TypeBox `Type` and `Value` (see pi-extensions/typebox.mjs).
    pub typebox_module: Option<PathBuf>,
    pub request_timeout: Duration,
}

type Reply = mpsc::SyncSender<Result<Value, String>>;
type SessionMessages = parking_lot::RwLock<Vec<rx4::provider::Message>>;
type AttachedSessions = Arc<Mutex<Vec<Weak<SessionMessages>>>>;

pub struct UiRequest {
    pub value: Value,
    pub respond: mpsc::SyncSender<Value>,
    pub deadline: std::time::Instant,
}

struct Bridge {
    requests: mpsc::SyncSender<(Vec<u8>, Reply)>,
    child: Arc<Mutex<Child>>,
    timeout: Duration,
    ui: Arc<Mutex<Option<mpsc::Sender<UiRequest>>>>,
    // Keep the embedded host on disk until Bun has finished loading it.
    _host: tempfile::NamedTempFile,
    _config: tempfile::NamedTempFile,
}

impl Bridge {
    fn start(config: &RuntimeConfig, cwd: &std::path::Path) -> Result<Self> {
        if config.request_timeout.is_zero() {
            bail!("Pi request_timeout must be nonzero");
        }
        let mut host = tempfile::Builder::new().suffix(".mjs").tempfile()?;
        host.write_all(include_bytes!("extension-host.mjs"))?;
        let bun_config = tempfile::Builder::new().suffix(".toml").tempfile()?;
        let mut config_argument = std::ffi::OsString::from("--config=");
        config_argument.push(bun_config.path());
        let mut child = Command::new(&config.bun)
            .arg("--no-install")
            .arg("--no-env-file")
            .arg(config_argument)
            .arg(host.path())
            .current_dir(cwd)
            .env("DO_NOT_TRACK", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .with_context(|| format!("start optional Pi Bun runtime {}", config.bun.display()))?;
        let mut input = child.stdin.take().context("Bun stdin missing")?;
        let output = child.stdout.take().context("Bun stdout missing")?;
        let child = Arc::new(Mutex::new(child));
        let ui: Arc<Mutex<Option<mpsc::Sender<UiRequest>>>> = Arc::new(Mutex::new(None));
        let worker_ui = ui.clone();
        let timeout = config.request_timeout;
        let (requests, queue) = mpsc::sync_channel::<(Vec<u8>, Reply)>(1);
        std::thread::spawn(move || {
            let mut reader = BufReader::new(output);
            while let Ok((frame, reply)) = queue.recv() {
                let deadline = std::time::Instant::now() + timeout;
                let response = (|| -> Result<Value> {
                    input.write_all(&frame)?;
                    input.flush()?;
                    loop {
                        let mut line = Vec::new();
                        reader
                            .by_ref()
                            .take((MAX_FRAME + 2) as u64)
                            .read_until(b'\n', &mut line)?;
                        if line.len() > MAX_FRAME + 1 || line.last() != Some(&b'\n') {
                            bail!("Pi IPC response missing, truncated, or exceeds 1 MiB");
                        }
                        let envelope: Value = serde_json::from_slice(&line)
                            .context("invalid Pi IPC JSON (plugin must not write raw stdout)")?;
                        if envelope["ui"].is_object() {
                            let (respond, response) = mpsc::sync_channel(1);
                            let sender = worker_ui.lock().clone().context("Pi UI unavailable")?;
                            sender
                                .send(UiRequest {
                                    value: envelope["ui"].clone(),
                                    respond,
                                    deadline,
                                })
                                .map_err(|_| anyhow::anyhow!("Pi UI disconnected"))?;
                            if envelope["ui"]["kind"] == "notify" {
                                continue;
                            }
                            let value =
                                response.recv_timeout(timeout).context("Pi UI timed out")?;
                            serde_json::to_writer(
                                &mut input,
                                &json!({"op":"ui_result", "value":value}),
                            )?;
                            input.write_all(b"\n")?;
                            input.flush()?;
                            continue;
                        }
                        if envelope["ok"] != true {
                            bail!(
                                "Pi extension failed: {}",
                                envelope["error"].as_str().unwrap_or("invalid response")
                            );
                        }
                        return Ok(envelope["value"].clone());
                    }
                })();
                let failed = response.is_err();
                let _ = reply.send(response.map_err(|error| error.to_string()));
                // Errors fail closed. Never risk pairing a late response with another request.
                if failed {
                    break;
                }
            }
        });
        Ok(Self {
            requests,
            child,
            timeout: config.request_timeout,
            ui,
            _host: host,
            _config: bun_config,
        })
    }

    fn request(&self, mut value: Value) -> Result<Value> {
        if value["context"].is_object() {
            value["context"]["hasUI"] = json!(self.ui.lock().is_some());
        }
        let mut frame = serde_json::to_vec(&value)?;
        if frame.len() > MAX_FRAME {
            bail!("Pi IPC request exceeds 1 MiB");
        }
        frame.push(b'\n');
        let (tx, rx) = mpsc::sync_channel(1);
        self.requests
            .try_send((frame, tx))
            .map_err(|_| anyhow::anyhow!("Pi runtime unavailable or busy"))?;
        match rx.recv_timeout(self.timeout) {
            Ok(Ok(value)) => Ok(value),
            outcome => {
                self.stop();
                match outcome {
                    Ok(Err(error)) => bail!("{error}"),
                    _ => bail!("Pi runtime response timed out or disconnected"),
                }
            }
        }
    }

    fn stop(&self) {
        let mut child = self.child.lock();
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Owns the process lifetime; hooks/tools become fail-closed after shutdown or Drop.
pub struct ExtensionRuntime {
    bridge: Arc<Bridge>,
    names: Vec<String>,
    commands: Vec<RegisteredCommand>,
    attached: AttachedSessions,
    session: Arc<parking_lot::RwLock<rx4::session::Session>>,
    cwd: PathBuf,
}

impl ExtensionRuntime {
    pub fn enable_ui(&self) -> mpsc::Receiver<UiRequest> {
        let (tx, rx) = mpsc::channel();
        *self.bridge.ui.lock() = Some(tx);
        rx
    }

    pub fn cancel_command(&self) {
        // The trusted external runtime has no cooperative cancellation contract.
        // Kill/reap it; hooks remain fail-closed until the next launch.
        self.bridge.stop();
    }

    pub fn start_command(
        &self,
        agent: &Agent,
        name: &str,
        args: &str,
    ) -> Result<mpsc::Receiver<Result<CommandEffects, String>>> {
        let identity = Arc::downgrade(&agent.messages_handle());
        if !self.commands.iter().any(|command| command.name == name)
            || !self
                .attached
                .lock()
                .iter()
                .any(|known| Weak::ptr_eq(known, &identity))
        {
            bail!("Pi command requires a registered command and attached permission hooks");
        }
        let request = json!({"op":"command", "name":name, "args":args,
            "context":session_context(&agent.session_handle(), &agent.workspace_root)});
        let bridge = self.bridge.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let result = bridge
                .request(request)
                .and_then(|value| Ok(serde_json::from_value(value)?));
            let _ = tx.send(result.map_err(|error| error.to_string()));
        });
        Ok(rx)
    }

    pub fn tool_names(&self) -> &[String] {
        &self.names
    }

    pub fn commands(&self) -> &[RegisteredCommand] {
        &self.commands
    }

    /// Invoke from an idle host, never from a model tool call. The caller retains the
    /// Agent lock until effects are committed, then submits any prompt normally.
    pub fn invoke_command(&self, agent: &Agent, name: &str, args: &str) -> Result<CommandEffects> {
        if !self.commands.iter().any(|command| command.name == name) {
            bail!("Unknown extension command: {name}");
        }
        let identity = Arc::downgrade(&agent.messages_handle());
        if !self
            .attached
            .lock()
            .iter()
            .any(|known| Weak::ptr_eq(known, &identity))
        {
            bail!("Pi command requires permission hooks attached to the executing Agent");
        }
        let session = agent.session_handle();
        let effects: CommandEffects = serde_json::from_value(self.bridge.request(json!({
            "op":"command", "name":name, "args":args,
            "context":session_context(&session, &agent.workspace_root)
        }))?)?;
        if let Some(name) = &effects.session_name {
            session.write().name.clone_from(name);
        }
        Ok(effects)
    }

    /// Append after host hooks. Call again only if the host replaced the hook registry.
    pub fn attach_hooks(&self, agent: &mut Agent) {
        self.attached
            .lock()
            .push(Arc::downgrade(&agent.messages_handle()));
        let bridge = Arc::clone(&self.bridge);
        let session = agent.session_handle();
        let cwd = agent.workspace_root.clone();
        agent
            .hooks
            .get_or_insert_with(HookRegistry::new)
            .add(move |event| {
                let HookEvent::BeforeTool { tool } = event else {
                    return HookDecision::Allow;
                };
                let input = match serde_json::from_str::<Value>(&tool.arguments) {
                    Ok(input) => input,
                    Err(error) => {
                        return HookDecision::Deny {
                            reason: format!("Pi tool arguments: {error}"),
                        }
                    }
                };
                let event = json!({"type":"tool_call", "toolCallId":tool.id,
                "toolName":rx4::agent::normalize_tool_name(&tool.name), "input":input});
                match bridge.request(
                    json!({"op":"event", "event":event, "context":session_context(&session, &cwd)}),
                ) {
                    Ok(result) if result["block"] == true => HookDecision::Deny {
                        reason: result["reason"]
                            .as_str()
                            .unwrap_or("Blocked by Pi extension")
                            .into(),
                    },
                    Ok(result) if result["input"] != input => HookDecision::ModifyArgs {
                        arguments: result["input"].to_string(),
                    },
                    Ok(_) => HookDecision::Allow,
                    Err(error) => HookDecision::Deny {
                        reason: error.to_string(),
                    },
                }
            });
    }

    /// Wait for async shutdown handlers, then always kill and reap the runtime.
    pub fn shutdown(&self) -> Result<()> {
        *self.bridge.ui.lock() = None;
        let result = self
            .bridge
            .request(json!({"op":"event", "event":{"type":"session_shutdown"},
            "context":session_context(&self.session, &self.cwd)}));
        self.bridge.stop();
        result.map(|_| ())
    }
}

impl Drop for ExtensionRuntime {
    fn drop(&mut self) {
        self.bridge.stop();
    }
}

#[derive(Deserialize)]
struct RegisteredTool {
    name: String,
    description: String,
    parameters: Value,
}

#[derive(Debug, Deserialize)]
pub struct RegisteredCommand {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CommandEffects {
    pub notifications: Vec<CommandNotification>,
    pub session_name: Option<String>,
    pub prompt: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandNotification {
    pub message: String,
    #[serde(rename = "type")]
    pub level: String,
}

#[derive(Deserialize)]
struct Registration {
    tools: Vec<RegisteredTool>,
    commands: Vec<RegisteredCommand>,
}

/// Install only explicit paths. Does not grant scope exceptions or modify approval policy.
pub fn install(
    agent: &mut Agent,
    paths: &[PathBuf],
    config: RuntimeConfig,
) -> Result<ExtensionRuntime> {
    if paths.is_empty() {
        bail!("Pi extensions require at least one explicit path");
    }
    let paths = paths
        .iter()
        .map(std::fs::canonicalize)
        .collect::<std::io::Result<Vec<_>>>()?;
    let types = config
        .typebox_module
        .as_ref()
        .map(std::fs::canonicalize)
        .transpose()?;
    let bridge = Arc::new(Bridge::start(&config, &agent.workspace_root)?);
    let registration: Registration = serde_json::from_value(
        bridge.request(json!({"op":"init", "paths":paths, "typeboxModule":types}))?,
    )?;
    for command in &registration.commands {
        if crate::slash::is_reserved_command(&command.name) {
            bail!(
                "Pi command conflicts with native command: /{}",
                command.name
            );
        }
    }
    let registered = registration.tools;
    for tool in &registered {
        if tool.name.is_empty()
            || rx4::agent::normalize_tool_name(&tool.name) != tool.name
            || agent.tools.contains(&tool.name)
        {
            bail!("Pi tool conflicts with native tool/alias: {}", tool.name);
        }
    }
    let runtime = ExtensionRuntime {
        bridge: Arc::clone(&bridge),
        names: registered.iter().map(|t| t.name.clone()).collect(),
        commands: registration.commands,
        attached: Arc::new(Mutex::new(Vec::new())),
        session: agent.session_handle(),
        cwd: agent.workspace_root.clone(),
    };
    bridge.request(json!({"op":"event", "event":{"type":"session_start"},
        "context":session_context(&runtime.session, &runtime.cwd)}))?;
    for tool in registered {
        let bridge = Arc::clone(&bridge);
        let attached = Arc::clone(&runtime.attached);
        let name = tool.name.clone();
        let definition = ToolDefinition::new_boxed(
            tool.name,
            tool.description,
            tool.parameters.to_string(),
            Box::new(move |ctx, args| {
            let bridge = Arc::clone(&bridge);
            let attached = Arc::clone(&attached);
            let name = name.clone();
            Box::pin(async move {
                let id = uuid::Uuid::new_v4().to_string();
                let cancellation = ctx.cancellation.clone();
                let running = Arc::clone(&bridge);
                let task = tokio::task::spawn_blocking(move || -> Result<Value> {
                    if ctx.cancellation.is_canceled() { bail!("Pi tool cancelled"); }
                    let session = ctx.session_messages.as_ref().context("Pi tool needs executing Agent session context")?;
                    let identity = Arc::downgrade(session);
                    if !attached.lock().iter().any(|known| Weak::ptr_eq(known, &identity)) {
                        bail!("Pi capability unavailable: custom tool execution requires permission hooks attached to the executing Agent");
                    }
                    let messages = session.read();
                    let context = messages_context(&messages, &ctx.workspace_root);
                    drop(messages);
                    bridge.request(json!({"op":"execute", "name":name, "input":serde_json::from_str::<Value>(&args)?,
                        "toolCallId":id, "context":context}))
                });
                let outcome = match cancellation.run(task).await {
                    Ok(outcome) => outcome,
                    Err(_) => {
                        running.stop();
                        return ToolResult::err("", "Pi tool cancelled; runtime stopped");
                    }
                };
                match outcome {
                    Ok(Ok(value)) => {
                        // Rotary's result is text-only; preserve Pi content and details together.
                        let text = value.to_string();
                        if value["isError"] == true { ToolResult::err("", text) } else { ToolResult::ok("", text) }
                    }
                    Ok(Err(error)) => ToolResult::err("", error.to_string()),
                    Err(error) => ToolResult::err("", format!("Pi worker failed: {error}")),
                }
            })
            }),
        ).with_effect(ToolEffect::Process);
        agent.tools.register(definition);
    }
    runtime.attach_hooks(agent);
    Ok(runtime)
}

fn messages_context(messages: &[rx4::provider::Message], cwd: &std::path::Path) -> Value {
    let entries: Vec<Value> = messages.iter().enumerate().map(|(index, message)| {
        let mut content = vec![json!({"type":"text", "text":message.content})];
        content.extend(message.tool_calls.iter().map(|call| json!({"type":"toolCall", "id":call.id,
            "name":call.name, "arguments":serde_json::from_str::<Value>(&call.arguments).unwrap_or(Value::Null)})));
        let role = if message.role == rx4::provider::Role::Tool { "toolResult".into() } else { message.role.to_string() };
        json!({"type":"message", "id":index.to_string(), "parentId":index.checked_sub(1).map(|id| id.to_string()),
            "message":{"role":role, "content":content, "toolCallId":message.tool_call_id}})
    }).collect();
    json!({"cwd":cwd, "entries":entries, "branch":entries, "leafId":messages.len().checked_sub(1).map(|id| id.to_string())})
}

fn session_context(
    session: &parking_lot::RwLock<rx4::session::Session>,
    cwd: &std::path::Path,
) -> Value {
    let session = session.read();
    let mut snapshot = messages_context(&session.live_messages(), cwd);
    snapshot["sessionId"] = json!(session.id);
    snapshot["sessionName"] = json!(session.name);
    snapshot
}

#[cfg(test)]
mod tests {
    use super::*;
    use rx4::agent::ToolCall;
    use rx4::provider::{Message, Provider, ProviderError, Role, StreamEvent, StreamResult};

    fn finish_command(
        app: &mut crate::app::App,
        agent: &Arc<tokio::sync::Mutex<Agent>>,
        tx: &tokio::sync::mpsc::UnboundedSender<crate::app::AppEvent>,
    ) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while app.pi_command.is_some() {
            crate::slash::poll_extension_command(app, agent, tx);
            assert!(
                std::time::Instant::now() < deadline,
                "command did not finish"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    struct Recording {
        calls: Mutex<Option<Vec<ToolCall>>>,
        seen: Arc<Mutex<Vec<Message>>>,
    }

    #[async_trait::async_trait]
    impl Provider for Recording {
        fn id(&self) -> &str {
            "pi-test"
        }
        fn name(&self) -> &str {
            "pi-test"
        }
        async fn stream(
            &self,
            messages: &[Message],
            _: &Option<String>,
            _: &str,
            tools: &[Value],
            _: Option<&str>,
        ) -> Result<StreamResult, ProviderError> {
            *self.seen.lock() = messages.to_vec();
            let mut events = Vec::new();
            if let Some(calls) = self.calls.lock().take() {
                for call in calls {
                    assert!(tools.iter().any(|tool| tool["name"] == call.name));
                    events.push(Ok(StreamEvent::ToolCall(call)));
                }
            } else {
                events.push(Ok(StreamEvent::Delta("done".into())));
            }
            events.push(Ok(StreamEvent::Done));
            Ok(Box::new(futures::stream::iter(events)))
        }
    }

    fn config() -> RuntimeConfig {
        RuntimeConfig {
            bun: std::env::var_os("TK_PI_TEST_BUN")
                .expect("set TK_PI_TEST_BUN")
                .into(),
            typebox_module: Some(
                std::env::var_os("TK_PI_TEST_TYPEBOX")
                    .expect("set TK_PI_TEST_TYPEBOX")
                    .into(),
            ),
            request_timeout: Duration::from_secs(10),
        }
    }

    fn upstream(name: &str) -> PathBuf {
        PathBuf::from(
            std::env::var_os("TK_PI_TEST_UPSTREAM")
                .expect("set TK_PI_TEST_UPSTREAM to pinned Pi checkout"),
        )
        .join("packages/coding-agent/examples/extensions")
        .join(name)
    }

    fn call(name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: format!("call-{name}"),
            name: name.into(),
            arguments: arguments.into(),
        }
    }

    fn fixture(name: &str) -> PathBuf {
        std::env::var_os("TK_PI_TEST_FIXTURES")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("pi-extensions"))
            .join(name)
    }

    fn agent(calls: Vec<ToolCall>) -> (Agent, Arc<Mutex<Vec<Message>>>) {
        let mut agent = Agent::new();
        let seen = Arc::new(Mutex::new(Vec::new()));
        agent.set_provider(Arc::new(Recording {
            calls: Mutex::new(Some(calls)),
            seen: seen.clone(),
        }));
        agent.set_approver(Arc::new(rx4::permissions::AlwaysAllow));
        (agent, seen)
    }

    #[test]
    #[ignore = "requires explicit TK_PI_TEST_BUN; no TypeBox or install needed"]
    fn bun_shutdown_disables_dialogs_after_interactive_commands() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shutdown.ts");
        std::fs::write(
            &path,
            r#"export default pi => {
              pi.registerCommand('check', {handler: async (_, ctx) => {
                if (!ctx.hasUI) throw Error('missing interactive UI');
              }});
              pi.on('session_shutdown', async (_, ctx) => {
                if (ctx.hasUI) await ctx.ui.confirm('Exit', 'Continue?');
              });
            }"#,
        )
        .unwrap();
        let mut agent = Agent::new();
        let config = RuntimeConfig {
            bun: std::env::var_os("TK_PI_TEST_BUN").unwrap().into(),
            typebox_module: None,
            request_timeout: Duration::from_secs(2),
        };
        let runtime = install(&mut agent, &[path], config).unwrap();
        let _ui = runtime.enable_ui();
        runtime.invoke_command(&agent, "check", "").unwrap();
        runtime.shutdown().unwrap();
    }

    #[test]
    #[ignore = "requires explicit TK_PI_TEST_BUN; no TypeBox or install needed"]
    fn bun_bounded_dialogs_and_nonblocking_command_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dialogs.ts");
        std::fs::write(
            &path,
            r#"export default pi => {
          pi.registerCommand('dialogs', {handler: async (_, ctx) => {
            const input = await ctx.ui.input('Input', 'placeholder');
            const select = await ctx.ui.select('Select', ['first', 'second']);
            const confirm = await ctx.ui.confirm('Confirm', 'Proceed?');
            ctx.ui.notify(JSON.stringify({input, select, confirm}));
          }});
          pi.registerCommand('pending', {handler: async () => {
            pi.setSessionName('must-not-commit'); await new Promise(() => {});
          }});
        }"#,
        )
        .unwrap();
        let mut agent = Agent::new();
        let config = RuntimeConfig {
            bun: std::env::var_os("TK_PI_TEST_BUN")
                .expect("TK_PI_TEST_BUN")
                .into(),
            typebox_module: None,
            request_timeout: Duration::from_secs(5),
        };
        let runtime = install(&mut agent, &[path], config).unwrap();
        let ui = runtime.enable_ui();
        let result = runtime.start_command(&agent, "dialogs", "").unwrap();
        for (kind, answer) in [
            ("input", json!("Ada")),
            ("select", json!("second")),
            ("confirm", json!(true)),
        ] {
            let request = ui.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(request.value["kind"], kind);
            assert!(matches!(result.try_recv(), Err(mpsc::TryRecvError::Empty)));
            request.respond.send(answer).unwrap();
        }
        let effects = result
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        let notification: Value = serde_json::from_str(&effects.notifications[0].message).unwrap();
        assert_eq!(
            notification,
            json!({"input":"Ada", "select":"second", "confirm":true})
        );
        let original = agent.session_handle().read().name.clone();
        let result = runtime.start_command(&agent, "pending", "").unwrap();
        assert!(matches!(
            result.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        runtime.cancel_command();
        assert!(result
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .is_err());
        assert_eq!(agent.session_handle().read().name, original);
        assert!(runtime.invoke_command(&agent, "dialogs", "").is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires explicit Bun and pinned upstream paths; no TypeBox needed"]
    async fn bun_upstream_permission_gate_uses_native_ui_and_vetoes_execution() {
        let (mut agent, seen) = agent(vec![call("bash", r#"{"command":"printf sudo"}"#)]);
        let executions = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = executions.clone();
        agent.tools.register(
            ToolDefinition::new_boxed(
                "bash",
                "harmless execution counter",
                r#"{"type":"object"}"#,
                Box::new(move |_, _| {
                    count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Box::pin(async { ToolResult::ok("", "executed") })
                }),
            )
            .with_effect(ToolEffect::Process),
        );
        let runtime = install(
            &mut agent,
            &[upstream("permission-gate.ts")],
            RuntimeConfig {
                bun: std::env::var_os("TK_PI_TEST_BUN")
                    .expect("TK_PI_TEST_BUN")
                    .into(),
                typebox_module: None,
                request_timeout: Duration::from_secs(5),
            },
        )
        .unwrap();
        let ui = runtime.enable_ui();
        let task =
            tokio::spawn(async move { agent.prompt("exercise unmodified permission gate").await });
        let request = ui.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(request.value["kind"], "select");
        assert_eq!(request.value["options"], json!(["Yes", "No"]));
        request.respond.send(json!("No")).unwrap();
        task.await.unwrap().unwrap();
        assert_eq!(executions.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(seen.lock().iter().any(
            |message| message.role == Role::Tool && message.content.contains("Blocked by user")
        ));
        runtime.shutdown().unwrap();
    }

    #[test]
    fn missing_runtime_is_explicit_and_does_not_install_tools() {
        let mut agent = Agent::new();
        let file = tempfile::NamedTempFile::new().unwrap();
        let config = RuntimeConfig {
            bun: PathBuf::from("/not-installed/tk-bun"),
            typebox_module: None,
            request_timeout: Duration::from_secs(1),
        };
        let error = install(&mut agent, &[file.path().into()], config)
            .err()
            .unwrap();
        assert!(error.to_string().contains("start optional Pi Bun runtime"));
        assert_eq!(agent.tools.count(), 0);
        assert!(agent.hooks.is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "requires explicit Bun, TypeBox and pinned upstream Pi paths; see PI_EXTENSIONS.md"]
    async fn bun_upstream_hello_and_permission_gate_through_rotary() {
        let (mut agent, seen) = agent(vec![
            call("hello", r#"{"name":"Ada"}"#),
            call("session_probe", "{}"),
            call("bash", r#"{"command":"sudo echo must-not-execute"}"#),
        ]);
        let executions = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = executions.clone();
        agent.tools.register(
            ToolDefinition::new_boxed(
                "bash",
                "record bash",
                r#"{"type":"object"}"#,
                Box::new(move |_, _| {
                    count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Box::pin(async { ToolResult::ok("", "bash executed") })
                }),
            )
            .with_effect(ToolEffect::Process),
        );
        let before = agent.policy.clone();
        let runtime = install(
            &mut agent,
            &[
                upstream("hello.ts"),
                upstream("permission-gate.ts"),
                fixture("session-tool.ts"),
            ],
            config(),
        )
        .unwrap();
        assert_eq!(runtime.tool_names(), &["hello", "session_probe"]);
        assert_eq!(format!("{:?}", agent.policy), format!("{before:?}"));
        agent
            .prompt("read the current session and greet Ada")
            .await
            .unwrap();
        let seen = seen.lock();
        assert!(seen.iter().any(|m| m.role == Role::Tool
            && m.content.contains("Hello, Ada!")
            && m.content.contains("\"greeted\":\"Ada\"")));
        assert!(seen
            .iter()
            .any(|m| m.role == Role::Tool && m.content.contains("Dangerous command blocked")));
        assert!(seen.iter().any(|m| m.role == Role::Tool
            && m.content.contains("started\\\":true")
            && m.content.contains("greet Ada")));
        assert_eq!(executions.load(std::sync::atomic::Ordering::SeqCst), 0);
        runtime.shutdown().unwrap();
        assert!(runtime.bridge.child.lock().try_wait().unwrap().is_some());
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "requires explicit Bun, TypeBox and pinned upstream Pi paths; see PI_EXTENSIONS.md"]
    async fn bun_historical_imports_and_shared_registry_use_executing_session() {
        let (mut parent, _) = agent(vec![]);
        parent.append_message(Message::user("parent-private-message"));
        let runtime = install(
            &mut parent,
            &[fixture("session-tool.ts"), fixture("historical-tool.js")],
            config(),
        )
        .unwrap();
        let (mut unattached, denied) = agent(vec![call("session_probe", "{}")]);
        unattached.tools = Arc::clone(&parent.tools);
        unattached.prompt("unattached child").await.unwrap();
        assert!(denied
            .lock()
            .iter()
            .any(|message| message.role == Role::Tool
                && message
                    .content
                    .contains("requires permission hooks attached")));
        let (mut child, seen) = agent(vec![
            call("session_probe", "{}"),
            call("historical_greet", r#"{"name":"Grace"}"#),
        ]);
        child.tools = Arc::clone(&parent.tools);
        runtime.attach_hooks(&mut child);
        child.prompt("child-only-message").await.unwrap();
        let seen = seen.lock();
        let probe = seen
            .iter()
            .find(|m| m.role == Role::Tool && m.content.contains("started"))
            .unwrap();
        assert!(probe.content.contains("child-only-message"));
        assert!(!probe.content.contains("parent-private-message"));
        assert!(seen
            .iter()
            .any(|m| m.role == Role::Tool && m.content.contains("Historical hello, Grace!")));
        runtime.shutdown().unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "requires explicit Bun, TypeBox and pinned upstream Pi paths; see PI_EXTENSIONS.md"]
    async fn bun_schema_validation_and_policy_still_gate_custom_tools() {
        let (mut invalid, seen) = agent(vec![call("hello", r#"{"name":42}"#)]);
        let _runtime = install(&mut invalid, &[upstream("hello.ts")], config()).unwrap();
        invalid.prompt("invalid").await.unwrap();
        assert!(seen
            .lock()
            .iter()
            .any(|m| m.role == Role::Tool && m.content.contains("Invalid arguments for hello")));

        let (mut denied, seen) = agent(vec![call("hello", r#"{"name":"Ada"}"#)]);
        denied.set_approver(Arc::new(rx4::permissions::AlwaysDeny));
        let _runtime = install(&mut denied, &[upstream("hello.ts")], config()).unwrap();
        denied.prompt("denied").await.unwrap();
        assert!(seen
            .lock()
            .iter()
            .any(|m| m.role == Role::Tool && m.content.contains("denied by policy")));
        assert!(!seen.lock().iter().any(|m| m.content == "Hello, Ada!"));
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "requires explicit Bun, TypeBox and pinned upstream Pi paths; see PI_EXTENSIONS.md"]
    async fn bun_upstream_commands_use_host_dispatch_and_executing_session() {
        let (mut parent, _) = agent(vec![]);
        let mut config = config();
        config.typebox_module = None;
        let runtime = install(
            &mut parent,
            &[
                upstream("session-name.ts"),
                upstream("send-user-message.ts"),
            ],
            config,
        )
        .unwrap();
        assert!(runtime.tool_names().is_empty());
        assert_eq!(
            runtime
                .commands()
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            ["session-name", "ask", "steer", "followup", "askwith"]
        );
        let original = parent.session_handle().read().name.clone();
        let (mut child, seen) = agent(vec![call("hello", r#"{"name":"Ada"}"#)]);
        child.tools.register(
            ToolDefinition::new_boxed(
                "hello",
                "must be denied",
                "{}",
                Box::new(|_, _| Box::pin(async { panic!("native approval bypassed") })),
            )
            .with_effect(ToolEffect::Process),
        );
        child.set_approver(Arc::new(rx4::permissions::AlwaysDeny));
        assert!(runtime
            .invoke_command(&child, "session-name", "not attached")
            .is_err());
        runtime.attach_hooks(&mut child);
        let agent = Arc::new(tokio::sync::Mutex::new(child));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = crate::app::App::new();
        app.providers_connecting = false;
        let saved = tempfile::tempdir().unwrap();
        app.session = Some((
            crate::pi::PiSession::new("/child", "test"),
            saved.path().into(),
        ));
        for input in [
            "/session-name Child session",
            "/session-name",
            "/commands session-name",
            "/ask",
        ] {
            assert!(crate::slash::handle_extension_command(
                &mut app,
                input,
                &agent,
                &tx,
                Some(&runtime)
            ));
            finish_command(&mut app, &agent, &tx);
        }
        assert!(app
            .messages
            .iter()
            .any(|m| m.content.contains("Session named: Child session")));
        assert!(app
            .messages
            .iter()
            .any(|m| m.content.contains("Session: Child session")));
        assert!(app
            .messages
            .iter()
            .any(|m| m.content.contains("Pi extension")));
        assert!(app
            .messages
            .iter()
            .any(|m| m.content.contains("Usage: /ask")));
        assert_eq!(parent.session_handle().read().name, original);
        assert_eq!(
            agent.lock().await.session_handle().read().name,
            "Child session"
        );
        let path = app.session.as_ref().unwrap().0.jsonl_path(saved.path());
        assert_eq!(
            crate::pi::PiSession::load_jsonl(&path)
                .unwrap()
                .session_name()
                .as_deref(),
            Some("Child session")
        );
        app.busy = true;
        assert!(crate::slash::handle_extension_command(
            &mut app,
            "/session-name forbidden",
            &agent,
            &tx,
            Some(&runtime)
        ));
        assert_eq!(
            agent.lock().await.session_handle().read().name,
            "Child session"
        );
        assert!(!crate::slash::handle_extension_command(
            &mut app,
            "/model native",
            &agent,
            &tx,
            Some(&runtime)
        ));
        assert!(!crate::slash::handle_extension_command(
            &mut app,
            "/missing",
            &agent,
            &tx,
            Some(&runtime)
        ));
        let mut child = agent.lock().await;
        let effects = runtime
            .invoke_command(&child, "askwith", "greet Ada")
            .unwrap();
        assert_eq!(
            effects.prompt.as_deref(),
            Some("User request: greet Ada\nPlease respond concisely.")
        );
        child.prompt(&effects.prompt.unwrap()).await.unwrap();
        assert!(seen
            .lock()
            .iter()
            .any(|m| m.role == Role::Tool && m.content.contains("denied by policy")));
        for name in ["steer", "followup"] {
            assert_eq!(
                runtime
                    .invoke_command(&child, name, "next task")
                    .unwrap()
                    .prompt
                    .as_deref(),
                Some("next task")
            );
        }
        runtime.shutdown().unwrap();
    }

    #[test]
    #[ignore = "requires explicit Bun and pinned upstream Pi paths; see PI_EXTENSIONS.md"]
    fn bun_host_name_save_failure_is_visible_and_clear_is_durable() {
        let dir = tempfile::tempdir().unwrap();
        let clear = dir.path().join("clear.ts");
        std::fs::write(&clear, "export default pi => pi.registerCommand('clear-name', {handler: async (_, ctx) => { pi.setSessionName('\\n\\t'); ctx.ui.notify('Name cleared'); }});").unwrap();
        let mut agent = Agent::new();
        let mut config = config();
        config.typebox_module = None;
        let runtime = install(&mut agent, &[upstream("session-name.ts"), clear], config).unwrap();
        let agent = Arc::new(tokio::sync::Mutex::new(agent));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = crate::app::App::new();
        app.providers_connecting = false;
        let saved_dir = dir.path().join("sessions");
        app.session = Some((
            crate::pi::PiSession::new("/project", "test"),
            saved_dir.clone(),
        ));
        for input in [
            "/session-name First",
            "/session-name Next\nline\tname\u{1b}",
            "/clear-name",
        ] {
            assert!(crate::slash::handle_extension_command(
                &mut app,
                input,
                &agent,
                &tx,
                Some(&runtime)
            ));
            finish_command(&mut app, &agent, &tx);
            let expected = agent
                .try_lock()
                .unwrap()
                .session_handle()
                .read()
                .name
                .clone();
            let path = app.session.as_ref().unwrap().0.jsonl_path(&saved_dir);
            assert_eq!(
                crate::pi::PiSession::load_jsonl(&path)
                    .unwrap()
                    .session_name(),
                Some(expected)
            );
        }
        assert_eq!(agent.try_lock().unwrap().session_handle().read().name, "");
        app.messages.clear();
        let blocked = tempfile::NamedTempFile::new().unwrap();
        app.session = Some((
            crate::pi::PiSession::new("/other", "test"),
            blocked.path().into(),
        ));
        assert!(crate::slash::handle_extension_command(
            &mut app,
            "/session-name Unsaved",
            &agent,
            &tx,
            Some(&runtime)
        ));
        finish_command(&mut app, &agent, &tx);
        assert!(app.messages.iter().any(|message| message
            .content
            .contains("changed in memory but was not saved")));
        assert!(!app
            .messages
            .iter()
            .any(|message| message.content.contains("Session named:")));
        assert_eq!(
            agent.try_lock().unwrap().session_handle().read().name,
            "Unsaved"
        );
        let path = std::fs::read_dir(&saved_dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .find(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "jsonl")
            })
            .unwrap();
        assert_eq!(
            crate::pi::PiSession::load_jsonl(&path)
                .unwrap()
                .session_name()
                .as_deref(),
            Some("")
        );
        runtime.shutdown().unwrap();
    }

    #[test]
    #[ignore = "requires explicit Bun and pinned upstream Pi paths; see PI_EXTENSIONS.md"]
    fn bun_commands_reject_conflicts_and_unsupported_apis_without_committing_effects() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("command.ts");
        for name in crate::app::SLASH_COMMANDS
            .iter()
            .map(|(name, _)| &name[1..])
            .chain(["sessions", "resume"])
        {
            std::fs::write(&path, format!("export default pi => pi.registerCommand('{name}', {{ handler: async () => {{}} }});")).unwrap();
            let mut agent = Agent::new();
            let mut config = config();
            config.typebox_module = None;
            let error = install(&mut agent, std::slice::from_ref(&path), config)
                .err()
                .unwrap();
            assert!(
                error.to_string().contains("conflicts with native command"),
                "{error}"
            );
            assert!(agent.hooks.is_none());
            assert_eq!(agent.tools.count(), 0);
        }
        for source in [
            "pi.registerCommand('dupe', {handler: async () => {}}); pi.registerCommand('dupe', {handler: async () => {}});",
            "pi.registerCommand('completion', {handler: async () => {}, getArgumentCompletions: () => []});",
        ] {
            std::fs::write(&path, format!("export default pi => {{ {source} }}")).unwrap();
            let mut agent = Agent::new();
            let mut config = config(); config.typebox_module = None;
            assert!(install(&mut agent, std::slice::from_ref(&path), config).is_err());
        }
        for expression in [
            "pi.exec('touch', ['must-not-run'])",
            "ctx.newSession()",
            "ctx.ui.select('Pick', ['a'])",
            "pi.sendUserMessage([{type:'image',data:'no'}])",
        ] {
            std::fs::write(&path, format!("export default pi => pi.registerCommand('unsupported', {{handler: async (_, ctx) => {{ pi.setSessionName('not committed'); await {expression}; }} }});")).unwrap();
            let mut agent = Agent::new();
            let mut config = config();
            config.typebox_module = None;
            let runtime = install(&mut agent, std::slice::from_ref(&path), config).unwrap();
            let before = agent.session_handle().read().name.clone();
            let error = runtime
                .invoke_command(&agent, "unsupported", "")
                .unwrap_err();
            assert!(
                error.to_string().contains("Pi capability unavailable"),
                "{error}"
            );
            assert_eq!(agent.session_handle().read().name, before);
            assert!(runtime.bridge.child.lock().try_wait().unwrap().is_some());
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "requires explicit Bun, TypeBox and pinned upstream Pi paths; see PI_EXTENSIONS.md"]
    async fn bun_plugin_errors_are_visible_and_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        for source in [
            "export default pi => pi.registerCommand('no', {});",
            "export default pi => pi.on('agent_start', () => {});",
            "export default () => { throw new Error('plugin startup boom'); };",
        ] {
            let path = dir.path().join("unsupported.ts");
            std::fs::write(&path, source).unwrap();
            let mut agent = Agent::new();
            let error = install(&mut agent, &[path], config())
                .err()
                .unwrap()
                .to_string();
            assert!(
                error.contains("Pi capability unavailable")
                    || error.contains("Invalid command definition")
                    || error.contains("plugin startup boom"),
                "{error}"
            );
            assert_eq!(agent.tools.count(), 0);
        }
        let path = dir.path().join("throws.ts");
        std::fs::write(&path, "export default pi => pi.on('tool_call', async () => { await Promise.resolve(); throw new Error('permission hook boom'); });").unwrap();
        let (mut agent, seen) = agent(vec![call("hello", r#"{"name":"Ada"}"#)]);
        let runtime = install(&mut agent, &[upstream("hello.ts"), path], config()).unwrap();
        agent.prompt("hook error").await.unwrap();
        assert!(seen
            .lock()
            .iter()
            .any(|m| m.role == Role::Tool && m.content.contains("permission hook boom")));
        assert!(runtime.bridge.child.lock().try_wait().unwrap().is_some());
    }

    #[test]
    #[ignore = "requires explicit Bun and TypeBox paths; see PI_EXTENSIONS.md"]
    fn bun_ipc_timeout_and_frame_bounds_stop_the_process() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hang.js");
        std::fs::write(&path, "export default pi => { console.log('extension diagnostic'); pi.on('session_shutdown', () => new Promise(() => {})); };").unwrap();
        let mut agent = Agent::new();
        let mut config = config();
        config.request_timeout = Duration::from_millis(500);
        let runtime = install(&mut agent, &[path], config).unwrap();
        assert!(runtime
            .bridge
            .request(json!({"op":"unused", "oversized":"x".repeat(MAX_FRAME)}))
            .unwrap_err()
            .to_string()
            .contains("exceeds 1 MiB"));
        assert!(runtime
            .shutdown()
            .unwrap_err()
            .to_string()
            .contains("timed out"));
        assert!(runtime.bridge.child.lock().try_wait().unwrap().is_some());
    }
}
