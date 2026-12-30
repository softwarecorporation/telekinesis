use std::io::{stdin, IsTerminal, Read};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use rx4::agent::Event as Rx4Event;
use rx4::provider::Role;
use rx4::ModelRegistry;

use crate::harness::{apply_prewalk_exec_env, sync_prewalk_model};
use crate::host::build_agent;
use crate::host_events::{cli_line, EventExt};
use crate::models::exec_model_info;
use crate::providers::setup_providers_matching;
use crate::tools::discover_mcp_tools;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ExecArgs {
    pub prompt: Option<String>,
    pub json: bool,
    pub cwd: Option<PathBuf>,
    pub help: bool,
    pub no_yolo: bool,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub effort: Option<String>,
    pub mcp: bool,
    pub prewalk: bool,
    pub smol_model: Option<String>,
    pub investigate_model: Option<String>,
}

pub fn parse_effort_level(value: &str) -> Result<String, String> {
    match value {
        "none" | "low" | "medium" | "high" | "xhigh" => Ok(value.to_string()),
        _ => Err(format!(
            "effort must be none, low, medium, high, or xhigh (got {value})"
        )),
    }
}

/// Flag wins; otherwise `TK_EFFORT` if it is a known level; else `low` for headless.
pub fn resolve_exec_effort(explicit: Option<&str>) -> String {
    if let Some(value) = explicit {
        return value.to_string();
    }
    std::env::var("TK_EFFORT")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .and_then(|value| parse_effort_level(&value).ok())
        .unwrap_or_else(|| "low".to_string())
}

fn exec_help() {
    eprintln!("tk exec — run one agent turn without a TUI");
    eprintln!();
    eprintln!("USAGE:");
    eprintln!("  tk exec \"<prompt>\"      Run the prompt and print the final text to stdout");
    eprintln!("  tk exec -               Read the prompt from stdin");
    eprintln!();
    eprintln!("OPTIONS:");
    eprintln!("  --json          Emit {{\"ok\",\"text\",\"error\"}} on stdout instead of prose");
    eprintln!("  --cwd <dir>     Workspace to run against (default: current directory)");
    eprintln!("  --provider <id> Use a configured provider (or TK_PROVIDER / model prefix)");
    eprintln!("  --model <name>  Override that provider's default model");
    eprintln!("  --effort <lvl>  Reasoning effort: none, low (default), medium, high, xhigh");
    eprintln!("  --thinking <lvl>  Alias for --effort (matches Codex/Pi flag names)");
    eprintln!("  --mcp           Discover and register MCP tools (skipped by default)");
    eprintln!("  --no-yolo       Deny Ask-class tools (default non-TTY/exec is AlwaysAllow)");
    eprintln!("  --prewalk       Enable rx4 prewalk (or set RX4_PREWALK=1)");
    eprintln!("  --smol-model <name>  Apply model after the first write (RX4_SMOL_MODEL)");
    eprintln!("  --investigate-model <name>  Plan model (RX4_INVESTIGATE_MODEL)");
    eprintln!("  --help          Show this help");
    eprintln!();
    eprintln!("Set TK_CLOUD_URL and TK_WORKSPACE_ID to post the prompt and answer; optionally set");
    eprintln!("TK_CLOUD_API_KEY for x-api-key authentication (HTTPS, or loopback HTTP).");
    eprintln!();
    eprintln!("Only the final text goes to stdout; status and errors go to stderr.");
}

pub(crate) fn print_json_failure(message: &str, usage: Option<serde_json::Value>) {
    println!(
        "{}",
        serde_json::json!({ "ok": false, "text": "", "error": message, "usage": usage })
    );
}

fn exec_failure(json: bool, message: &str, usage: Option<serde_json::Value>) -> ! {
    if json {
        print_json_failure(message, usage);
    }
    eprintln!("error: {message}");
    std::process::exit(1);
}

async fn await_prompt(
    work: impl std::future::Future<Output = Result<(), String>>,
    mut inspection: tokio::sync::mpsc::Receiver<String>,
    cancel_and_retry: impl FnOnce(),
) -> Result<(), String> {
    tokio::pin!(work);
    tokio::select! {
        biased;
        Some(error) = inspection.recv() => {
            // The one-shot host has no operator to resume an exhausted inspection.
            // Wake the existing process owner once; never start a new prompt.
            cancel_and_retry();
            let message = format!("process inspection failed after retries: {error}");
            Err(match tokio::time::timeout(Duration::from_secs(1), work).await {
                Ok(Ok(())) => message,
                Ok(Err(cause)) => format!("{cause}; {message}"),
                Err(_) => format!("{message}; cleanup timed out"),
            })
        }
        result = &mut work => result,
    }
}

#[cfg(unix)]
fn stdin_has_input() -> std::io::Result<bool> {
    use rustix::event::{poll, PollFd, PollFlags, Timespec};

    let mut input = stdin();
    if input.is_terminal() {
        return Ok(false);
    }
    let mut fds = [PollFd::new(&input, PollFlags::IN)];
    poll(&mut fds, Some(&Timespec::default()))?;
    // EOF can also be readable. Only probe a byte when input is ready.
    Ok(fds[0].revents().contains(PollFlags::IN) && input.read(&mut [0])? != 0)
}

pub fn run_exec(parsed: ExecArgs) -> anyhow::Result<()> {
    let json = parsed.json;
    crate::models::EXEC_LISTING
        .sync_scope(Default::default(), || run(parsed, None))
        .inspect_err(|error| {
            if json {
                print_json_failure(&error.to_string(), None);
            }
        })
}

pub(crate) fn run_short(
    parsed: ExecArgs,
    progress: Arc<crate::auto::Progress>,
) -> anyhow::Result<()> {
    run(parsed, Some(progress))
}

fn run(parsed: ExecArgs, progress: Option<Arc<crate::auto::Progress>>) -> anyhow::Result<()> {
    let short = progress.is_some();
    if parsed.help {
        exec_help();
        return Ok(());
    }
    #[cfg(unix)]
    if parsed.prompt.is_some() {
        match stdin_has_input() {
            Ok(true) => exec_failure(
                parsed.json,
                "Provide a prompt as arguments or on stdin, not both",
                None,
            ),
            Err(error) => exec_failure(
                parsed.json,
                &format!("cannot read prompt from stdin: {error}"),
                None,
            ),
            Ok(false) => {}
        }
    }
    apply_prewalk_exec_env(
        parsed.prewalk,
        parsed.smol_model.as_deref(),
        parsed.investigate_model.as_deref(),
    );
    let json = parsed.json;

    if let Some(dir) = &parsed.cwd {
        if let Err(error) = std::env::set_current_dir(dir) {
            exec_failure(
                json,
                &format!("cannot use --cwd {}: {error}", dir.display()),
                None,
            );
        }
    }

    let prompt = match &parsed.prompt {
        Some(prompt) => prompt.clone(),
        None => {
            if stdin().is_terminal() {
                exec_failure(
                    json,
                    "no prompt given; pass one as an argument or on stdin",
                    None,
                );
            }
            let mut buffer = String::new();
            if let Err(error) = stdin().read_to_string(&mut buffer) {
                exec_failure(
                    json,
                    &format!("cannot read prompt from stdin: {error}"),
                    None,
                );
            }
            buffer
        }
    };
    let prompt = prompt.trim().to_string();
    if prompt.is_empty() {
        exec_failure(json, "empty prompt", None);
    }

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let plugins = crate::host::load_prefs().plugins;
    let requested = provider_query(parsed.provider.as_deref(), parsed.model.as_deref());
    let use_mode_main = parsed.provider.is_none() && parsed.model.is_none() && requested.is_none();
    let mode = plugins.model_mode.as_ref().filter(|mode| mode.enabled);
    let query = requested.as_deref().or_else(|| {
        let main = mode.filter(|_| use_mode_main)?.main.as_ref()?;
        Some(main.provider.as_str())
    });
    let providers = setup_providers_matching(&rt, provider_filter(query, mode));
    let mut model_mode = plugins.resolve(&providers)?;
    let mode_main = model_mode.main.as_ref().filter(|_| use_mode_main);
    let Some((configured, default_model)) = pick_configured_provider(
        providers,
        parsed
            .provider
            .as_deref()
            .or_else(|| mode_main.map(|m| m.provider.id.as_str())),
        parsed.model.as_deref(),
    ) else {
        exec_failure(
            json,
            &missing_provider_message(parsed.provider.as_deref(), parsed.model.as_deref()),
            None,
        );
    };
    let mcp = if parsed.mcp {
        let (mcp, errors) = rt.block_on(discover_mcp_tools());
        for error in errors {
            eprintln!("· {error}");
        }
        mcp
    } else {
        Vec::new()
    };

    let workspace = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let configured_id = configured.id.clone();
    let pinned = parsed.model.is_some() || mode_main.is_some();
    let mut model = parsed
        .model
        .as_deref()
        .map(
            |model| match crate::provider_catalog::by_id(&configured.id) {
                Some(spec) => crate::provider_catalog::normalize_model(spec, model),
                None => model.to_string(),
            },
        )
        .unwrap_or_else(|| mode_main.map(|m| m.model.clone()).unwrap_or(default_model));
    if plugins.roles_enabled() {
        model_mode.discover_defaults(&rt, &configured, &mut model, pinned);
    }
    let effort = resolve_exec_effort(parsed.effort.as_deref());
    let mut info = rt.block_on(exec_model_info(&configured_id, &model));
    info.provider = configured.client.id().to_owned();
    let (mut agent, subagent_manager) = build_agent(
        Some(configured.client),
        &model,
        &effort,
        workspace.clone(),
        ModelRegistry::new(),
        &mcp,
    );
    // build_agent registers host guesses, so install account metadata last.
    agent.model_registry.register(info);
    model_mode.install(&mut agent, &subagent_manager);
    #[cfg(feature = "pi-compat")]
    let pi_extensions = plugins.install_extensions(&mut agent, &subagent_manager)?;
    if let Some(status) = &progress {
        crate::auto::install_questions(&mut agent, status.clone());
    }
    if parsed.no_yolo {
        agent.set_approver(Arc::new(rx4::permissions::AlwaysDeny));
    } else {
        agent.set_approver(Arc::new(rx4::permissions::AlwaysAllow));
    }
    if let Ok(turns) = std::env::var("TK_MAX_TURNS") {
        if let Ok(n) = turns.parse::<usize>() {
            agent.max_tool_iterations = rx4::guardrails::clamp_max_tool_iterations(n);
        }
    }
    // Optional wall-clock cap checked between turns. Unset/0 = off.
    // Per-wait hang is handled in rx4 `exec wait` (default 120s).
    if let Ok(value) = std::env::var("TK_MAX_DURATION_SECS") {
        if let Ok(duration_secs) = value.parse::<u64>() {
            if duration_secs > 0 {
                let mut budget = agent.budget.take().unwrap_or_default();
                budget.max_duration_seconds = Some(duration_secs);
                agent.budget = Some(budget);
            }
        }
    }

    let tool_calls = (json && std::env::var("TK_EXEC_METRICS").as_deref() == Ok("1"))
        .then(|| Arc::new(AtomicUsize::new(0)));
    let starts = tool_calls.clone();
    let status = progress.clone();
    let stop = Arc::new(std::sync::OnceLock::new());
    let stop_event = stop.clone();
    agent.subscribe(move |event: &Rx4Event| {
        if let Rx4Event::GuardrailStop { tool, reason } = event {
            let _ = stop_event.set(crate::host_events::stop_message(tool, reason));
        }
        if let (Some(count), Rx4Event::ToolExecutionStart(_)) = (&starts, event) {
            count.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(status) = &status {
            match event {
                Rx4Event::ToolExecutionStart(call) if call.name == "ask_user" => status.set(""),
                Rx4Event::ToolExecutionStart(call) => status.set(&format!("Running {}", call.name)),
                Rx4Event::TurnStart { .. } | Rx4Event::ToolExecutionEnd(_) => {
                    status.set("Thinking")
                }
                Rx4Event::MessageDelta { .. } => status.set("Writing"),
                Rx4Event::Error(message) => {
                    status.set("");
                    eprintln!("· error: {message}");
                }
                _ => {}
            }
            return;
        }
        if let Some(surface) = event.host_surface() {
            eprintln!("· {}", cli_line(&surface));
            return;
        }
        match event {
            Rx4Event::ToolExecutionStart(call) => eprintln!("· {}", call.name),
            Rx4Event::ApprovalRequired(req) => eprintln!("· {}", req.tool_name),
            Rx4Event::Error(message) => eprintln!("· error: {message}"),
            _ => {}
        }
    });

    if !short {
        eprintln!(
            "· {} / {} / {} in {}",
            configured.name,
            model,
            effort,
            workspace.display()
        );
    }

    sync_prewalk_model(&mut agent);
    let settlement = agent.exec.settlement_control();
    let cancellation = agent.cancellation_handle();
    let (notify, inspection) = tokio::sync::mpsc::channel(1);
    settlement.set_bash_inspection_backoff(
        &[
            Duration::ZERO,
            Duration::from_millis(250),
            Duration::from_secs(1),
        ],
        move |error| {
            let _ = notify.try_send(error);
        },
    );
    // rx4 retries individual requests. Replaying the prompt can repeat completed tools.
    let work = await_prompt(
        async { agent.prompt(&prompt).await.map_err(|e| e.to_string()) },
        inspection,
        || {
            cancellation.cancel();
            settlement.retry();
        },
    );
    let result = match &progress {
        Some(status) => rt.block_on(status.during("Thinking", work)),
        None => rt.block_on(work),
    };
    // A one-shot host has no next turn to wait on a managed process. Error exits
    // skip destructors, so close the registry before handling either outcome.
    let mut failures = result.err().into_iter().collect::<Vec<_>>();
    if let Some(reason) = stop.get() {
        failures.push(reason.clone());
    }
    if let Err(error) = agent.exec.shutdown() {
        failures.push(format!("exec process cleanup unconfirmed: {error}"));
    }
    #[cfg(feature = "pi-compat")]
    if let Some(runtime) = pi_extensions {
        if let Err(error) = runtime.shutdown() {
            failures.push(format!("extension shutdown failed: {error}"));
        }
    }
    let usage = || {
        let mut snapshot = model_mode.usage.snapshot();
        if let Some(count) = &tool_calls {
            snapshot["tool_calls"] = count.load(Ordering::Relaxed).into();
        }
        snapshot
    };
    if !failures.is_empty() {
        exec_failure(json, &failures.join("; "), Some(usage()));
    }

    // rx4 can return Ok after the last allowed tool round. Only the transcript
    // tail can be the answer; turn_complete also guesses from punctuation.
    let text = agent
        .messages
        .read()
        .last()
        .filter(|message| matches!(message.role, Role::Assistant) && message.tool_calls.is_empty())
        .map(|message| message.content.trim_end())
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            exec_failure(
                json,
                &format!(
                    "incomplete turn: no final response (max_tool_iterations={})",
                    agent.max_tool_iterations
                ),
                Some(usage()),
            )
        });

    if json {
        println!(
            "{}",
            serde_json::json!({ "ok": true, "text": text, "error": serde_json::Value::Null,
                "usage": usage() })
        );
    } else {
        println!("{text}");
    }
    if short {
        drop(agent);
        drop(rt);
        crate::auto::follow_up(parsed, &text)?;
    } else {
        #[cfg(feature = "pi-compat")]
        if let Err(error) = post_session_tail(&agent, &model, &text) {
            eprintln!("· session tail not posted: {error}");
        }
    }
    Ok(())
}

pub(crate) fn cloud_target() -> Option<(String, String)> {
    let configured = |name| {
        std::env::var(name)
            .ok()
            .filter(|value| !value.trim().is_empty())
    };
    Some((configured("TK_CLOUD_URL")?, configured("TK_WORKSPACE_ID")?))
}

// Exec owns no persisted Pi file. Only its input and final answer belong to
// this turn; the workspace's newest JSONL can belong to another process.
#[cfg(feature = "pi-compat")]
fn exec_session_tail(
    messages: &[rx4::provider::Message],
    model: &str,
    text: &str,
) -> anyhow::Result<String> {
    // Use rx4's recorded user message, never argv/stdin or a later synthetic
    // user turn. Reapply its redactor at the boundary, including to metadata.
    let prompt = messages
        .first()
        .filter(|message| message.role == Role::User)
        .ok_or_else(|| anyhow::anyhow!("original user message unavailable"))?;
    let redactor = rx4::secrets::Redactor::new();
    let mut session = crate::pi::PiSession::new(".", redactor.redact(model));
    session.append_message(Role::User, redactor.redact(&prompt.content));
    session.append_message(Role::Assistant, redactor.redact(text));
    let mut body = serde_json::to_string(&session.header)?;
    body.push('\n');
    for entry in session.entries {
        body.push_str(&serde_json::to_string(&entry)?);
        body.push('\n');
    }
    Ok(body)
}

#[cfg(feature = "pi-compat")]
fn post_session_tail(agent: &rx4::Agent, model: &str, text: &str) -> anyhow::Result<()> {
    let Some((base, id)) = cloud_target() else {
        return Ok(());
    };
    let body = exec_session_tail(&agent.messages.read(), model, text)?;
    let url = format!(
        "{}/v1/workspaces/{}/session-tail",
        base.trim_end_matches('/'),
        id.trim()
    );
    let key = std::env::var("TK_CLOUD_API_KEY")
        .ok()
        .filter(|value| !value.trim().is_empty());
    send_session_tail(&url, &body, key.as_deref())
}

fn send_session_tail(url: &str, body: &str, key: Option<&str>) -> anyhow::Result<()> {
    let url = reqwest::Url::parse(url).map_err(|_| anyhow::anyhow!("invalid cloud URL"))?;
    if key.is_some() {
        let loopback = url.host_str().is_some_and(|host| {
            host.eq_ignore_ascii_case("localhost")
                || host
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        });
        if !(url.scheme() == "https" || url.scheme() == "http" && loopback) {
            anyhow::bail!("cloud API key requires HTTPS or loopback HTTP");
        }
    }
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| anyhow::anyhow!("cannot create cloud HTTP client"))?;
    let mut request = client
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "text/plain")
        .body(body.to_owned());
    if let Some(key) = key {
        request = request.header("x-api-key", key);
    }
    let response = request
        .send()
        .map_err(|_| anyhow::anyhow!("cloud session-tail request failed"))?;
    if !response.status().is_success() {
        anyhow::bail!(
            "cloud session-tail returned HTTP {}",
            response.status().as_u16()
        );
    }
    Ok(())
}

pub(crate) fn requested_provider(explicit: Option<&str>) -> Option<String> {
    explicit
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            std::env::var("TK_PROVIDER")
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        })
}

fn provider_query(explicit_provider: Option<&str>, explicit_model: Option<&str>) -> Option<String> {
    requested_provider(explicit_provider).or_else(|| {
        explicit_model
            .and_then(crate::provider_catalog::infer_from_model)
            .map(|spec| spec.id.to_string())
    })
}

fn provider_filter<'a>(
    query: Option<&'a str>,
    mode: Option<&'a crate::model_mode::ModelMode>,
) -> impl Fn(&str, &str) -> bool + 'a {
    // Without a request, selection depends on the full sorted provider list.
    // Even an overridden main role must still pass Plugins::resolve validation.
    let canonical = query
        .and_then(crate::provider_catalog::find)
        .map(|spec| spec.id);
    let roles = mode.map(|mode| {
        [&mode.main, &mode.oracle, &mode.subagents].map(|role| {
            role.as_ref().map(|target| {
                crate::provider_catalog::find(&target.provider)
                    .map(|spec| spec.id)
                    .unwrap_or(&target.provider)
            })
        })
    });
    move |id, name| {
        query.is_none_or(|q| {
            canonical == Some(id) || id.eq_ignore_ascii_case(q) || name.eq_ignore_ascii_case(q)
        }) || roles.is_some_and(|ids| ids.contains(&Some(id)))
    }
}

pub(crate) fn pick_configured_provider(
    providers: Vec<(crate::app::ConfiguredProvider, String)>,
    explicit_provider: Option<&str>,
    explicit_model: Option<&str>,
) -> Option<(crate::app::ConfiguredProvider, String)> {
    let requested = provider_query(explicit_provider, explicit_model);
    let matches = provider_filter(requested.as_deref(), None);
    providers
        .into_iter()
        .find(|(provider, _)| matches(&provider.id, &provider.name))
}

fn missing_provider_message(
    explicit_provider: Option<&str>,
    explicit_model: Option<&str>,
) -> String {
    match provider_query(explicit_provider, explicit_model) {
        Some(id) => format!(
            "provider {id} is not configured; set CLINE_API_KEY or run with a key OpenCode already stored"
        ),
        None => "no provider credentials; run `tk login <provider>`".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn exhausted_inspection_wakes_the_original_prompt_and_preserves_both_errors() {
        let (notify, inspection) = tokio::sync::mpsc::channel(1);
        let (retry, resumed) = tokio::sync::oneshot::channel();
        let work = async {
            notify.try_send("inspection unavailable".into()).unwrap();
            resumed.await.unwrap();
            Err("prompt cancelled".into())
        };
        let result = await_prompt(work, inspection, || retry.send(()).unwrap()).await;
        let error = result.unwrap_err();
        assert!(error.contains("inspection unavailable"));
        assert!(error.contains("prompt cancelled"));
    }

    #[tokio::test]
    async fn unresolved_inspection_cannot_hold_the_cli_open() {
        let (notify, inspection) = tokio::sync::mpsc::channel(1);
        notify.try_send("still waiting".into()).unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            await_prompt(std::future::pending(), inspection, || {}),
        )
        .await
        .expect("the CLI must stop waiting even if the retry never settles");
        assert!(result.unwrap_err().contains("cleanup timed out"));
    }

    #[test]
    fn provider_filter_preserves_aliases_display_names_and_unpinned_fallback() {
        let alias = provider_filter(Some("Cline-pass"), None);
        assert!(alias("clinepass", "Cline"));
        assert!(!alias("openai", "OpenAI"));
        let display = provider_filter(Some("chatgpt CODEX"), None);
        assert!(display("openai-codex", "ChatGPT Codex"));
        assert!(!display("openai", "OpenAI"));
        let fallback = provider_filter(None, None);
        assert!(fallback("openai", "OpenAI"));
        assert!(fallback("zai", "Z.AI Coding Plan"));
    }

    #[test]
    fn provider_filter_keeps_all_roles_for_validation_despite_override() {
        use crate::model_mode::{ModelMode, ModelTarget};
        let role = |provider: &str| {
            Some(ModelTarget {
                provider: provider.into(),
                model: "test".into(),
            })
        };
        let mode = ModelMode {
            enabled: true,
            main: role("cline-pass"),
            oracle: role("google"),
            subagents: role("openai-codex"),
        };
        let include = provider_filter(Some("zai"), Some(&mode));
        assert!(include("zai", "Z.AI Coding Plan"));
        assert!(include("clinepass", "Cline"));
        assert!(include("google", "Google Gemini"));
        assert!(include("openai-codex", "ChatGPT Codex"));
        assert!(!include("openai", "OpenAI"));
    }

    #[test]
    #[cfg(feature = "pi-compat")]
    fn session_tail_contains_only_this_exec_exchange() {
        use rx4::provider::Message;
        let dir = tempfile::tempdir().unwrap();
        let messages = [
            Message::user("question\nsecond line"),
            Message::user("internal note"),
        ];
        let body = exec_session_tail(&messages, "test", "answer").unwrap();
        let path = dir.path().join("tail.jsonl");
        std::fs::write(&path, body).unwrap();
        let session = crate::pi::PiSession::load_jsonl(&path).unwrap();
        let messages = session.messages();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].content, "question\nsecond line");
        assert_eq!(messages[1].content, "answer");
    }

    #[test]
    #[cfg(feature = "pi-compat")]
    fn cloud_tail_redacts_every_field_and_requires_recorded_input() {
        use rx4::provider::Message;
        let marker = "sk-abcdefghijklmnopqrstuvwxy";
        let body = exec_session_tail(&[Message::user(marker)], marker, marker).unwrap();
        assert!(!body.contains(marker));
        assert_eq!(body.matches("[REDACTED:api-key]").count(), 3);
        assert!(exec_session_tail(&[], "test", "answer").is_err());
        assert!(exec_session_tail(
            &[Message::assistant("summary"), Message::user("internal")],
            "test",
            "answer"
        )
        .is_err());
    }

    #[test]
    fn session_tail_auth_and_http_status() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        for (key, status) in [
            (Some("test-key"), 200),
            (None, 200),
            (Some("test-key"), 401),
            (Some("test-key"), 302),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!(
                "http://{}/v1/workspaces/id/session-tail",
                listener.local_addr().unwrap()
            );
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                let mut buffer = [0; 1024];
                loop {
                    let count = stream.read(&mut buffer).unwrap();
                    assert_ne!(count, 0);
                    request.extend_from_slice(&buffer[..count]);
                    if request
                        .windows(4)
                        .position(|w| w == b"\r\n\r\n")
                        .is_some_and(|end| request.len() >= end + 4 + 4)
                    {
                        break;
                    }
                }
                write!(stream, "HTTP/1.1 {status} test\r\nLocation: http://127.0.0.1:1/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                String::from_utf8(request).unwrap()
            });
            let result = send_session_tail(&url, "tail", key);
            let request = server.join().unwrap().to_ascii_lowercase();
            assert!(request.starts_with("post /v1/workspaces/id/session-tail http/1.1\r\n"));
            assert!(request.ends_with("\r\n\r\ntail"));
            assert_eq!(
                request.contains("\r\nx-api-key: test-key\r\n"),
                key.is_some()
            );
            assert_eq!(result.is_ok(), status == 200);
            if let Err(error) = result {
                assert!(error.to_string().contains(&status.to_string()));
                assert!(!error.to_string().contains("test-key"));
            }
        }
    }

    #[test]
    fn session_tail_rejects_insecure_non_loopback_key_without_leaking_it() {
        let error = send_session_tail(
            "http://example.com/session-tail",
            "tail",
            Some("secret-key"),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("requires HTTPS"));
        assert!(!error.contains("secret-key"));
    }

    #[test]
    fn no_yolo_is_opt_in_on_exec_args() {
        let yolo = ExecArgs::default();
        assert!(!yolo.no_yolo);
        assert_eq!(yolo.model, None);
        assert_eq!(yolo.provider, None);
        assert_eq!(yolo.effort, None);
        assert!(!yolo.mcp);
        let denied = ExecArgs {
            no_yolo: true,
            ..ExecArgs::default()
        };
        assert!(denied.no_yolo);
    }

    #[test]
    fn exec_effort_defaults_to_low_and_accepts_known_levels() {
        for level in ["none", "low", "medium", "high", "xhigh"] {
            assert_eq!(parse_effort_level(level).unwrap(), level);
        }
        assert!(parse_effort_level("turbo").is_err());
        assert_eq!(resolve_exec_effort(Some("high")), "high");
        assert_eq!(resolve_exec_effort(Some("low")), "low");
    }
}
