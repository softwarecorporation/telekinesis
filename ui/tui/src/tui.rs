use std::io::{stdout, Write};
use std::path::PathBuf;
use std::sync::Arc;

use crepuscularity_tui::ratatui::backend::CrosstermBackend;
use crepuscularity_tui::ratatui::text::Line;
use crossterm::event::{
    DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEventKind, KeyModifiers,
};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use rx4::agent::Event as Rx4Event;
use rx4::permissions::PlanProposal;
use rx4::provider::Role;
use tokio::sync::Mutex;

use crate::app::{
    load_template, App, AppEvent, ChatMessage, PLAN_PREVIEW_LINE_LIMIT, PLAN_PREVIEW_MAX_LINES,
};
use crate::channel_approver::ChannelApprover;
use crate::host::{self, apply_scope, load_prefs, parse_host_scope};
use crate::models::initial_model_registry;
#[cfg(feature = "pi-compat")]
use crate::pi::{self, PiEntryType, PiSession};
use crate::providers::{choose_provider, push_system_message, run_login, setup_providers};
use crate::slash::{clean_search_text, handle_slash_command};
use crate::tools::discover_mcp_tools;

fn busy_enter(
    app: &mut App,
    modifiers: KeyModifiers,
    agent: &Arc<Mutex<rx4::Agent>>,
    tx: &tokio::sync::mpsc::UnboundedSender<AppEvent>,
) {
    // Other slash commands keep their drafts until idle, even with Alt.
    if app.input.trim_start().starts_with('/') {
        if app
            .slash_suggestions
            .get(app.slash_choice)
            .is_some_and(|s| s == "/queue")
        {
            app.choose_slash_command();
        }
        let cmd = app.input.trim().to_owned();
        if cmd == "/queue" || cmd.starts_with("/queue ") {
            handle_slash_command(app, &cmd, agent, tx);
        }
    } else if modifiers.contains(KeyModifiers::ALT) && app.pending_mcp_prompt.is_none() {
        app.steer_prompt();
    } else {
        app.submit_prompt(agent, tx.clone());
    }
}

fn approval_shortcut(app: &App, code: KeyCode, modifiers: KeyModifiers) -> bool {
    code == KeyCode::Char('~')
        && matches!(modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
        && !app.busy
        && !app.selecting_model
        && app.input.is_empty()
        && app.slash_suggestions.is_empty()
        && app.file_suggestions.is_empty()
}

/// Restore terminal input even when initialization, drawing, or event reads fail.
struct TerminalInputGuard;

impl Drop for TerminalInputGuard {
    fn drop(&mut self) {
        let _ = crossterm::execute!(stdout(), DisableBracketedPaste, crossterm::cursor::Show);
        let _ = disable_raw_mode();
    }
}

/// Provider rail to start on: the persisted provider when it is still
/// configured, else the provider that owns the persisted model.
pub(crate) fn preferred_provider_index(
    providers: &[(crate::app::ConfiguredProvider, String)],
    registry: &rx4::ModelRegistry,
    prefs: &host::Prefs,
    model: Option<&str>,
) -> usize {
    prefs
        .provider
        .as_deref()
        .and_then(|id| providers.iter().position(|item| item.0.id == id))
        .or_else(|| {
            model.and_then(|model| {
                registry.get(model).and_then(|entry| {
                    providers
                        .iter()
                        .position(|item| item.0.id == entry.provider)
                })
            })
        })
        .unwrap_or(0)
}

#[cfg(feature = "pi-compat")]
pub(crate) fn newest_session(dir: &std::path::Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "jsonl"))
        .max_by_key(|entry| {
            entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .ok()
        })
        .map(|entry| entry.path())
}

/// Newest-first JSONL session files for this project, capped for display.
#[cfg(feature = "pi-compat")]
pub(crate) fn session_files() -> Vec<PathBuf> {
    let dir = pi::pi_sessions_dir(&std::env::current_dir().unwrap_or_default());
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
                .collect()
        })
        .unwrap_or_default();
    files.sort_by_key(|path| {
        std::fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .unwrap_or(std::time::UNIX_EPOCH)
    });
    files.reverse();
    files.truncate(20);
    files
}

// Rotary delivers delayed output as a user message for inference, not a prompt.
pub(crate) fn background_activity(content: &str) -> Option<ChatMessage> {
    let (header, body) = content
        .strip_prefix("<background_result call=\"")?
        .split_once("\">\n")?;
    let (id, rest) = header.split_once("\" tool=\"")?;
    let (name, status) = rest.split_once("\" status=\"")?;
    let failed = match status {
        "error" => true,
        "done" => false,
        _ => return None,
    };
    let body = body.strip_suffix("\n</background_result>")?;
    Some(ChatMessage {
        role: if failed { "error" } else { "tool" }.into(),
        content: tool_result_summary(name, body, failed),
        is_tool: true,
        tool_name: clean_search_text(name, 60),
        tool_call_id: id.into(),
        is_streaming: false,
    })
}

#[cfg(feature = "pi-compat")]
pub(crate) fn restored_chat(session: &PiSession) -> Vec<ChatMessage> {
    let mut messages: Vec<ChatMessage> = session
        .entries
        .iter()
        .filter_map(|entry| match &entry.entry_type {
            PiEntryType::Message { role, content, .. } => Some(ChatMessage {
                role: match role {
                    Role::User => "user",
                    Role::Assistant => "assistant",
                    Role::Tool => "tool",
                    Role::System => "system",
                }
                .to_string(),
                content: content.clone(),
                is_tool: *role == Role::Tool,
                tool_name: if *role == Role::Tool {
                    "tool".to_string()
                } else {
                    String::new()
                },
                tool_call_id: String::new(),
                is_streaming: false,
            }),
            PiEntryType::Custom { extension, payload } if extension == "telekinesis.tool_call" => {
                Some(ChatMessage {
                    role: "tool".to_string(),
                    content: tool_detail(
                        payload["name"].as_str().unwrap_or("tool"),
                        payload["arguments"].as_str().unwrap_or_default(),
                    ),
                    is_tool: true,
                    tool_name: payload["name"].as_str().unwrap_or("tool").to_string(),
                    tool_call_id: payload["id"].as_str().unwrap_or_default().to_string(),
                    is_streaming: false,
                })
            }
            PiEntryType::Compaction { summary, .. } => Some(ChatMessage {
                role: "tool".to_string(),
                content: summary.clone(),
                is_tool: true,
                tool_name: "compacted context".to_string(),
                tool_call_id: String::new(),
                is_streaming: false,
            }),
            _ => None,
        })
        .collect();
    let mut pending = std::collections::HashSet::new();
    for entry in &session.entries {
        let PiEntryType::Custom { extension, payload } = &entry.entry_type else {
            continue;
        };
        if extension != "telekinesis.tool_result" {
            continue;
        }
        let id = payload["id"].as_str().unwrap_or_default();
        if let Some(message) = messages
            .iter_mut()
            .rev()
            .find(|message| message.tool_call_id == id)
        {
            let detail = std::mem::take(&mut message.content);
            let content = payload["content"].as_str().unwrap_or_default();
            let failed = payload["is_error"].as_bool().unwrap_or(false);
            if failed {
                message.role = "error".into();
            } else if content.starts_with(BACKGROUND_PREFIX) {
                pending.insert(id);
            }
            let summary = tool_result_summary(&message.tool_name, content, failed);
            message.content = if detail.is_empty() {
                summary
            } else {
                format!("{detail} → {summary}")
            };
        }
    }
    for message in &mut messages {
        if pending.is_empty() {
            break;
        }
        if message.role != "user" {
            continue;
        }
        if let Some(activity) = background_activity(&message.content)
            .filter(|m| pending.remove(m.tool_call_id.as_str()))
        {
            *message = activity;
        }
    }
    messages
}

#[cfg(feature = "pi-compat")]
pub(crate) fn restore_agent_session(
    agent: &mut rx4::Agent,
    session: &PiSession,
) -> anyhow::Result<()> {
    use rx4::provider::Message;

    let mut messages: Vec<Message> = Vec::new();
    for entry in &session.entries {
        match &entry.entry_type {
            PiEntryType::Message {
                role,
                content,
                tool_call_id,
            } if *role == Role::Assistant
                && tool_call_id.is_none()
                && messages.last().is_some_and(|m| !m.tool_calls.is_empty()) =>
            {
                // Rotary emits ToolCall before MessageEnd for the same response.
                if let Some(message) = messages.last_mut() {
                    message.content.push_str(content);
                }
            }
            PiEntryType::Message {
                role,
                content,
                tool_call_id,
            } => messages.push(match tool_call_id {
                Some(id) => Message::tool(id, content.clone()),
                None => Message::new(*role, content.clone()),
            }),
            PiEntryType::Custom { extension, payload } if extension == pi::TOOL_CALL_EXTENSION => {
                let call = serde_json::from_value::<rx4::agent::ToolCall>(payload.clone())?;
                if let Some(message) = messages.last_mut().filter(|m| !m.tool_calls.is_empty()) {
                    message.tool_calls.push(call);
                } else {
                    messages.push(Message::assistant_with_tools("", vec![call]));
                }
            }
            PiEntryType::Custom { extension, payload }
                if extension == pi::TOOL_RESULT_EXTENSION =>
            {
                messages.push(Message::tool(
                    payload["id"].as_str().unwrap_or_default(),
                    payload["content"].as_str().unwrap_or_default(),
                ));
            }
            _ => {}
        }
    }
    // Provider requests read Rotary's session, not the public message mirror.
    agent.clear_messages();
    let mut messages = messages.into_iter().peekable();
    while let Some(message) = messages.next() {
        if message.role == Role::Tool {
            continue; // Orphan result without a preceding call batch.
        }
        let mut pending: Vec<_> = message
            .tool_calls
            .iter()
            .map(|call| call.id.clone())
            .collect();
        agent.append_message(message);
        // Results must follow their own batch, even across earlier resumes.
        while let Some(result) = messages.next_if(|m| m.role == Role::Tool) {
            if let Some(index) = pending
                .iter()
                .position(|id| Some(id) == result.tool_call_id.as_ref())
            {
                pending.remove(index);
                agent.append_message(result);
            }
        }
        for id in pending {
            agent.append_message(Message::tool(&id, "Session interrupted; outcome unknown."));
        }
    }
    // The engine holds todos in memory only; the session is the durable copy.
    agent.set_todo_state(session.todos());
    agent.session_handle().write().name = session.session_name().unwrap_or_default();
    Ok(())
}

pub(crate) fn run_tui(continue_session: bool, approval_bypass: Option<bool>) -> anyhow::Result<()> {
    run_tui_with_prompt(continue_session, approval_bypass, None, None)
}

pub(crate) fn run_follow_up(
    args: crate::exec::ExecArgs,
    answer: &str,
    first: char,
) -> anyhow::Result<()> {
    run_tui_with_prompt(
        false,
        args.no_yolo.then_some(false),
        Some(args),
        Some((answer, first)),
    )
}

/// Start the normal interactive session with one already-submitted request.
pub(crate) fn run_tui_prompt(args: crate::exec::ExecArgs) -> anyhow::Result<()> {
    anyhow::ensure!(
        args.prompt
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty()),
        "empty prompt"
    );
    if let Some(dir) = &args.cwd {
        std::env::set_current_dir(dir)
            .map_err(|error| anyhow::anyhow!("cannot use --cwd {}: {error}", dir.display()))?;
    }
    crate::harness::apply_prewalk_exec_env(
        args.prewalk,
        args.smol_model.as_deref(),
        args.investigate_model.as_deref(),
    );
    let approval_bypass = args.no_yolo.then_some(false);
    run_tui_with_prompt(false, approval_bypass, Some(args), None)
}

fn run_tui_with_prompt(
    continue_session: bool,
    approval_bypass: Option<bool>,
    prompt_args: Option<crate::exec::ExecArgs>,
    continuation: Option<(&str, char)>,
) -> anyhow::Result<()> {
    let mut tpl = load_template(std::env::var_os("TELEKINESIS_TEMPLATE").as_deref())?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    // One-time key discovery must run BEFORE provider setup, or the first
    // session's provider rail is built without the discovered providers.
    let import_message = if !telekinesis_router::already_imported() {
        telekinesis_router::mark_imported();
        match telekinesis_router::import_from_opencode() {
            Ok(ids) if !ids.is_empty() => Some(format!(
                "Imported API keys from OpenCode into ~/.telekinesis/keys.json: {}",
                ids.join(", ")
            )),
            _ => None,
        }
    } else {
        None
    };

    let mut discover = cfg!(feature = "mcp").then(|| rt.spawn(discover_mcp_tools()));
    let mut providers = setup_providers(&rt);
    if providers.is_empty() {
        run_login(Some(choose_provider()?))?;
        providers = setup_providers(&rt);
    }
    #[cfg(feature = "pi-compat")]
    let session_dir = pi::pi_sessions_dir(&std::env::current_dir()?);
    #[cfg(feature = "pi-compat")]
    let mut loaded_session = continue_session
        .then(|| newest_session(&session_dir))
        .flatten()
        .map(|path| PiSession::load_jsonl(&path))
        .transpose()?;
    #[cfg(feature = "pi-compat")]
    if let Some(session) = loaded_session.as_mut() {
        if session.prepare_resume() {
            session.save_jsonl(&session_dir)?;
        }
    }
    #[cfg(feature = "pi-compat")]
    let resumed_model = loaded_session.as_ref().map(|session| {
        session
            .entries
            .iter()
            .rev()
            .find_map(|entry| match &entry.entry_type {
                PiEntryType::ModelChange { to, .. } => Some(to.clone()),
                _ => None,
            })
            .unwrap_or_else(|| session.header.model.clone())
    });
    #[cfg(feature = "pi-compat")]
    let resumed_effort = loaded_session
        .as_ref()
        .and_then(|session| {
            session
                .entries
                .iter()
                .rev()
                .find_map(|entry| match &entry.entry_type {
                    PiEntryType::ThinkingLevelChange { level } => Some(level.clone()),
                    _ => None,
                })
        })
        .unwrap_or_else(|| "high".to_string());
    #[cfg(not(feature = "pi-compat"))]
    let resumed_model: Option<String> = None;
    #[cfg(not(feature = "pi-compat"))]
    let resumed_effort = "high".to_string();
    // Persisted preferences are the source of truth for model/scope/effort;
    // they win over the per-session resume so changes stick across restarts.
    let prefs = load_prefs();
    // Extension registration checks for collisions against the native MCP names.
    let extensions_enabled = prefs
        .plugins
        .pi_extensions
        .as_ref()
        .is_some_and(|p| p.enabled);
    let (mcp_specs, mcp_errors) =
        if let Some(task) = discover.take_if(|task| extensions_enabled || task.is_finished()) {
            rt.block_on(task)?
        } else {
            (Vec::new(), Vec::new())
        };
    let mut model_mode = prefs.plugins.resolve(&providers)?;
    let preferred_model = prefs.model.clone().or(resumed_model);
    let mut pinned = preferred_model.is_some() || model_mode.main.is_some();
    let effort = prompt_args
        .as_ref()
        .and_then(|args| args.effort.clone())
        .or_else(|| prefs.effort.clone())
        .unwrap_or(resumed_effort.clone());
    let initial_registry = initial_model_registry(&providers);
    let mut preferred_provider = model_mode
        .main
        .as_ref()
        .and_then(|main| {
            providers
                .iter()
                .position(|(provider, _)| provider.id == main.provider.id)
        })
        .unwrap_or_else(|| {
            preferred_provider_index(
                &providers,
                &initial_registry,
                &prefs,
                preferred_model.as_deref(),
            )
        });
    let (mut provider, mut model) = if let Some(main) = &model_mode.main {
        (main.provider.client.clone(), main.model.clone())
    } else if let Some(selected) = providers.get(preferred_provider).cloned() {
        (selected.0.client, preferred_model.unwrap_or(selected.1))
    } else {
        anyhow::bail!("Login completed without a usable token");
    };
    if let Some(args) = &prompt_args {
        if args.provider.is_some() || args.model.is_some() {
            // An explicit target overrides the saved main, without saving it.
            // For an unqualified model, keep the normally selected provider.
            let inferred = args.model.as_deref().and_then(|model| {
                crate::provider_catalog::infer_from_model(model)
                    .map(|spec| spec.id)
                    .or_else(|| {
                        initial_registry
                            .get(model)
                            .map(|entry| entry.provider.as_str())
                    })
            });
            let provider_id = args
                .provider
                .as_deref()
                .or(inferred)
                .unwrap_or(&providers[preferred_provider].0.id);
            let (configured, default_model) = crate::exec::pick_configured_provider(
                providers.clone(),
                Some(provider_id),
                args.model.as_deref(),
            )
            .ok_or_else(|| anyhow::anyhow!("provider {provider_id} is not configured"))?;
            preferred_provider = providers
                .iter()
                .position(|(item, _)| item.id == configured.id)
                .ok_or_else(|| anyhow::anyhow!("selected provider is not configured"))?;
            model = args
                .model
                .as_deref()
                .map(
                    |model| match crate::provider_catalog::by_id(&configured.id) {
                        Some(spec) => crate::provider_catalog::normalize_model(spec, model),
                        None => model.to_string(),
                    },
                )
                .unwrap_or(default_model);
            provider = configured.client;
            pinned = args.model.is_some();
        }
    }

    if prefs.plugins.roles_enabled() {
        model_mode.discover_defaults(&rt, &providers[preferred_provider].0, &mut model, pinned);
    }

    let (event_tx, event_rx) = tokio::sync::mpsc::unbounded_channel::<AppEvent>();

    let workspace = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let (mut agent, subagent_manager) = host::build_session(
        Some(provider.clone()),
        &model,
        &effort,
        workspace,
        initial_registry.clone(),
        &mcp_specs,
    );
    model_mode.install(&mut agent, &subagent_manager);
    let restored_scope = prefs
        .scope
        .as_deref()
        .and_then(|scope| parse_host_scope(scope).ok());
    if let Some(scope) = restored_scope {
        apply_scope(&mut agent, scope);
    }
    #[cfg(feature = "pi-compat")]
    if let Some(session) = &loaded_session {
        restore_agent_session(&mut agent, session)?;
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    if let Err(error) = agent.enable_file_checkpoints() {
        tracing::debug!(%error, "file undo unavailable");
    }
    #[cfg(feature = "pi-compat")]
    let pi_extensions = prefs
        .plugins
        .install_extensions(&mut agent, &subagent_manager)?;
    let (approver, approval_rx) = ChannelApprover::pair();
    let approval_mode = approver.mode();
    let start_in_bypass = approval_bypass.unwrap_or_else(|| {
        crate::channel_approver::bypass_from_env(std::env::var("TK_TOOL_APPROVAL"))
    });
    agent.set_authorizer(approver.authorizer());
    subagent_manager
        .lock()
        .set_tools(approver.gate_subagent_tools(agent.tools.clone()));
    let approver = Arc::new(approver);
    agent.set_approver(approver.clone());

    // rx4 owns the plan gate and the wait; the TUI only presents the bounded
    // proposal and returns the user's decision. Plan approval is opt-in:
    // set TK_PLAN_APPROVAL=ask to gate whole-turn plans behind a y/n prompt.
    // Default (and off/bypass) runs turns without interruption.
    let mut app_auto_plan_rx: Option<crate::plan_display::AutoPlanReceiver> = None;
    let plan_rx = match std::env::var("TK_PLAN_APPROVAL").as_deref() {
        Ok("ask") | Ok("on") => {
            let (plan_approver, plan_rx) = rx4::permissions::ChannelPlanApprover::pair();
            agent.set_plan_approver(Arc::new(plan_approver));
            Some(plan_rx)
        }
        Ok("off") | Ok("disabled") => None,
        _ => {
            // Auto-approve, but surface the agent's plan in the UI: the
            // agent keeps its own internal goals without blocking on y/n.
            let (auto_approver, auto_plan_rx) = crate::plan_display::AutoPlanDisplay::pair();
            agent.set_plan_approver(Arc::new(auto_approver));
            app_auto_plan_rx = Some(auto_plan_rx);
            None
        }
    };

    subscribe_agent_events(&mut agent, event_tx.clone());

    let steering = crate::app::Steering::new(&agent);
    #[cfg(feature = "mcp")]
    let tools = agent.tools.clone();
    let agent = Arc::new(Mutex::new(agent));
    #[cfg(feature = "mcp")]
    let mcp_names: Vec<String> = mcp_specs
        .iter()
        .map(|spec| spec.full_name.clone())
        .collect();
    #[cfg(not(feature = "mcp"))]
    let mcp_names: Vec<String> = Vec::new();
    for error in mcp_errors {
        let _ = event_tx.send(AppEvent::Error(error));
    }

    let mut app = App::new();
    app.auto_plan_rx = app_auto_plan_rx;
    if let Some(message) = import_message {
        push_system_message(&mut app, message);
    }
    app.set_model(model);
    app.effort = effort;
    app.agent_mode = restored_scope
        .map(|scope| scope.name().to_string())
        .unwrap_or_else(|| "coding".to_string());
    app.mcp_tools = mcp_names;
    app.mcp_connecting = discover.is_some();
    #[cfg(feature = "pi-compat")]
    {
        let load_status = loaded_session
            .as_ref()
            .map(|session| format!("Session load status: {}", session.integrity_status()));
        app.messages = loaded_session
            .as_ref()
            .map(restored_chat)
            .unwrap_or_default();
        app.todos = loaded_session
            .as_ref()
            .map(PiSession::todos)
            .unwrap_or_default();
        app.session = Some((
            loaded_session.unwrap_or_else(|| {
                PiSession::new(
                    std::env::current_dir()
                        .unwrap_or_else(|_| PathBuf::from("."))
                        .to_string_lossy(),
                    app.model.clone(),
                )
            }),
            session_dir,
        ));
        if load_status.is_none() {
            app.persist()?;
        }
        if let Some(status) = load_status {
            push_system_message(&mut app, status);
        }
    }
    app.providers = providers
        .into_iter()
        .map(|(provider, _)| provider)
        .collect();
    app.provider_choice = preferred_provider;
    app.model_provider = app
        .providers
        .get(preferred_provider)
        .map(|configured| configured.id.clone());
    app.model_registry = initial_registry;
    app.refresh_model_choices();
    // Providers publish their own model lists; warm the picker from them
    // instead of waiting for the user to open `/model`.
    app.refresh_remote_model_choices(event_tx.clone());
    app.agent = Some(agent.clone());
    app.steering = Some(steering);
    app.event_rx = Some(event_rx);
    app.approval_rx = Some(approval_rx);
    app.plan_rx = plan_rx;
    approval_mode.set_bypass(start_in_bypass);
    app.approval_mode = Some(approval_mode);
    app.usage = model_mode.usage.clone();
    app.separate_child_model = model_mode.has_subagent_model();
    app.subagent_manager = Some(subagent_manager.clone());
    app.prefs_enabled = true;
    #[cfg(feature = "pi-compat")]
    let pi_ui = pi_extensions.as_ref().map(|runtime| runtime.enable_ui());

    let _rt_guard = rt.enter();

    enable_raw_mode()?;
    let input_guard = TerminalInputGuard;
    let mut stdout = stdout();
    crossterm::execute!(stdout, EnableBracketedPaste)?;
    stdout.flush()?;

    let backend = CrosstermBackend::new(stdout);
    let mut terminal = crepuscularity_tui::ratatui::Terminal::with_options(
        backend,
        crepuscularity_tui::ratatui::TerminalOptions {
            viewport: crepuscularity_tui::ratatui::Viewport::Inline(2),
        },
    )?;

    // Use the same submission path as Enter, only after the agent, event
    // subscription, session, approvals, and runtime are ready. It records the
    // request in the transcript and starts Rotary's existing prompt loop once.
    if let Some(prompt) = prompt_args.and_then(|args| args.prompt) {
        if let Some((answer, first)) = continuation {
            // The exchange is already in terminal scrollback. Seed context without replaying actions.
            let agent = agent.try_lock()?;
            for message in [
                rx4::provider::Message::user(prompt),
                rx4::provider::Message::assistant(answer),
            ] {
                #[cfg(feature = "pi-compat")]
                app.append_session(PiEntryType::Message {
                    role: message.role,
                    content: message.content.clone(),
                    tool_call_id: None,
                });
                agent.append_message(message);
            }
            app.insert_at_cursor(&first.to_string());
        } else {
            app.input = prompt;
            app.submit_prompt(&agent, event_tx.clone());
        }
    }

    loop {
        #[cfg(feature = "mcp")]
        if let Some(task) = discover.take_if(|task| task.is_finished()) {
            let (specs, errors) = rt.block_on(task)?;
            if !specs.is_empty() {
                crate::tools::register_mcp_tools(&tools, &specs);
                let gated = approver.gate_subagent_tools(tools.clone());
                subagent_manager.lock().set_tools(gated);
                app.mcp_tools = specs.into_iter().map(|spec| spec.full_name).collect();
            }
            for error in errors {
                app.handle_event(AppEvent::Error(error));
            }
            app.mcp_connecting = false;
            if let Some(text) = app.pending_mcp_prompt.take() {
                app.run_prompt(text, &agent, event_tx.clone());
            }
        }
        let mut pending = Vec::new();
        if let Some(rx) = app.event_rx.as_mut() {
            while let Ok(event) = rx.try_recv() {
                pending.push(event);
            }
        }
        for event in pending {
            app.handle_event(event);
        }
        app.dispatch_next(&agent, &event_tx);
        app.poll_pending_plan_approvals();
        app.poll_pending_approvals();
        #[cfg(feature = "pi-compat")]
        {
            crate::slash::poll_extension_command(&mut app, &agent, &event_tx);
            if app
                .pi_dialog
                .as_ref()
                .is_some_and(|dialog| std::time::Instant::now() >= dialog.deadline)
            {
                app.pi_dialog = None;
                push_system_message(
                    &mut app,
                    "Pi dialog timed out; extension runtime fails closed.",
                );
            }
            if app.pi_dialog.is_none() {
                if let Some(request) = pi_ui.as_ref().and_then(|rx| rx.try_recv().ok()) {
                    if request.value["kind"] == "notify" {
                        push_system_message(
                            &mut app,
                            format!(
                                "Pi: {}",
                                crate::slash::clean_search_text(
                                    request.value["title"].as_str().unwrap_or(""),
                                    600
                                )
                            ),
                        );
                        let _ = request.respond.send(serde_json::Value::Null);
                    } else {
                        app.pi_dialog_input.clear();
                        app.pi_dialog_choice = 0;
                        app.pi_dialog = Some(request);
                    }
                }
            }
        }
        app.refresh_branch();
        app.maybe_run_file_search(event_tx.clone());

        let size = terminal.size()?;
        let width = size.width;
        let scrollback = app.take_scrollback(width as usize);
        for chunk in scrollback.chunks(1024) {
            terminal.insert_before(chunk.len() as u16, |buffer| {
                for (index, line) in chunk.iter().enumerate() {
                    buffer.set_line(0, index as u16, line, width);
                }
            })?;
        }

        let height = app.inline_height(width, size.height);
        if terminal.get_frame().area().height != height {
            let origin = terminal.get_frame().area().y;
            terminal.clear()?;
            terminal.set_cursor_position((0, origin))?;
            terminal = crepuscularity_tui::ratatui::Terminal::with_options(
                CrosstermBackend::new(std::io::stdout()),
                crepuscularity_tui::ratatui::TerminalOptions {
                    viewport: crepuscularity_tui::ratatui::Viewport::Inline(height),
                },
            )?;
        }
        app.prepare_frame(&mut tpl, width, height);
        terminal.draw(|f| {
            if let Err(e) = tpl.draw_if_changed(f, f.area()) {
                use crepuscularity_tui::ratatui::style::Style;
                use crepuscularity_tui::ratatui::widgets::Paragraph;
                let p = Paragraph::new(format!("Template error: {e}"))
                    .style(Style::default().fg(crepuscularity_tui::ratatui::style::Color::Red));
                f.render_widget(p, f.area());
            }
        })?;

        if crossterm::event::poll(std::time::Duration::from_millis(100))? {
            match crossterm::event::read()? {
                Event::Paste(pasted) => {
                    #[cfg(feature = "pi-compat")]
                    if app.pi_dialog.is_some() || app.pi_command.is_some() {
                        if app
                            .pi_dialog
                            .as_ref()
                            .is_some_and(|dialog| dialog.value["kind"] == "input")
                        {
                            app.pi_dialog_input.extend(
                                pasted.chars().filter(|c| !c.is_control()).take(
                                    4000usize.saturating_sub(app.pi_dialog_input.chars().count()),
                                ),
                            );
                        }
                        continue;
                    }
                    if app.apikey.input_open {
                        app.apikey.paste(&pasted);
                    } else {
                        app.paste(&pasted);
                    }
                    if app.selecting_model {
                        app.reset_model_choice();
                    }
                }
                Event::Key(key) => {
                    if key.kind != KeyEventKind::Press {
                        continue;
                    }
                    #[cfg(feature = "pi-compat")]
                    {
                        let cancel = key.code == KeyCode::Char('c')
                            && key.modifiers.contains(KeyModifiers::CONTROL);
                        if cancel && app.pi_dialog.is_some() && app.pi_command.is_none() {
                            let _ = app
                                .pi_dialog
                                .take()
                                .unwrap()
                                .respond
                                .send(serde_json::Value::Null);
                            app.cancel_turn();
                            continue;
                        }
                        if app.pi_dialog.is_some() && !cancel {
                            let dialog = app.pi_dialog.as_ref().unwrap();
                            let kind = dialog.value["kind"].as_str().unwrap_or("");
                            let mut answer = None;
                            match key.code {
                                KeyCode::Esc => answer = Some(serde_json::Value::Null),
                                KeyCode::Char('y' | 'Y') if kind == "confirm" => {
                                    answer = Some(serde_json::json!(true))
                                }
                                KeyCode::Char('n' | 'N') if kind == "confirm" => {
                                    answer = Some(serde_json::json!(false))
                                }
                                KeyCode::Up if kind == "select" => {
                                    app.pi_dialog_choice = app.pi_dialog_choice.saturating_sub(1)
                                }
                                KeyCode::Down if kind == "select" => {
                                    app.pi_dialog_choice = (app.pi_dialog_choice + 1).min(
                                        dialog.value["options"]
                                            .as_array()
                                            .map_or(0, |options| options.len().saturating_sub(1)),
                                    )
                                }
                                KeyCode::Enter if kind == "select" => {
                                    answer =
                                        Some(dialog.value["options"][app.pi_dialog_choice].clone())
                                }
                                KeyCode::Enter if kind == "input" => {
                                    answer = Some(serde_json::json!(app.pi_dialog_input))
                                }
                                KeyCode::Backspace if kind == "input" => {
                                    app.pi_dialog_input.pop();
                                }
                                KeyCode::Char(c)
                                    if kind == "input"
                                        && !c.is_control()
                                        && app.pi_dialog_input.chars().count() < 4000 =>
                                {
                                    app.pi_dialog_input.push(c)
                                }
                                _ => {}
                            }
                            if let Some(answer) = answer {
                                let _ = app.pi_dialog.take().unwrap().respond.send(answer);
                            }
                            continue;
                        }
                        if app.pi_command.is_some() {
                            if cancel || key.code == KeyCode::Esc {
                                if let Some(runtime) = &pi_extensions {
                                    runtime.cancel_command();
                                }
                                app.pi_command = None;
                                app.pi_dialog = None;
                                push_system_message(&mut app, "Pi command cancelled; extension runtime stopped (restart to reload). Permission hooks remain fail-closed.");
                            }
                            continue;
                        }
                    }
                    if app.plan_prompt {
                        match key.code {
                            KeyCode::PageUp => app.scroll_live(-1, width, size.height.min(12)),
                            KeyCode::PageDown => app.scroll_live(1, width, size.height.min(12)),
                            KeyCode::Char('y') | KeyCode::Char('Y') => {
                                app.resolve_plan(true);
                            }
                            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                                app.resolve_plan(false);
                                if key.code == KeyCode::Esc {
                                    app.cancel_turn();
                                }
                            }
                            _ => {}
                        }
                        continue;
                    }
                    if app.permission_prompt {
                        match key.code {
                            KeyCode::Char('y') | KeyCode::Char('Y') => {
                                app.resolve_permission(true);
                                continue;
                            }
                            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                                app.resolve_permission(false);
                                if key.code == KeyCode::Esc {
                                    app.cancel_turn();
                                }
                                continue;
                            }
                            _ => continue,
                        }
                    }
                    match (key.code, key.modifiers) {
                        (_code, _mods) if app.config.open => {
                            match key.code {
                                KeyCode::Enter => {
                                    if !app.activate_config(&agent, &event_tx) {
                                        app.close_config();
                                    }
                                }
                                KeyCode::Esc => {
                                    app.close_config();
                                }
                                KeyCode::Up => {
                                    app.move_config_choice(-1);
                                }
                                KeyCode::Down => {
                                    app.move_config_choice(1);
                                }
                                _ => {}
                            }
                            continue;
                        }
                        (_code, _mods) if app.provider_menu.open => {
                            crate::provider_menu::handle_key(&mut app, key.code);
                            continue;
                        }
                        (_code, _mods) if app.login_menu.open => {
                            if let Some(message) = crate::login_menu::handle_key(&mut app, key.code)
                            {
                                push_system_message(&mut app, message);
                            }
                            continue;
                        }
                        (_code, _mods) if app.apikey.open => {
                            app.apikey.handle_key(key.code);
                            continue;
                        }
                        (KeyCode::Enter, KeyModifiers::SHIFT) => {
                            app.insert_newline();
                        }
                        (KeyCode::Tab, _) if !app.slash_suggestions.is_empty() => {
                            app.choose_slash_command();
                        }
                        (KeyCode::Tab, _) if !app.file_suggestions.is_empty() => {
                            app.choose_file();
                        }
                        (code, modifiers) if approval_shortcut(&app, code, modifiers) => {
                            app.set_tool_approval_bypass(!app.tool_approval_bypassed());
                        }
                        // Enter typed before the raw-mode handoff arrives as LF (Ctrl+J).
                        (KeyCode::Enter, _) | (KeyCode::Char('j'), KeyModifiers::CONTROL) => {
                            if app.selecting_model {
                                app.choose_model();
                                continue;
                            }
                            if app.busy {
                                busy_enter(&mut app, key.modifiers, &agent, &event_tx);
                                continue;
                            }
                            // Complete the highlighted suggestion first so
                            // "/model deep" + Enter applies it directly
                            // (pi/Claude-style: type → arrows → enter).
                            if !app.slash_suggestions.is_empty() {
                                app.choose_slash_command();
                            }
                            let text = app.input.trim().to_string();
                            if text == "/quit" || text == "/exit" {
                                break;
                            }
                            if text.starts_with('/') {
                                #[cfg(feature = "pi-compat")]
                                let extension_handled = crate::slash::handle_extension_command(
                                    &mut app,
                                    &text,
                                    &agent,
                                    &event_tx,
                                    pi_extensions.as_ref(),
                                );
                                #[cfg(not(feature = "pi-compat"))]
                                let extension_handled = false;
                                if !extension_handled {
                                    handle_slash_command(&mut app, &text, &agent, &event_tx);
                                }
                            } else if !text.is_empty() {
                                app.submit_prompt(&agent, event_tx.clone());
                            }
                        }
                        (KeyCode::Char('d'), KeyModifiers::CONTROL) if !app.input.is_empty() => {}
                        (KeyCode::Char('c' | 'd'), KeyModifiers::CONTROL) => {
                            if app.busy
                                || (app.providers_connecting && !app.queued_prompts.is_empty())
                            {
                                app.cancel_turn();
                            } else if !app.input.is_empty() {
                                // pi convention: Ctrl+C clears the draft first,
                                // a second press (empty input) exits.
                                app.clear_input();
                            } else {
                                break;
                            }
                        }
                        (KeyCode::Char('a'), KeyModifiers::CONTROL) => {
                            app.cursor_to_start();
                        }
                        (KeyCode::Char('e'), KeyModifiers::CONTROL) => {
                            app.cursor_to_end();
                        }
                        (KeyCode::Char('k'), KeyModifiers::CONTROL) => {
                            app.delete_to_end();
                        }
                        (KeyCode::Char('u'), KeyModifiers::CONTROL) => {
                            app.delete_to_start();
                        }
                        (KeyCode::Char('w'), KeyModifiers::CONTROL) => {
                            app.delete_word_back();
                        }
                        (KeyCode::Char('z'), KeyModifiers::CONTROL) => {
                            app.undo();
                            app.refresh_slash_suggestions();
                            app.refresh_file_suggestions();
                        }
                        (KeyCode::Char('l'), KeyModifiers::CONTROL) => {
                            let _ = terminal.clear();
                            tpl.invalidate();
                        }
                        (KeyCode::Char('b'), KeyModifiers::CONTROL) => {
                            app.show_header = !app.show_header;
                        }
                        (KeyCode::F(1), _) => {
                            handle_slash_command(&mut app, "/help", &agent, &event_tx);
                        }
                        (KeyCode::BackTab, _) => {
                            app.cycle_effort();
                        }
                        (KeyCode::Esc, _) if app.selecting_model => {
                            app.model_choice = None;
                            app.selecting_model = false;
                            app.clear_input();
                        }
                        (KeyCode::Esc, _)
                            if app.busy
                                || (app.providers_connecting && !app.queued_prompts.is_empty()) =>
                        {
                            app.cancel_turn();
                        }
                        (KeyCode::Esc, _)
                            if !app.slash_suggestions.is_empty()
                                || !app.file_suggestions.is_empty() =>
                        {
                            app.dismiss_suggestions();
                        }
                        // Idle Esc with a draft clears it (menu Esc handled above).
                        (KeyCode::Esc, _) if !app.input.is_empty() => {
                            app.clear_input();
                        }
                        (KeyCode::Left, modifiers)
                            if modifiers.contains(KeyModifiers::ALT)
                                && modifiers.contains(KeyModifiers::SHIFT)
                                && !app.selecting_model =>
                        {
                            app.cycle_scope(-1, &agent);
                        }
                        (KeyCode::Right, modifiers)
                            if modifiers.contains(KeyModifiers::ALT)
                                && modifiers.contains(KeyModifiers::SHIFT)
                                && !app.selecting_model =>
                        {
                            app.cycle_scope(1, &agent);
                        }
                        (KeyCode::Left, _) if app.selecting_model => {
                            app.move_provider_choice(-1);
                        }
                        (KeyCode::Right, _) if app.selecting_model => {
                            app.move_provider_choice(1);
                        }
                        (KeyCode::Left, modifiers)
                            if modifiers.contains(KeyModifiers::CONTROL)
                                || modifiers.contains(KeyModifiers::ALT) =>
                        {
                            app.move_word(-1);
                        }
                        (KeyCode::Right, modifiers)
                            if modifiers.contains(KeyModifiers::CONTROL)
                                || modifiers.contains(KeyModifiers::ALT) =>
                        {
                            app.move_word(1);
                        }
                        (KeyCode::Left, _) => {
                            app.move_cursor(-1);
                        }
                        (KeyCode::Right, _) => {
                            app.move_cursor(1);
                        }
                        (KeyCode::Up, _) => {
                            if app.selecting_model {
                                app.move_model_choice(-1);
                                continue;
                            }
                            if !app.slash_suggestions.is_empty() {
                                app.move_slash_choice(-1);
                                continue;
                            }
                            if !app.file_suggestions.is_empty() {
                                app.move_file_choice(-1);
                                continue;
                            }
                            if app.take_back_prompt() {
                                continue;
                            }
                            if app.history_index.is_none() && !app.input_history.is_empty() {
                                app.history_draft = app.input.clone();
                                app.history_index = Some(0);
                                app.input = app.history_get();
                                app.cursor_to_end();
                            } else if let Some(idx) = app.history_index {
                                if idx + 1 < app.input_history.len() {
                                    app.history_index = Some(idx + 1);
                                    app.input = app.history_get();
                                    app.cursor_to_end();
                                }
                            }
                        }
                        (KeyCode::Down, _) => {
                            if app.selecting_model {
                                app.move_model_choice(1);
                                continue;
                            }
                            if !app.slash_suggestions.is_empty() {
                                app.move_slash_choice(1);
                                continue;
                            }
                            if !app.file_suggestions.is_empty() {
                                app.move_file_choice(1);
                                continue;
                            }
                            if let Some(idx) = app.history_index {
                                if idx == 0 {
                                    app.history_index = None;
                                    app.input = app.history_draft.clone();
                                    app.cursor_to_end();
                                } else {
                                    app.history_index = Some(idx - 1);
                                    app.input = app.history_get();
                                    app.cursor_to_end();
                                }
                            }
                        }
                        (KeyCode::Backspace, modifiers) => {
                            if modifiers.contains(KeyModifiers::CONTROL)
                                || modifiers.contains(KeyModifiers::ALT)
                            {
                                app.delete_word_back();
                            } else {
                                app.delete_back_at_cursor();
                            }
                            if app.selecting_model {
                                app.reset_model_choice();
                            } else {
                                app.refresh_slash_suggestions();
                                app.refresh_file_suggestions();
                            }
                        }
                        (KeyCode::Delete, _) => {
                            app.delete_forward_at_cursor();
                        }
                        (KeyCode::PageUp, _) => {
                            app.scroll_live(-1, width, size.height.min(12));
                        }
                        (KeyCode::PageDown, _) => {
                            app.scroll_live(1, width, size.height.min(12));
                        }
                        (KeyCode::Home, KeyModifiers::CONTROL) => {
                            app.auto_scroll = false;
                            app.scroll_offset = 0;
                        }
                        (KeyCode::End, KeyModifiers::CONTROL) => {
                            app.auto_scroll = true;
                        }
                        (KeyCode::Home, _) => {
                            app.cursor_to_start();
                        }
                        (KeyCode::End, _) => {
                            app.cursor_to_end();
                        }
                        (KeyCode::Char(c), modifiers)
                            if !modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            app.insert_at_cursor(&c.to_string());
                            if app.selecting_model {
                                app.reset_model_choice();
                            } else {
                                app.refresh_slash_suggestions();
                                app.refresh_file_suggestions();
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    terminal.backend_mut().flush()?;
    drop(terminal);
    drop(input_guard);
    // Flush any session entries buffered by the persist throttle.
    #[cfg(feature = "pi-compat")]
    {
        let _ = app.persist();
    }
    #[cfg(feature = "pi-compat")]
    if let Some(runtime) = pi_extensions {
        runtime.shutdown()?;
    }
    Ok(())
}

pub(crate) fn truncate_args(args: &str, max: usize) -> String {
    let flat = args.replace('\n', " ");
    if flat.chars().count() <= max {
        flat
    } else {
        let mut out: String = flat.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

pub(crate) fn bounded_plan_preview(proposal: &PlanProposal) -> Vec<String> {
    // Render steps as `1. bash: cargo test` — the tool's primary argument,
    // not the raw JSON blob (rx4's `PlanProposal::render` dumps arguments
    // verbatim, which leaks machine syntax into the transcript).
    let mut lines: Vec<String> = Vec::new();
    if !proposal.plan.trim().is_empty() {
        lines.extend(proposal.plan.trim().lines().map(str::to_string));
    }
    for (index, call) in proposal.calls.iter().enumerate() {
        let detail = tool_detail(&call.name, &call.arguments);
        let step = if detail.is_empty() {
            call.name.clone()
        } else {
            format!("{}: {detail}", call.name)
        };
        lines.push(format!("{}. {step}", index + 1));
    }
    let mut rows: Vec<String> = lines
        .iter()
        .take(PLAN_PREVIEW_MAX_LINES)
        .map(|line| clean_search_text(line, PLAN_PREVIEW_LINE_LIMIT))
        .collect();
    if lines.len() > PLAN_PREVIEW_MAX_LINES {
        rows.push("… (plan preview truncated)".to_string());
    }
    rows
}

pub(crate) fn tool_detail(name: &str, arguments: &str) -> String {
    let Ok(arguments) = serde_json::from_str::<serde_json::Value>(arguments) else {
        return truncate_args(arguments, 120);
    };
    let key = match name {
        "bash" => "command",
        "web_fetch" => {
            return arguments["url"]
                .as_str()
                .and_then(|url| reqwest::Url::parse(url).ok())
                .and_then(|url| url.host_str().map(|host| clean_search_text(host, 120)))
                .unwrap_or_default();
        }
        "web_search" => "query",
        "grep" | "find" => "pattern",
        "spawn_agent" if arguments["name"].as_str().is_none() => "prompt",
        "exec" if arguments["program"].is_string() => "program",
        "exec" | "todo" => "action",
        "retrieve_context_artifact" => "query",
        _ => "path",
    };
    arguments
        .get(key)
        .or_else(|| arguments.get("name"))
        .and_then(|value| value.as_str())
        .map(|value| clean_search_text(value.trim(), 120))
        .unwrap_or_default()
}

const BACKGROUND_PREFIX: &str = "[running in background] ";

pub(crate) fn tool_result_summary(name: &str, content: &str, is_error: bool) -> String {
    if is_error {
        return content
            .lines()
            .find(|line| !line.trim().is_empty())
            .map(|line| truncate_args(line, 120))
            .unwrap_or_else(|| "error".to_string());
    }
    if content.starts_with(BACKGROUND_PREFIX) {
        return "running in background".to_string();
    }
    // Rotary appends the retrieval reference as a line after a partial result.
    let preview = content
        .rsplit_once("\n…[truncated, ")
        .filter(|(_, tail)| tail.ends_with(']'));
    let lines = preview
        .map_or(content, |(body, _)| body)
        .lines()
        .filter(|line| !line.is_empty())
        .count();
    let count = if preview.is_some() {
        format!("{lines}+")
    } else {
        lines.to_string()
    };
    match name {
        "spawn_agent" => "started".to_string(),
        "read" => format!("{count} lines"),
        "grep" => format!("{count} matches"),
        "find" => format!("{count} files"),
        "ls" => format!("{count} entries"),
        "write" => "written".to_string(),
        "edit" => "applied".to_string(),
        "bash" => content
            .lines()
            .find_map(|line| {
                line.trim()
                    .strip_prefix("(exit code: ")
                    .and_then(|code| code.strip_suffix(')'))
                    .map(|code| format!("failed · exit {code}"))
            })
            .or_else(|| {
                content
                    .lines()
                    .find(|line| !line.trim().is_empty() && *line != "(no output)")
                    .map(|line| truncate_args(line.trim(), 120))
            })
            .unwrap_or_else(|| "done".to_string()),
        _ if lines <= 1 => "done".to_string(),
        _ => format!("{count} results"),
    }
}

pub(crate) fn tool_color(name: &str) -> crepuscularity_tui::ratatui::style::Color {
    use crepuscularity_tui::ratatui::style::Color;
    match name {
        "write" | "edit" => Color::Yellow,
        _ => Color::Rgb(145, 145, 155),
    }
}

pub(crate) fn wrap_scrollback_line(
    prefix: &str,
    text: &str,
    width: usize,
    color: crepuscularity_tui::ratatui::style::Color,
) -> Vec<Line<'static>> {
    use crepuscularity_tui::ratatui::style::Style;

    let prefix_width = Line::raw(prefix).width();
    let content_width = width.saturating_sub(prefix_width).max(1);
    let chars = text.chars().collect::<Vec<_>>();
    if chars.is_empty() {
        return vec![Line::styled(prefix.to_string(), Style::default().fg(color))];
    }
    let mut lines = Vec::new();
    let mut remaining = chars.as_slice();
    while !remaining.is_empty() {
        let mut cells = 0;
        let mut fit = 0;
        for character in remaining {
            let next = Line::raw(character.to_string()).width();
            if cells + next > content_width && fit > 0 {
                break;
            }
            cells += next;
            fit += 1;
        }
        let split = if fit == remaining.len() {
            fit
        } else {
            remaining[..fit]
                .iter()
                .rposition(|ch| ch.is_whitespace())
                .filter(|index| *index > 0)
                .unwrap_or(fit)
        };
        let chunk = remaining[..split].iter().collect::<String>();
        remaining = &remaining[split..];
        remaining = &remaining[remaining.iter().take_while(|ch| ch.is_whitespace()).count()..];
        let indent = if lines.is_empty() {
            prefix.to_string()
        } else {
            " ".repeat(prefix_width)
        };
        lines.push(Line::styled(
            format!("{indent}{chunk}"),
            Style::default().fg(color),
        ));
    }
    lines
}

fn subscribe_agent_events(
    agent: &mut rx4::Agent,
    tx: tokio::sync::mpsc::UnboundedSender<AppEvent>,
) {
    let messages = agent.messages_handle();
    let steering_tx = tx.clone();
    agent.on_steering(move |text| {
        let _ = steering_tx.send(AppEvent::UserPrompt(text));
    });
    agent.subscribe(move |event: &Rx4Event| {
        match event {
            Rx4Event::AgentStart => {
                if let Some(user) = messages.read().last().filter(|m| m.role == Role::User) {
                    let _ = tx.send(AppEvent::UserPrompt(user.content.clone()));
                }
            }
            Rx4Event::BackgroundResultArrived { .. } => {
                let live = messages.read();
                if let Some(message) = live.last().cloned() {
                    let _ = tx.send(AppEvent::BackgroundMessage(message));
                }
            }
            _ => {}
        }
        let _ = tx.send(AppEvent::Rx4(event.clone()));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::host_model_info;
    use rx4::provider::OpenAIProvider;
    use rx4::ModelRegistry;

    #[tokio::test]
    async fn queue_steers_locked_turn_then_dispatches_fifo_and_stops() {
        use rx4::agent::{ToolCall, ToolDefinition, ToolEffect, ToolRegistry, ToolResult};
        use rx4::provider::{Message, Provider, ProviderError, StreamEvent, StreamResult};
        use tokio::sync::{mpsc, oneshot};

        struct PausedProvider(mpsc::UnboundedSender<(Vec<String>, oneshot::Sender<StreamEvent>)>);
        #[async_trait::async_trait]
        impl Provider for PausedProvider {
            fn id(&self) -> &str {
                "paused"
            }
            fn name(&self) -> &str {
                "paused"
            }
            async fn stream(
                &self,
                messages: &[Message],
                _: &Option<String>,
                _: &str,
                _: &[serde_json::Value],
                _: Option<&str>,
            ) -> Result<StreamResult, ProviderError> {
                let users = messages
                    .iter()
                    .filter(|m| m.role == Role::User)
                    .map(|m| m.content.clone())
                    .collect();
                let (reply, wait) = oneshot::channel();
                self.0.send((users, reply)).unwrap();
                Ok(Box::new(futures::stream::iter([
                    Ok(wait.await.unwrap()),
                    Ok(StreamEvent::Done),
                ])))
            }
        }

        let (requests, mut calls) = mpsc::unbounded_channel();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut engine = rx4::Agent::new();
        let dir = tempfile::tempdir().unwrap();
        engine.set_workspace_root(dir.path());
        subscribe_agent_events(&mut engine, tx.clone());
        let tools = ToolRegistry::new();
        let (finish, wait) = oneshot::channel();
        let wait = parking_lot::Mutex::new(Some(wait));
        tools.register(
            ToolDefinition::new_boxed(
                "noop",
                "fixture",
                "{}",
                Box::new(move |_, _| {
                    let wait = wait.lock().take().unwrap();
                    Box::pin(async move {
                        wait.await.unwrap();
                        ToolResult::ok("noop", "ok")
                    })
                }),
            )
            .with_effect(ToolEffect::Read),
        );
        engine.set_tools(tools);
        engine.set_policy(rx4::permissions::Policy::full_access());
        engine.set_provider(Arc::new(PausedProvider(requests)));
        engine.async_tools.enabled = false;
        let live = engine.messages_handle();
        let mut app = App::new();
        #[cfg(feature = "pi-compat")]
        {
            app.session = Some((PiSession::new("/project", "paused"), dir.path().into()));
        }
        app.input_history.clear();
        app.steering = Some(crate::app::Steering::new(&engine));
        let agent = Arc::new(Mutex::new(engine));
        app.agent = Some(agent.clone());
        app.providers_connecting = true;
        app.input = "first".into();
        app.submit_prompt(&agent, tx.clone());
        assert!(!app.busy && app.messages.iter().all(|m| m.role != "user"));
        app.handle_event(AppEvent::ProvidersReady(vec![provider("paused")]));
        app.dispatch_next(&agent, &tx);

        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let (first, reply) = calls.recv().await.unwrap();
            assert_eq!(first, ["first"]);
            assert!(agent.try_lock().is_err());
            for text in ["second", "third", "edit me"] {
                app.input = text.into();
                busy_enter(&mut app, KeyModifiers::NONE, &agent, &tx);
                assert!(app.input.is_empty());
            }
            assert!(app.take_back_prompt());
            assert_eq!(app.input, "edit me");
            assert!(!app.take_back_prompt());
            reply
                .send(StreamEvent::ToolCall(ToolCall {
                    id: "1".into(),
                    name: "noop".into(),
                    arguments: "{}".into(),
                }))
                .unwrap();
            loop {
                let event = rx.recv().await.unwrap();
                let running = matches!(event, AppEvent::Rx4(Rx4Event::ToolExecutionStart(_)));
                app.handle_event(event);
                if running {
                    break;
                }
            }
            app.input = "steer password=fixture-value".into();
            busy_enter(&mut app, KeyModifiers::ALT, &agent, &tx);
            app.input = "another steer".into();
            busy_enter(&mut app, KeyModifiers::ALT, &agent, &tx);
            assert_eq!(live.read().last().unwrap().role, Role::Assistant);
            assert_eq!(app.input_history, ["first"]);
            finish.send(()).unwrap();
            let safe = "steer [REDACTED:connection-string]";
            for expected in ["another steer", "fallback one", "fallback two", "second"] {
                let (users, reply) = calls.recv().await.unwrap();
                assert_eq!(users.last().unwrap(), expected);
                if expected == "another steer" {
                    let messages = live.read();
                    assert_eq!(messages[messages.len() - 3].role, Role::Tool);
                    drop(messages);
                    // The next reply is final: neither steer can be consumed this turn.
                    for text in ["fallback one", "fallback two"] {
                        app.input = text.into();
                        busy_enter(&mut app, KeyModifiers::ALT, &agent, &tx);
                    }
                    app.input = "unsubmitted".into();
                }
                reply.send(StreamEvent::Delta("answer".into())).unwrap();
                while app.busy {
                    app.handle_event(rx.recv().await.unwrap());
                }
                if expected == "another steer" {
                    let rows = app
                        .messages
                        .iter()
                        .skip_while(|m| !m.is_tool)
                        .filter(|m| m.is_tool || m.role == "user" || m.role == "assistant")
                        .map(|m| {
                            if m.is_tool {
                                m.tool_name.as_str()
                            } else {
                                m.content.as_str()
                            }
                        })
                        .collect::<Vec<_>>();
                    let order = ["noop", safe, "another steer", "answer"];
                    assert_eq!(rows, order);
                    let mut lines = app
                        .take_scrollback(80)
                        .into_iter()
                        .map(|line| line.to_string());
                    for text in order {
                        assert!(
                            lines.any(|line| line.contains(text)),
                            "missing or misplaced: {text}"
                        );
                    }
                }
                app.dispatch_next(&agent, &tx);
            }
            let (users, _reply) = calls.recv().await.unwrap();
            assert_eq!(
                users,
                [
                    "first",
                    safe,
                    "another steer",
                    "fallback one",
                    "fallback two",
                    "second",
                    "third"
                ]
            );
            assert_eq!(app.input, "unsubmitted");
            busy_enter(&mut app, KeyModifiers::NONE, &agent, &tx);
            app.input = "cancelled steering".into();
            busy_enter(&mut app, KeyModifiers::ALT, &agent, &tx);
            app.cancel_turn();
            while app.busy {
                app.handle_event(rx.recv().await.unwrap());
            }
            app.dispatch_next(&agent, &tx);
            assert!(!app.busy && app.queued_prompts.is_empty());
            assert!(calls.try_recv().is_err());
            assert_eq!(
                app.input_history.iter().rev().collect::<Vec<_>>(),
                users.iter().collect::<Vec<_>>()
            );
            #[cfg(feature = "pi-compat")]
            {
                let path = app.session.as_ref().unwrap().0.jsonl_path(dir.path());
                assert!(!std::fs::read_to_string(&path)
                    .unwrap()
                    .contains("fixture-value"));
                let session = PiSession::load_jsonl(&path).unwrap();
                let mut restored = rx4::Agent::new();
                restore_agent_session(&mut restored, &session).unwrap();
                let restored = restored.messages_handle();
                let messages = restored.read();
                assert_eq!(messages[1].tool_calls[0].id, "1");
                assert_eq!(messages[2].tool_call_id.as_deref(), Some("1"));
                assert_eq!(messages[3].content, safe);
                assert_eq!(
                    messages
                        .iter()
                        .filter(|m| m.role == Role::User)
                        .map(|m| &m.content)
                        .collect::<Vec<_>>(),
                    users.iter().collect::<Vec<_>>()
                );
            }
        })
        .await
        .unwrap();
    }

    #[test]
    fn queue_commands_and_preview_preserve_busy_slash_drafts() {
        use crepuscularity_tui::ratatui::{backend::TestBackend, Terminal};
        let agent = Arc::new(Mutex::new(rx4::Agent::new()));
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new();
        app.busy = true;
        for text in ["one", "two", "/model"] {
            app.input = text.into();
            busy_enter(&mut app, KeyModifiers::NONE, &agent, &tx);
        }
        assert_eq!(app.input, "/model");
        let mut template = load_template(None).unwrap();
        let height = app.inline_height(40, 24);
        app.prepare_frame(&mut template, 40, height);
        let mut terminal = Terminal::new(TestBackend::new(40, height)).unwrap();
        terminal
            .draw(|frame| template.draw(frame, frame.area()).unwrap())
            .unwrap();
        let output: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(output.contains("2 queued · ↑ undo · one"), "{output}");
        app.handle_rx4_event(Rx4Event::MessageDelta {
            delta: "before".into(),
        });
        app.input = "/queue".into();
        busy_enter(&mut app, KeyModifiers::NONE, &agent, &tx);
        assert!(app
            .messages
            .last()
            .unwrap()
            .content
            .contains("1. one\n2. two"));
        app.handle_rx4_event(Rx4Event::MessageDelta {
            delta: " after".into(),
        });
        assert_eq!(app.messages[0].content, "before after");
        app.input = "/queue undo".into();
        busy_enter(&mut app, KeyModifiers::NONE, &agent, &tx);
        assert_eq!(app.input, "two");
        app.input = "/queue clear".into();
        busy_enter(&mut app, KeyModifiers::NONE, &agent, &tx);
        assert!(app.queued_prompts.is_empty() && app.busy);
    }

    #[tokio::test]
    async fn queue_stop_before_prompt_starts_does_not_run_or_accept_more_work() {
        let agent = Arc::new(Mutex::new(rx4::Agent::new()));
        let guard = agent.lock().await;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new();
        #[cfg(feature = "pi-compat")]
        let dir = tempfile::tempdir().unwrap();
        #[cfg(feature = "pi-compat")]
        {
            app.session = Some((PiSession::new("/project", "paused"), dir.path().into()));
        }
        app.input_history.clear();
        app.input = "first".into();
        app.submit_prompt(&agent, tx.clone());
        app.input = "queued".into();
        busy_enter(&mut app, KeyModifiers::NONE, &agent, &tx);
        app.cancel_turn();
        app.input = "draft".into();
        busy_enter(&mut app, KeyModifiers::NONE, &agent, &tx);
        drop(guard);
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(&event, AppEvent::Idle { retained_backups } if retained_backups.is_empty())
        );
        app.handle_event(event);
        app.dispatch_next(&agent, &tx);
        assert_eq!(app.input, "draft");
        assert!(!app.busy && app.queued_prompts.is_empty());
        assert!(agent.lock().await.messages_handle().read().is_empty());
        assert!(app.input_history.is_empty());
        #[cfg(feature = "pi-compat")]
        assert_eq!(app.session.unwrap().0.message_count(), 0);
    }

    #[test]
    fn prompt_exit_reports_each_retained_backup_even_after_failure_or_cancellation() {
        for (failed, cancelled) in [(false, false), (true, false), (false, true)] {
            let mut app = App::new();
            app.busy = true;
            if failed {
                app.handle_event(AppEvent::PromptFailed {
                    prompt: "retry".into(),
                });
            } else if cancelled {
                app.cancel_turn();
            }
            let start = app.messages.len();
            app.handle_event(AppEvent::Idle {
                retained_backups: vec!["/work/.rx4-one".into(), "/work/.rx4-two\n".into()],
            });
            app.handle_event(AppEvent::Idle {
                retained_backups: vec![],
            });
            assert!(!app.busy);
            let warnings = &app.messages[start..];
            assert_eq!(warnings.len(), 2);
            assert!(warnings.iter().all(|message| message.role == "system"));
            assert_eq!(
                warnings[0].content,
                r#"Retained backup (inspect before deleting): "/work/.rx4-one""#
            );
            assert_eq!(
                warnings[1].content,
                r#"Retained backup (inspect before deleting): "/work/.rx4-two\n""#
            );
        }
    }

    #[test]
    fn queue_failure_pauses_unsaved_followups_until_explicit_resume() {
        let engine = rx4::Agent::new();
        let mut app = App::new();
        app.steering = Some(crate::app::Steering::new(&engine));
        let agent = Arc::new(Mutex::new(engine));
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        app.busy = true;
        app.input = "follow-up".into();
        busy_enter(&mut app, KeyModifiers::NONE, &agent, &tx);
        app.input = "missed steer".into();
        busy_enter(&mut app, KeyModifiers::ALT, &agent, &tx);
        app.handle_event(AppEvent::PromptFailed {
            prompt: "retry".into(),
        });
        app.handle_event(AppEvent::Idle {
            retained_backups: vec![],
        });
        app.dispatch_next(&agent, &tx);
        assert!(app.queue_paused && !app.busy);
        assert_eq!(app.input, "retry");
        assert_eq!(app.queued_prompts, ["missed steer", "follow-up"]);
        app.mcp_connecting = true;
        app.submit_prompt(&agent, tx.clone());
        assert_eq!(app.pending_mcp_prompt.take().as_deref(), Some("retry"));
        app.handle_event(AppEvent::Idle {
            retained_backups: vec![],
        });
        app.dispatch_next(&agent, &tx);
        assert!(!app.busy);
        handle_slash_command(&mut app, "/queue resume", &agent, &tx);
        assert_eq!(app.pending_mcp_prompt.as_deref(), Some("missed steer"));
        assert_eq!(app.queued_prompts, ["follow-up"]);
    }

    #[test]
    fn background_tools_show_work_instead_of_protocol_details() {
        assert_eq!(
            tool_detail(
                "web_fetch",
                r#"{"url":"https://example.org/path?q=private"}"#
            ),
            "example.org"
        );
        assert_eq!(tool_result_summary("read", "one\ntwo\n…[truncated, retrieve full output with retrieve_context_artifact reference ctxa-1]", false), "2+ lines");
        assert_eq!(
            tool_detail("spawn_agent", r#"{"prompt":"review tests"}"#),
            "review tests"
        );
        assert_eq!(
            tool_detail(
                "spawn_agent",
                r#"{"prompt":"long instructions","name":"reviewer"}"#
            ),
            "reviewer"
        );
        assert_eq!(
            tool_result_summary(
                "bash",
                "[running in background] bash has not finished yet. Continue with other work",
                false
            ),
            "running in background"
        );
        assert_eq!(
            tool_result_summary("spawn_agent", "quota exceeded", true),
            "quota exceeded"
        );
    }

    #[test]
    fn prompt_startup_rejects_missing_or_blank_requests_before_initialization() {
        for prompt in [None, Some(String::new()), Some(" \n\t".to_string())] {
            let error = run_tui_prompt(crate::exec::ExecArgs {
                prompt,
                ..Default::default()
            })
            .unwrap_err();
            assert_eq!(error.to_string(), "empty prompt");
        }
    }

    #[test]
    fn prompt_startup_reports_invalid_workspace_before_initialization() {
        // A child of this source file cannot be a working directory.
        let cwd = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/tui.rs/not-a-directory");
        let error = run_tui_prompt(crate::exec::ExecArgs {
            prompt: Some("Inspect the project".to_string()),
            cwd: Some(cwd.clone()),
            ..Default::default()
        })
        .unwrap_err();
        assert!(error
            .to_string()
            .starts_with(&format!("cannot use --cwd {}:", cwd.display())));
    }

    #[test]
    fn approval_shortcut_accepts_tilde_only_at_an_empty_idle_prompt() {
        let mut app = App::new();
        for modifiers in [KeyModifiers::NONE, KeyModifiers::SHIFT] {
            assert!(approval_shortcut(&app, KeyCode::Char('~'), modifiers));
            app.input = "draft".into();
            assert!(!approval_shortcut(&app, KeyCode::Char('~'), modifiers));
            app.input.clear();
            app.busy = true;
            assert!(!approval_shortcut(&app, KeyCode::Char('~'), modifiers));
            app.busy = false;
            app.selecting_model = true;
            assert!(!approval_shortcut(&app, KeyCode::Char('~'), modifiers));
            app.selecting_model = false;
        }
        for code in [KeyCode::Tab, KeyCode::BackTab, KeyCode::Char('`')] {
            assert!(!approval_shortcut(&app, code, KeyModifiers::NONE));
        }
        assert!(!approval_shortcut(
            &app,
            KeyCode::Char('~'),
            KeyModifiers::ALT
        ));
    }

    #[cfg(feature = "pi-compat")]
    #[tokio::test]
    async fn background_result_survives_jsonl_restore_and_reaches_inference() {
        use rx4::agent::{ToolCall, ToolDefinition, ToolEffect, ToolRegistry, ToolResult};
        use rx4::provider::{Message, Provider, ProviderError, StreamEvent, StreamResult};
        use std::time::Duration;

        #[derive(Default)]
        struct RecordingProvider(parking_lot::Mutex<Vec<Vec<Message>>>);

        #[async_trait::async_trait]
        impl Provider for RecordingProvider {
            fn id(&self) -> &str {
                "recording"
            }

            fn name(&self) -> &str {
                "recording"
            }

            async fn stream(
                &self,
                messages: &[Message],
                _system: &Option<String>,
                _model: &str,
                _tools: &[serde_json::Value],
                _reasoning_effort: Option<&str>,
            ) -> Result<StreamResult, ProviderError> {
                let mut seen = self.0.lock();
                let first = seen.is_empty();
                seen.push(messages.to_vec());
                let mut events = if first {
                    ["slow", "fast"]
                        .into_iter()
                        .map(|name| {
                            Ok(StreamEvent::ToolCall(ToolCall {
                                id: name.into(),
                                name: name.into(),
                                arguments: "{}".into(),
                            }))
                        })
                        .collect::<Vec<_>>()
                } else {
                    vec![Ok(StreamEvent::Delta("finished".into()))]
                };
                events.push(Ok(StreamEvent::Done));
                Ok(Box::new(futures::stream::iter(events)))
            }
        }

        for is_error in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut app = App::new();
            let session = PiSession::new("/project", "recording-model");
            app.session = Some((session, dir.path().to_path_buf()));
            let registry = ToolRegistry::new();
            for (name, delay) in [("slow", 100), ("fast", 0)] {
                registry.register(
                    ToolDefinition::new_boxed(
                        name,
                        "fixture",
                        "{}",
                        Box::new(move |_ctx, _args| {
                            Box::pin(async move {
                                if delay > 0 {
                                    tokio::time::sleep(Duration::from_millis(delay)).await;
                                }
                                if is_error && name == "slow" {
                                    ToolResult::err(name, "oracle failed: cobalt unavailable")
                                } else {
                                    ToolResult::ok(name, format!("{name}: cobalt vault"))
                                }
                            })
                        }),
                    )
                    .with_effect(ToolEffect::Read),
                );
            }
            let provider = Arc::new(RecordingProvider::default());
            let mut agent = rx4::Agent::new();
            agent.set_provider(provider.clone());
            agent.set_tools(registry);
            agent.set_policy(rx4::permissions::Policy::full_access());
            agent.async_tools.sync_window = Duration::from_millis(5);
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            subscribe_agent_events(&mut agent, tx);
            agent.prompt("Run both tools").await.unwrap();
            let engine_messages = agent.messages_handle().read().clone();
            let background = engine_messages
                .iter()
                .find(|message| {
                    message.role == Role::User && message.content.contains("<background_result")
                })
                .unwrap();
            assert!(background.content.contains(if is_error {
                "oracle failed: cobalt unavailable"
            } else {
                "slow: cobalt vault"
            }));
            assert!(background.content.contains(if is_error {
                "status=\"error\""
            } else {
                "status=\"done\""
            }));
            while let Ok(event) = rx.try_recv() {
                app.handle_event(event);
            }
            app.flush_session();
            let path = app
                .session
                .as_mut()
                .unwrap()
                .0
                .save_jsonl(dir.path())
                .unwrap();
            let loaded = PiSession::load_jsonl(&path).unwrap();
            for chat in [&app.messages, &restored_chat(&loaded)] {
                assert!(chat
                    .iter()
                    .all(|m| !m.content.contains("<background_result")));
                assert!(chat
                    .iter()
                    .any(|m| m.tool_name == "slow" && m.content == "running in background"));
                assert!(chat.iter().any(|m| m.tool_name == "slow"
                    && if is_error {
                        m.role == "error" && m.content == "oracle failed: cobalt unavailable"
                    } else {
                        m.content == "done"
                    }));
            }
            assert_eq!(
                loaded
                    .entries
                    .iter()
                    .filter(|entry| matches!(
                        &entry.entry_type,
                        PiEntryType::Message { role: Role::User, content, tool_call_id: None }
                            if content == &background.content
                    ))
                    .count(),
                1,
                "the exact engine background user message must be persisted once"
            );
            let mut resumed = rx4::Agent::new();
            resumed.set_provider(provider.clone());
            restore_agent_session(&mut resumed, &loaded).unwrap();
            resumed.prompt("What did the oracle report?").await.unwrap();
            let seen = provider.0.lock();
            let continued = seen.last().unwrap();
            assert_eq!(continued.iter().filter(|m| *m == background).count(), 1);
            for id in ["slow", "fast"] {
                let results = continued
                    .iter()
                    .filter(|m| m.role == Role::Tool && m.tool_call_id.as_deref() == Some(id))
                    .collect::<Vec<_>>();
                assert_eq!(results.len(), 1, "tool results must not be duplicated");
                assert_eq!(
                    results[0],
                    engine_messages
                        .iter()
                        .find(|m| { m.role == Role::Tool && m.tool_call_id.as_deref() == Some(id) })
                        .unwrap()
                );
                assert!(results[0].content.contains(if id == "slow" {
                    "[running in background]"
                } else {
                    "fast: cobalt vault"
                }));
            }
        }
    }

    #[cfg(feature = "pi-compat")]
    #[test]
    fn resume_fills_only_missing_tool_results_before_next_turn_and_at_eof() {
        use rx4::provider::Message;

        let mut session = PiSession::new("/project", "session-model");
        session.append_message(Role::User, "run the build");
        for id in ["1", "2"] {
            session.append(PiEntryType::Custom {
                extension: pi::TOOL_CALL_EXTENSION.into(),
                payload: serde_json::json!({"id": id, "name": "bash", "arguments": "{}"}),
            });
        }
        session.append_tool_result("2", "compiled");
        session.append_message(Role::User, "run the tests");
        session.append(PiEntryType::Custom {
            extension: pi::TOOL_CALL_EXTENSION.into(),
            payload: serde_json::json!({"id": "1", "name": "bash", "arguments": "{}"}),
        });

        let mut agent = rx4::Agent::new();
        restore_agent_session(&mut agent, &session).unwrap();
        agent.append_message(Message::user("continue"));
        let handle = agent.messages_handle();
        let messages = handle.read();
        assert_eq!(messages.len(), 8);
        assert_eq!(messages[1].tool_calls.len(), 2);
        assert_eq!(messages[2], Message::tool("2", "compiled"));
        for index in [3, 6] {
            assert_eq!(messages[index].tool_call_id.as_deref(), Some("1"));
            assert!(messages[index].content.contains("interrupted"));
            assert_eq!(messages[index + 1].role, Role::User);
        }
    }

    #[cfg(feature = "pi-compat")]
    #[tokio::test]
    async fn resumed_context_reaches_provider_without_rewriting_jsonl_or_model() {
        use rx4::provider::{Message, Provider, ProviderError, StreamEvent, StreamResult};

        #[derive(Default)]
        struct RecordingProvider(parking_lot::Mutex<Vec<(Vec<Message>, String)>>);

        #[async_trait::async_trait]
        impl Provider for RecordingProvider {
            fn id(&self) -> &str {
                "recording"
            }

            fn name(&self) -> &str {
                "recording"
            }

            async fn stream(
                &self,
                messages: &[Message],
                _system: &Option<String>,
                model: &str,
                _tools: &[serde_json::Value],
                _reasoning_effort: Option<&str>,
            ) -> Result<StreamResult, ProviderError> {
                self.0.lock().push((messages.to_vec(), model.to_string()));
                Ok(Box::new(futures::stream::iter([
                    Ok(StreamEvent::Delta("remembered".into())),
                    Ok(StreamEvent::Done),
                ])))
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let mut session = PiSession::new("/project", "session-model");
        session.append_message(
            Role::User,
            "The north vault is cobalt; the south vault is amber.",
        );
        let calls = vec![
            rx4::agent::ToolCall {
                id: "east-read".into(),
                name: "read".into(),
                arguments: r#"{"path":"east.txt"}"#.into(),
            },
            rx4::agent::ToolCall {
                id: "west-read".into(),
                name: "read".into(),
                arguments: r#"{"path":"west.txt"}"#.into(),
            },
        ];
        for call in &calls {
            session.append(PiEntryType::Custom {
                extension: pi::TOOL_CALL_EXTENSION.into(),
                payload: serde_json::to_value(call).unwrap(),
            });
        }
        session.append_message(Role::Assistant, "I will inspect the east vault separately.");
        session.append(PiEntryType::Custom {
            extension: pi::TOOL_RESULT_EXTENSION.into(),
            payload: serde_json::json!({"id":"east-read", "content":"east is jade", "is_error":false}),
        });
        // Older sessions can also contain native tool-result messages.
        session.append_tool_result("west-read", "west is violet");
        session.append_message(Role::Assistant, "Only the north vault uses cobalt.");
        session.append_model_change("session-model", "later-session-model");
        let path = session.save_jsonl(dir.path()).unwrap();
        let prefix = std::fs::read(&path).unwrap();
        let mut loaded = PiSession::load_jsonl(&path).unwrap();

        let provider = Arc::new(RecordingProvider::default());
        let mut agent = rx4::Agent::new();
        agent.set_provider(provider.clone());
        agent.set_model("preferred-model");
        agent.append_message(Message::user("stale context must be replaced"));
        restore_agent_session(&mut agent, &loaded).unwrap();
        restore_agent_session(&mut agent, &loaded).unwrap();
        agent.prompt("Which vault uses cobalt?").await.unwrap();

        let expected = vec![
            Message::user("The north vault is cobalt; the south vault is amber."),
            Message::assistant_with_tools("I will inspect the east vault separately.", calls),
            Message::tool("east-read", "east is jade"),
            Message::tool("west-read", "west is violet"),
            Message::assistant("Only the north vault uses cobalt."),
            Message::user("Which vault uses cobalt?"),
        ];
        assert_eq!(
            *provider.0.lock(),
            vec![(expected, "preferred-model".into())]
        );
        assert_eq!(std::fs::read(&path).unwrap(), prefix);
        loaded.append_message(Role::User, "Which vault uses cobalt?");
        loaded.append_message(Role::Assistant, "remembered");
        assert_eq!(loaded.save_jsonl(dir.path()).unwrap(), path);
        let continued = std::fs::read(&path).unwrap();
        assert!(continued.starts_with(&prefix));
        assert_eq!(
            PiSession::load_jsonl(&path).unwrap().entry_count(),
            session.entry_count() + 2
        );
    }

    fn provider(id: &str) -> (crate::app::ConfiguredProvider, String) {
        (
            crate::app::ConfiguredProvider {
                id: id.to_string(),
                name: id.to_string(),
                client: Arc::new(OpenAIProvider::with_base_url(
                    "http://localhost",
                    "test",
                    id,
                    id,
                )),
            },
            "default-model".to_string(),
        )
    }

    #[test]
    fn startup_rail_follows_the_persisted_provider() {
        let providers = vec![provider("openai-codex"), provider("zai-coding-plan")];
        // A live-only model is absent from the offline registry, so the
        // persisted provider is the only way to pair it correctly.
        let prefs = host::Prefs {
            model: Some("glm-5.3-flash".to_string()),
            provider: Some("zai-coding-plan".to_string()),
            ..host::Prefs::default()
        };
        assert_eq!(
            preferred_provider_index(
                &providers,
                &ModelRegistry::new(),
                &prefs,
                Some("glm-5.3-flash")
            ),
            1
        );

        // Without a persisted provider the offline registry decides.
        let registry = ModelRegistry::from_models([host_model_info("zai-coding-plan", "glm-5.1")]);
        let prefs = host::Prefs {
            model: Some("glm-5.1".to_string()),
            ..host::Prefs::default()
        };
        assert_eq!(
            preferred_provider_index(&providers, &registry, &prefs, Some("glm-5.1")),
            1
        );

        // A provider that is no longer configured falls back to the first.
        let prefs = host::Prefs {
            provider: Some("gone".to_string()),
            ..host::Prefs::default()
        };
        assert_eq!(
            preferred_provider_index(&providers, &ModelRegistry::new(), &prefs, None),
            0
        );
    }
}
