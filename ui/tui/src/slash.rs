use std::path::PathBuf;
use std::sync::Arc;

use rx4::agent::Agent;
use rx4::mode::Scope;
use rx4::subagent::SubagentConfig;
use tokio::sync::Mutex;

use crate::app::{
    slash_description, todo_report, App, AppEvent, MAX_BUDGET_DURATION_SECONDS, MAX_BUDGET_TURNS,
};
use crate::host::{apply_scope, parse_host_scope, scope_usage};
#[cfg(feature = "mcp")]
use crate::mcp_config;
#[cfg(feature = "pi-compat")]
use crate::pi::{self, PiEntryType, PiSession};
use crate::provider_catalog;
use crate::providers::{providers_summary, push_system_message, run_login_from_tui};
#[cfg(feature = "pi-compat")]
use crate::tui::{restored_chat, session_files};

fn workspace_root(agent: &Arc<Mutex<Agent>>) -> PathBuf {
    agent
        .try_lock()
        .map(|locked| locked.workspace_root.clone())
        .unwrap_or_else(|_| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

pub(crate) fn plan_request(task: &str) -> String {
    format!(
        "Create a concrete implementation plan for: {task}\n\nInspect the relevant code and instructions first. Return the files to change, the ordered steps, risks, and verification commands. Do not modify the workspace."
    )
}

pub(crate) fn review_request(target: &str) -> String {
    format!(
        "Review {target} for correctness, security, regressions, and missing verification. Inspect the repository before reporting. Do not modify the workspace. Return only actionable findings, ordered by severity, with file paths and concise evidence; say explicitly when there are no findings."
    )
}

fn cost_limit_warning(agent: &Agent) -> &'static str {
    if agent.budget.as_ref().is_some_and(|b| b.max_cost.is_some())
        && agent.pricing_registry.get(&agent.model).is_none()
    {
        "\n\nNo price for this model. Its requests won't count toward the cost limit. Use /budget time or /budget turns."
    } else {
        ""
    }
}

pub(crate) fn budget_summary(agent: &Agent) -> String {
    match &agent.budget {
        Some(budget) => format!(
            "Budget: max_cost={}, max_duration={}, max_turns={}{}",
            budget
                .max_cost
                .map_or_else(|| "unset".into(), |v| format!("${v:.4}")),
            budget
                .max_duration_seconds
                .map_or_else(|| "unset".into(), |v| format!("{v}s")),
            agent.max_tool_iterations,
            cost_limit_warning(agent)
        ),
        None => format!(
            "No cost/time budget set; max_turns={}",
            agent.max_tool_iterations
        ),
    }
}

pub(crate) fn apply_budget_command(agent: &mut Agent, arg: &str) -> String {
    let words: Vec<&str> = arg.split_whitespace().collect();
    if words == ["clear"] {
        agent.budget = None;
        agent.max_tool_iterations = rx4::guardrails::MAX_TOOL_ITERATIONS_DEFAULT;
        return format!(
            "Budget cleared; max_turns reset to {}.",
            rx4::guardrails::MAX_TOOL_ITERATIONS_DEFAULT
        );
    }

    let (kind, value) = match words.as_slice() {
        [value] => ("cost", *value),
        [kind, value] => (*kind, *value),
        _ => {
            return "Usage: /budget [<cost>|cost <usd>|time <seconds>|turns <count>|clear]"
                .to_string()
        }
    };

    match kind {
        "cost" => match value.parse::<f64>() {
            Ok(cost) if cost.is_finite() && cost > 0.0 => {
                let mut budget = agent.budget.clone().unwrap_or_default();
                budget.max_cost = Some(cost);
                agent.budget = Some(budget);
                format!(
                    "Budget max_cost set to ${cost:.4}{}",
                    cost_limit_warning(agent)
                )
            }
            _ => "Invalid cost; use a positive finite USD amount.".to_string(),
        },
        "time" | "duration" => match value.parse::<u64>() {
            Ok(seconds) if seconds > 0 => {
                let capped = seconds.min(MAX_BUDGET_DURATION_SECONDS);
                let mut budget = agent.budget.clone().unwrap_or_default();
                budget.max_duration_seconds = Some(capped);
                agent.budget = Some(budget);
                if capped == seconds {
                    format!("Budget max_duration set to {capped}s")
                } else {
                    format!(
                        "Budget max_duration capped at {MAX_BUDGET_DURATION_SECONDS}s (requested {seconds}s)"
                    )
                }
            }
            _ => "Invalid duration; use a positive number of seconds.".to_string(),
        },
        "turns" => match value.parse::<usize>() {
            Ok(turns) if turns > 0 => {
                let capped = turns.min(MAX_BUDGET_TURNS);
                agent.max_tool_iterations = capped;
                if capped == turns {
                    format!("Budget max_turns set to {capped}")
                } else {
                    format!("Budget max_turns capped at {MAX_BUDGET_TURNS} (requested {turns})")
                }
            }
            _ => "Invalid turns; use a positive integer.".to_string(),
        },
        _ => "Usage: /budget [<cost>|cost <usd>|time <seconds>|turns <count>|clear]".to_string(),
    }
}

#[cfg(feature = "search")]
pub(crate) const SEARCH_RESULT_LIMIT: usize = 8;
#[cfg(feature = "search")]
pub(crate) const SEARCH_TEXT_LIMIT: usize = 600;

pub(crate) fn clean_search_text(value: &str, limit: usize) -> String {
    let mut text: String = value
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    if text.chars().count() > limit {
        text = text.chars().take(limit.saturating_sub(1)).collect();
        text.push('…');
    }
    text
}

#[cfg(feature = "pi-compat")]
pub(crate) fn is_reserved_command(name: &str) -> bool {
    let slash = format!("/{name}");
    crate::app::SLASH_COMMANDS
        .iter()
        .any(|(command, _)| *command == slash)
        || matches!(name, "sessions" | "resume")
}

/// Returns true only for an extension command. Native commands always retain priority.
#[cfg(feature = "pi-compat")]
pub(crate) struct PendingExtensionCommand {
    pub name: String,
    pub result: std::sync::mpsc::Receiver<Result<pi::extensions::CommandEffects, String>>,
}

#[cfg(feature = "pi-compat")]
pub(crate) fn handle_extension_command(
    app: &mut App,
    input: &str,
    agent: &Arc<Mutex<Agent>>,
    _tx: &tokio::sync::mpsc::UnboundedSender<AppEvent>,
    runtime: Option<&pi::extensions::ExtensionRuntime>,
) -> bool {
    let Some(runtime) = runtime else { return false };
    let (command, args) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
    let Some(name) = command.strip_prefix('/') else {
        return false;
    };
    if matches!(name, "commands" | "help") {
        let filter = args.trim().trim_start_matches('/');
        let descriptions: Vec<_> = runtime
            .commands()
            .iter()
            .filter(|command| filter.is_empty() || command.name == filter)
            .map(|command| format!("/{} — {} (Pi extension)", command.name, command.description))
            .collect();
        if !descriptions.is_empty() {
            push_system_message(app, descriptions.join("\n"));
            if !filter.is_empty() {
                app.clear_input();
                return true;
            }
        }
        return false;
    }
    if is_reserved_command(name)
        || !runtime
            .commands()
            .iter()
            .any(|command| command.name == name)
    {
        return false;
    }
    app.clear_input();
    app.slash_suggestions.clear();
    let result = if app.busy || app.providers_connecting || app.pi_command.is_some() {
        Err(anyhow::anyhow!(
            "Pi commands require an idle, connected agent"
        ))
    } else {
        match agent.try_lock() {
            Ok(agent) => runtime.start_command(&agent, name, args),
            Err(_) => Err(anyhow::anyhow!("Pi commands require an idle agent")),
        }
    };
    match result {
        Ok(result) => {
            app.pi_command = Some(PendingExtensionCommand {
                name: name.into(),
                result,
            });
            push_system_message(app, format!("Pi /{name} running · Esc or Ctrl+C cancels"));
        }
        Err(error) => push_system_message(app, format!("Pi /{name} failed: {error}")),
    }
    true
}

#[cfg(feature = "pi-compat")]
pub(crate) fn poll_extension_command(
    app: &mut App,
    agent: &Arc<Mutex<Agent>>,
    tx: &tokio::sync::mpsc::UnboundedSender<AppEvent>,
) {
    let Some(pending) = &app.pi_command else {
        return;
    };
    let result = match pending.result.try_recv() {
        Ok(result) => result,
        Err(std::sync::mpsc::TryRecvError::Empty) => return,
        Err(_) => Err("Pi command disconnected".into()),
    };
    let name = app.pi_command.take().unwrap().name;
    app.pi_dialog = None;
    match result {
        Ok(effects) => {
            if let Some(new_name) = &effects.session_name {
                if let Ok(locked) = agent.try_lock() {
                    locked.session_handle().write().name.clone_from(new_name);
                }
                let saved = match &mut app.session {
                    Some((session, dir)) => {
                        session.append_session_name(new_name);
                        // Metadata-only commands have no turn-end flush. Save now.
                        session.save_jsonl(dir).map(|_| ())
                    }
                    None => Err(std::io::Error::other("no host session is available")),
                };
                if let Err(error) = saved {
                    push_system_message(
                        app,
                        format!(
                            "Pi /{name}: session name changed in memory but was not saved: {error}"
                        ),
                    );
                    return;
                }
            }
            for notification in effects.notifications {
                push_system_message(
                    app,
                    format!(
                        "Pi {}: {}",
                        notification.level,
                        clean_search_text(&notification.message, 600)
                    ),
                );
            }
            if let Some(prompt) = effects.prompt {
                // Reuse the normal host submission path, including oracle framing,
                // native hooks, scope checks, approvals and cancellation.
                app.input = prompt;
                app.submit_prompt(agent, tx.clone());
            }
        }
        Err(error) => push_system_message(app, format!("Pi /{name} failed: {error}")),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn file_history(agent: &Mutex<Agent>, command: &str, arg: &str) -> String {
    let mut args = arg.split_whitespace().peekable();
    let preview = command == "/changes";
    let redo = command == "/restore" || (preview && args.next_if_eq(&"restore").is_some());
    let count = args.next().unwrap_or("1").parse::<usize>();
    let Ok(n @ 1..) = count else {
        return "Expected a positive number of file-changing turns.".into();
    };
    if args.next().is_some() {
        return "Usage: /changes [restore] [count], /undo [count] or /restore [count]".into();
    }
    let Ok(mut agent) = agent.try_lock() else {
        return "Wait for the current turn to finish.".into();
    };
    let (undoable, redoable) = agent.file_checkpoint_counts();
    if n > if redo { redoable } else { undoable } {
        return format!("Eligible file turns: {undoable} to undo, {redoable} to restore. Only this session’s built-in edits in Git worktrees are tracked.");
    }
    let (action, result) = match (preview, redo) {
        (true, false) => ("Would undo", agent.preview_undo(n)),
        (true, true) => ("Would restore", agent.preview_redo(n)),
        (false, false) => ("Undid", agent.undo(n)),
        (false, true) => ("Restored", agent.redo(n)),
    };
    let mut message = match result {
        Ok(paths) => {
            let files = paths
                .iter()
                .map(|path| format!("{path:?}"))
                .collect::<Vec<_>>()
                .join("\n");
            format!("{action} {n} file-changing turn(s):\n{files}")
        }
        Err(error) => format!("File history: {error}"),
    };
    for path in agent.take_file_checkpoint_backups() {
        message.push('\n');
        message.push_str(&crate::app::backup_warning(&path));
    }
    message
}

pub(crate) fn handle_slash_command(
    app: &mut App,
    cmd: &str,
    agent: &Arc<Mutex<Agent>>,
    tx: &tokio::sync::mpsc::UnboundedSender<AppEvent>,
) {
    let parts: Vec<&str> = cmd.splitn(2, ' ').collect();
    let command = parts[0];
    let arg = parts.get(1).copied().unwrap_or("");
    app.clear_input();
    app.slash_suggestions.clear();

    match command {
        "/quit" | "/exit" => {}
        "/undo" | "/restore" | "/changes" => {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            let message = file_history(agent, command, arg);
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            let message = String::from("File history requires Linux or macOS.");
            push_system_message(app, message);
        }
        "/queue" => match arg.trim() {
            "" | "list" if !app.queued_prompts.is_empty() => {
                let rows = app
                    .queued_prompts
                    .iter()
                    .enumerate()
                    .map(|(i, text)| format!("{}. {text}", i + 1))
                    .collect::<Vec<_>>()
                    .join("\n");
                let actions = "/queue undo · /queue clear · /queue resume";
                push_system_message(app, format!("Queued follow-ups:\n{rows}\n{actions}"));
            }
            "" | "list" | "undo" | "clear" | "resume" if app.queued_prompts.is_empty() => {
                push_system_message(app, "Queue is empty.");
            }
            "undo" => {
                app.take_back_prompt();
            }
            "clear" => app.clear_queue(),
            "resume" => {
                app.queue_paused = false;
                app.dispatch_next(agent, tx);
            }
            _ => push_system_message(app, "Usage: /queue [list|undo|clear|resume]"),
        },
        "/clear" => {
            if let Some(a) = &app.agent {
                if let Ok(agent) = a.try_lock() {
                    app.cost_baseline = agent.total_cost();
                }
            }
            app.messages.clear();
            app.input_tokens = 0;
            app.output_tokens = 0;
            app.cache_read_tokens = 0;
            app.cache_write_tokens = 0;
            app.cost = 0.0;
        }
        "/help" | "/commands" => {
            if command == "/commands" && !arg.is_empty() {
                let name = if arg.starts_with('/') {
                    arg.to_string()
                } else {
                    format!("/{arg}")
                };
                let description = slash_description(&name);
                push_system_message(
                    app,
                    if description.is_empty() {
                        format!("Unknown command: {name}. Type /commands to list commands.")
                    } else {
                        format!("{name} — {description}")
                    },
                );
                return;
            }
            push_system_message(
                app,
                format!(
                    "Commands\n\
                    /providers (or /provider, /auth) — browse providers\n\
                    /apikey <provider> (or /keys) — show API-key setup\n\
                    /login [provider] — OAuth sign in\n\
                    /config — interactive config\n\
                    /model [name] — switch model\n\
                    {} — scope modes\n\
                    /plan <task> — read-only plan\n\
                    /review [target] — read-only review\n\
                    /sessions [query] — list or search saved sessions\n\
                    /resume <n> — resume a session\n\
                    /subagent spawn|list|cancel — manage subagents\n\
                    /budget [cost|time|turns|clear] — usage limits\n\
                    /approvals ask|bypass — tool-call y/n prompts\n\
                    /plan-approval ask|bypass|off — plan gating\n\
                    /mcp — MCP tools\n\
                    /search — web search\n\
                    /todo [item] — read or append .tasks/TODO.md\n\
                    /todos — show the agent's todo list\n\
                    /memory [query] — search MEMORY.md and memory/*.md\n\
                    /changes [restore] [n] — preview file undo or restore\n\
                    /undo [n] /restore [n] — undo or redo eligible file edits\n\
                    /clear — reset conversation\n\
                    /cost — show cost\n\
                    /usage — local usage stats\n\
                    /queue [list|undo|clear|resume] — manage follow-ups\n\
                    /commands [name] — command help\n\
                    /help — this message\n\
                    /quit (/exit) — exit\n\n\
                    Keys: ↑/↓ select suggestion, Tab insert, Enter apply · \
                    while busy: Enter queue, Alt+Enter steer, ↑ take back last, Esc stop and clear queue · \
                    Esc/Ctrl+C interrupt · Ctrl+L clear · Shift+Enter newline \
                    · Alt+Shift+←/→ scope · Shift+Tab effort · Ctrl+B header",
                    scope_usage().replacen("Usage: ", "", 1)
                ),
            );
        }
        "/login" => {
            if arg.is_empty() {
                app.open_login_menu();
            } else {
                let result = run_login_from_tui(Some(arg));
                push_system_message(
                    app,
                    match result {
                        Ok(()) => {
                            "Login complete. Restart tk to load the new provider.".to_string()
                        }
                        Err(error) => format!("Login failed: {error}"),
                    },
                );
            }
        }
        "/providers" | "/provider" | "/auth" => {
            if arg.is_empty() {
                app.open_provider_menu();
            } else if let Some(provider) = provider_catalog::find(arg) {
                app.apikey.open(provider);
            } else {
                push_system_message(
                    app,
                    format!("Unknown provider: {arg}. Use /providers and type to search."),
                );
            }
        }
        "/apikey" | "/keys" => {
            if let Some(provider) = provider_catalog::find(arg) {
                app.apikey.open(provider);
            } else if arg.is_empty() {
                app.open_provider_menu();
            } else {
                push_system_message(
                    app,
                    format!("Unknown API-key provider: {arg}. Use /providers and type to search."),
                );
            }
        }
        "/config" => {
            let config_parts: Vec<&str> = arg.splitn(2, ' ').collect();
            let subcommand = config_parts.first().copied().unwrap_or("");
            let rest = config_parts.get(1).copied().unwrap_or("");
            match subcommand {
                // No subcommand: open the interactive config menu (QoL).
                "" => {
                    app.open_config();
                }
                "show" => {
                    let summary = providers_summary(app);
                    push_system_message(app, summary);
                }
                "login" => {
                    if rest.is_empty() {
                        app.open_login_menu();
                    } else {
                        let result = run_login_from_tui(Some(rest));
                        push_system_message(
                            app,
                            match result {
                                Ok(()) => "Login complete. Restart tk to load the new provider."
                                    .to_string(),
                                Err(error) => format!("Login failed: {error}"),
                            },
                        );
                    }
                }
                "model" if !rest.is_empty() => {
                    handle_slash_command(app, &format!("/model {rest}"), agent, tx);
                }
                "scope" if !rest.is_empty() => {
                    handle_slash_command(app, &format!("/scope {rest}"), agent, tx);
                }
                _ => push_system_message(
                    app,
                    "Usage: /config | /config show | /config login [provider] | /config model <name> | /config scope <name>",
                ),
            }
        }
        "/model" => {
            if arg.is_empty() {
                app.open_model_selector();
                app.refresh_remote_model_choices(tx.clone());
            } else {
                #[cfg(feature = "pi-compat")]
                app.append_session(PiEntryType::ModelChange {
                    from: app.model.clone(),
                    to: arg.to_string(),
                });
                let model = arg.to_string();
                app.select_model(&model);
                push_system_message(app, format!("Model set to: {arg}"));
            }
        }
        "/usage" => {
            push_system_message(app, app.usage.describe());
            push_system_message(
                app,
                telekinesis_router::format_table(&telekinesis_router::load_log()),
            );
        }
        "/cost" => {
            app.refresh_cost();
            push_system_message(app, format!(
                    "Main input: {} tokens (cached reads: {}, cache writes: {}), Output: {} tokens, Cache hit: {:.1}%, Main-only harness estimate: ${:.4} (may omit unpriced models and nested work; not an invoice)",
                    app.input_tokens,
                    app.cache_read_tokens,
                    app.cache_write_tokens,
                    app.output_tokens,
                    if app.input_tokens == 0 { 0.0 } else { app.cache_read_tokens as f64 * 100.0 / app.input_tokens as f64 },
                    app.cost
                ));
            push_system_message(app, app.usage.describe());
        }
        "/sessions" => {
            #[cfg(feature = "pi-compat")]
            {
                let files = session_files();
                if files.is_empty() {
                    push_system_message(
                        app,
                        "No sessions yet. Start a conversation to create one.",
                    );
                    return;
                }
                let query = arg.trim().to_lowercase();
                let lines = files
                    .iter()
                    .enumerate()
                    .filter_map(|(index, path)| {
                        let session = PiSession::load_jsonl(path).ok();
                        let model = session
                            .as_ref()
                            .map(|session| session.header.model.clone())
                            .unwrap_or_else(|| "?".to_string());
                        let count = session
                            .as_ref()
                            .map(|session| session.message_count())
                            .unwrap_or(0);
                        let stamp = std::fs::metadata(path)
                            .and_then(|metadata| metadata.modified())
                            .ok()
                            .map(|modified| {
                                chrono::DateTime::<chrono::Utc>::from(modified)
                                    .format("%m-%d %H:%M")
                                    .to_string()
                            })
                            .unwrap_or_else(|| "?".to_string());
                        let name = path
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        let display_name = session
                            .as_ref()
                            .and_then(|session| session.session_name())
                            .unwrap_or_default();
                        let matches = query.is_empty()
                            || model.to_lowercase().contains(&query)
                            || name.to_lowercase().contains(&query)
                            || display_name.to_lowercase().contains(&query)
                            || session.as_ref().is_some_and(|session| {
                                session.entries.iter().any(|entry| {
                                    matches!(&entry.entry_type, PiEntryType::Message {
                                        role: rx4::provider::Role::User, content, ..
                                    } if content.to_lowercase().contains(&query))
                                })
                            });
                        matches.then(|| {
                            let title = if display_name.is_empty() {
                                String::new()
                            } else {
                                format!(" · {display_name}")
                            };
                            format!(
                                "  [{}] {stamp} · {model} · {count} messages{title} · {name}",
                                index + 1
                            )
                        })
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                if lines.is_empty() {
                    push_system_message(app, "No matching sessions.");
                    return;
                }
                push_system_message(
                    app,
                    format!("Sessions (newest first)\n{lines}\n\nResume with /resume <n>"),
                );
            }
            #[cfg(not(feature = "pi-compat"))]
            {
                push_system_message(app, "Sessions require the pi-compat feature.");
            }
        }
        "/resume" => {
            #[cfg(feature = "pi-compat")]
            {
                let Ok(index) = arg.parse::<usize>() else {
                    push_system_message(app, "Usage: /resume <n> — list sessions with /sessions");
                    return;
                };
                if !app.queued_prompts.is_empty() {
                    push_system_message(
                        app,
                        "Cannot switch sessions with queued prompts. Use /queue resume to run them here or /queue clear to discard them, then retry /resume <n>.",
                    );
                    return;
                }
                let files = session_files();
                let Some(path) = files.get(index.wrapping_sub(1)) else {
                    push_system_message(
                        app,
                        format!("No session {index}. List sessions with /sessions."),
                    );
                    return;
                };
                match PiSession::load_jsonl(path) {
                    Ok(mut session) => {
                        let Ok(mut agent) = agent.try_lock() else {
                            push_system_message(
                                app,
                                "Cannot resume while the agent is busy. Try again when it is idle.",
                            );
                            return;
                        };
                        let load_status = session.integrity_status().to_string();
                        let dir = pi::pi_sessions_dir(&std::env::current_dir().unwrap_or_default());
                        if session.prepare_resume() {
                            if let Err(error) = session.save_jsonl(&dir) {
                                push_system_message(
                                    app,
                                    format!("Failed to save recovered session: {error}"),
                                );
                                return;
                            }
                        }
                        if let Err(error) = crate::tui::restore_agent_session(&mut agent, &session)
                        {
                            push_system_message(app, format!("Cannot resume session: {error}"));
                            return;
                        }
                        app.todos = session.todos();
                        app.messages = restored_chat(&session);
                        app.session = Some((session, dir));
                        push_system_message(
                            app,
                            format!(
                                "Resumed session {} (load status: {load_status})",
                                path.file_name()
                                    .map(|name| name.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| path.display().to_string())
                            ),
                        );
                    }
                    Err(error) => {
                        push_system_message(app, format!("Failed to load session: {error}"));
                    }
                }
            }
            #[cfg(not(feature = "pi-compat"))]
            {
                push_system_message(app, "Sessions require the pi-compat feature.");
            }
        }
        "/scope" => {
            let scope = match parse_host_scope(arg) {
                Ok(scope) => scope,
                Err(message) => {
                    push_system_message(app, message);
                    return;
                }
            };
            if let Ok(mut agent) = agent.try_lock() {
                apply_scope(&mut agent, scope);
            }
            app.agent_mode = scope.name().to_string();
            app.persist_prefs();
            push_system_message(app, format!("Scope set to: {}", scope.name()));
        }
        "/plan" => {
            if arg.is_empty() {
                push_system_message(app, "Usage: /plan <task>".to_string());
                return;
            }
            if let Ok(mut agent) = agent.try_lock() {
                apply_scope(&mut agent, Scope::Plan);
            }
            app.agent_mode = Scope::Plan.name().to_string();
            app.persist_prefs();
            app.input = plan_request(arg);
            app.submit_prompt(agent, tx.clone());
        }
        "/review" => {
            if let Ok(mut agent) = agent.try_lock() {
                apply_scope(&mut agent, Scope::Research);
            }
            app.agent_mode = Scope::Research.name().to_string();
            app.persist_prefs();
            let target = if arg.is_empty() {
                "the current workspace"
            } else {
                arg
            };
            app.input = review_request(target);
            app.submit_prompt(agent, tx.clone());
        }
        "/mcp" => {
            #[cfg(not(feature = "mcp"))]
            {
                push_system_message(
                    app,
                    "MCP is compiled out of this tk. Rebuild with --features mcp (or full).",
                );
            }
            #[cfg(feature = "mcp")]
            {
                let path = mcp_config::config_path()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "(no home directory; MCP config not loaded)".to_string());
                let body = if app.mcp_connecting {
                    format!("Connecting to MCP servers…\nConfig: {path}")
                } else if app.mcp_tools.is_empty() {
                    format!(
                        "No MCP tools connected.\nConfig: {path}\nFormat: {{\"servers\":[{{\"name\":\"fs\",\"transport\":\"stdio\",\"command\":\"npx\",\"args\":[\"-y\",\"@modelcontextprotocol/server-filesystem\",\".\"]}}]}}\nRemote HTTP/SSE: put url+transport=http|sse in config (host loader documents it; engine stdio works today)."
                    )
                } else {
                    format!(
                        "MCP tools ({}):\n{}\nConfig: {path}",
                        app.mcp_tools.len(),
                        app.mcp_tools.join("\n"),
                    )
                };
                push_system_message(app, body);
            }
        }
        "/search" => {
            #[cfg(feature = "search")]
            {
                push_system_message(
                    app,
                    "web_search is registered. Ask the agent to search; there is no separate /search runner.",
                );
            }
            #[cfg(not(feature = "search"))]
            {
                push_system_message(
                    app,
                    "Search is compiled out of this tk. Rebuild with --features search (or full).",
                );
            }
        }
        "/todo" => {
            let workspace = workspace_root(agent);
            let msg = if arg.is_empty() {
                crate::memory::read_todo(&workspace)
            } else {
                match crate::memory::append_todo(&workspace, arg) {
                    Ok(added) => added,
                    Err(error) => error,
                }
            };
            push_system_message(app, msg);
        }
        "/memory" => {
            let workspace = workspace_root(agent);
            let msg = if arg.is_empty() {
                crate::memory::profile_pager(&workspace).unwrap_or_else(|| {
                    "No MEMORY.md yet. Add durable notes there; /memory <query> searches MEMORY.md, memory/*.md, and .tasks/TODO.md.".to_string()
                })
            } else {
                crate::memory::format_search(&crate::memory::search_memory(&workspace, arg))
            };
            push_system_message(app, msg);
        }
        "/todos" => {
            let state = app
                .agent
                .as_ref()
                .and_then(|agent| agent.try_lock().ok().map(|agent| agent.todos()));
            let body = todo_report(state.as_ref().unwrap_or(&app.todos));
            push_system_message(app, body);
        }
        "/budget" => {
            let msg = if let Some(a) = &app.agent {
                if let Ok(mut agent) = a.try_lock() {
                    if arg.is_empty() {
                        budget_summary(&agent)
                    } else {
                        apply_budget_command(&mut agent, arg)
                    }
                } else {
                    "Agent busy; retry the budget command when idle.".to_string()
                }
            } else {
                "No agent.".to_string()
            };
            push_system_message(app, msg);
        }
        "/approvals" => match arg.trim() {
            "ask" => app.set_tool_approval_bypass(false),
            "bypass" => app.set_tool_approval_bypass(true),
            "" => push_system_message(
                app,
                if app.tool_approval_bypassed() {
                    "Tool approval: automatic (policy/scope and plugin vetoes still apply). Shift+` (~) at an empty idle prompt or /approvals ask enables prompts."
                } else {
                    "Tool approval: ask (y allow, n deny). Shift+` (~) at an empty idle prompt or /approvals bypass disables prompts."
                },
            ),
            _ => push_system_message(app, "Usage: /approvals ask|bypass"),
        },
        "/plan-approval" => match arg {
            "ask" | "on" => {
                if app.plan_prompt {
                    app.resolve_plan(false);
                }
                if let Ok(mut agent) = agent.try_lock() {
                    let (plan_approver, plan_rx) = rx4::permissions::ChannelPlanApprover::pair();
                    agent.set_plan_approver(Arc::new(plan_approver));
                    app.plan_rx = Some(plan_rx);
                    push_system_message(
                        app,
                        "Whole-turn plan approval enabled (y approve, n reject).",
                    );
                } else {
                    push_system_message(app, "Agent busy; retry /plan-approval ask when idle.");
                }
            }
            "bypass" | "allow" => {
                if app.plan_prompt {
                    app.resolve_plan(false);
                }
                if let Ok(mut agent) = agent.try_lock() {
                    agent.set_plan_approver(Arc::new(rx4::permissions::AlwaysApprovePlan));
                    app.plan_rx = None;
                    push_system_message(app, "Whole-turn plan approval bypassed.");
                } else {
                    push_system_message(app, "Agent busy; retry /plan-approval bypass when idle.");
                }
            }
            "off" | "disable" => {
                if app.plan_prompt {
                    app.resolve_plan(false);
                }
                if let Ok(mut agent) = agent.try_lock() {
                    agent.clear_plan_approver();
                    app.plan_rx = None;
                    push_system_message(app, "Whole-turn plan approval disabled.");
                } else {
                    push_system_message(app, "Agent busy; retry /plan-approval off when idle.");
                }
            }
            "" => push_system_message(
                app,
                if app.plan_rx.is_some() {
                    "Whole-turn plan approval: ask (y approve, n reject)."
                } else {
                    "Whole-turn plan approval: bypassed or disabled. Use /plan-approval ask|bypass|off."
                },
            ),
            _ => push_system_message(app, "Usage: /plan-approval ask|bypass|off"),
        },
        "/subagent" => {
            let sub_parts: Vec<&str> = arg.splitn(2, ' ').collect();
            let sub = sub_parts.first().copied().unwrap_or("");
            let rest = sub_parts.get(1).copied().unwrap_or("");
            match sub {
                "spawn" => {
                    if let Some(mgr) = app.subagent_manager.clone() {
                        let prompt = rest.to_string();
                        let name = prompt
                            .split_whitespace()
                            .next()
                            .unwrap_or("subagent")
                            .to_string();
                        push_system_message(app, format!("Spawning subagent '{name}'..."));
                        let workspace =
                            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                        let result = mgr.lock().spawn_background(
                            SubagentConfig {
                                name: name.clone(),
                                workspace_isolation: true,
                                ..SubagentConfig::default()
                            },
                            &prompt,
                            &workspace,
                        );
                        push_system_message(
                            app,
                            match result {
                                Ok(handle) => {
                                    format!("Subagent {name} running — id: {}", handle.id())
                                }
                                Err(error) => format!("Subagent error: {error}"),
                            },
                        );
                    } else {
                        push_system_message(app, "Subagent manager not initialized.".to_string());
                    }
                }
                "list" => {
                    let body = app.subagent_manager.as_ref().map(|mgr| {
                        let mgr = mgr.lock();
                        let handles = mgr.list();
                        if handles.is_empty() {
                            "No subagents.".to_string()
                        } else {
                            handles
                                .iter()
                                .map(|h| {
                                    format!(
                                        "{}: {} [{:?}] depth={} children={} descendants={}",
                                        h.id(),
                                        h.name(),
                                        h.status(),
                                        h.depth(),
                                        h.children().len(),
                                        h.descendant_count()
                                    )
                                })
                                .collect::<Vec<_>>()
                                .join("\n")
                        }
                    });
                    if let Some(body) = body {
                        push_system_message(app, body);
                    }
                }
                "cancel" => {
                    if rest.is_empty() {
                        push_system_message(app, "Usage: /subagent cancel <id>".to_string());
                    } else if let Some(mgr) = app.subagent_manager.as_ref() {
                        let body = match mgr.lock().cancel(rest) {
                            Ok(()) => format!("Cancelled subagent {rest}."),
                            Err(e) => format!("Cancel failed: {e}"),
                        };
                        push_system_message(app, body);
                    }
                }
                _ => {
                    push_system_message(
                        app,
                        "Usage: /subagent spawn <prompt> | list | cancel <id>".to_string(),
                    );
                }
            }
        }
        _ => {
            push_system_message(
                app,
                format!("Unknown command: {command}. Type /help for available commands."),
            );
        }
    }
}

#[cfg(all(test, feature = "pi-compat"))]
mod tests {
    use super::*;

    #[test]
    fn session_names_are_listed_searched_and_restored() {
        const CHILD: &str = "TK_SESSION_NAMES_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "slash::tests::session_names_are_listed_searched_and_restored",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("HOME", home.path())
                .current_dir(home.path())
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let dir = pi::pi_sessions_dir(&std::env::current_dir().unwrap());
        let mut named = PiSession::new("/project", "named-model");
        named.append_session_name("obsolete");
        named.append_session_name("  Daily\nwork\u{1b}  ");
        let named_path = named.save_jsonl(&dir).unwrap();
        let mut other = PiSession::new("/project", "other-model");
        let other_path = other.save_jsonl(&dir).unwrap();
        let mut cleared = PiSession::new("/project", "cleared-model");
        cleared.append_session_name("obsolete cleared name");
        cleared.append_session_name("");
        let cleared_path = cleared.save_jsonl(&dir).unwrap();
        let mut app = App::new();
        let agent = Arc::new(Mutex::new(Agent::new()));
        agent.try_lock().unwrap().hooks = Some(rx4::HookRegistry::new());
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        handle_slash_command(&mut app, "/sessions DAILY WORK", &agent, &tx);
        let listing = &app.messages.last().unwrap().content;
        assert!(listing.contains("Daily work"));
        assert!(listing.contains("named-model"));
        assert!(!listing.contains("other-model"));
        assert!(!listing.contains("\u{1b}"));
        handle_slash_command(&mut app, "/sessions obsolete", &agent, &tx);
        assert_eq!(
            app.messages.last().unwrap().content,
            "No matching sessions."
        );
        for (path, expected) in [
            (named_path, "Daily work"),
            (other_path, ""),
            (cleared_path, ""),
        ] {
            let files = session_files();
            let index = files.iter().position(|file| *file == path).unwrap() + 1;
            agent
                .try_lock()
                .unwrap()
                .append_message(rx4::provider::Message::user("previous session"));
            handle_slash_command(&mut app, &format!("/resume {index}"), &agent, &tx);
            let locked = agent.try_lock().unwrap();
            assert_eq!(locked.message_count(), 0);
            assert_eq!(locked.session_handle().read().name, expected);
            assert!(locked.hooks.is_some());
        }
    }
}
