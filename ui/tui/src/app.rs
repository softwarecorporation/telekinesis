use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use crepuscularity_tui::ratatui::text::Line;
use crepuscularity_tui::{Template, TemplateContext, TemplateValue};
use futures::StreamExt;
use parking_lot::Mutex as ParkingMutex;
use rx4::agent::{Agent, AgentError, Event as Rx4Event, ToolSource};
use rx4::permissions::{Decision, PlanDecision, PlanProposal};
use rx4::provider::{Provider, Role};
use rx4::subagent::{SubagentManager, SubagentStatus};
use rx4::{ModelInfo, ModelRegistry, TodoState, TodoStatus};
use tokio::sync::Mutex;

use crate::channel_approver::{ApprovalMode, PendingApproval};
use crate::host::{self, load_history, save_history, save_prefs, Prefs};
use crate::host_events::{EventExt, HostSurface};
use crate::markdown;
use crate::models::{
    context_window_for_model, fetch_codex_models, fetch_live_models, fetch_models_dev_fallback,
    fetch_openrouter_models, host_model_info, live_models_targets, oauth_model_info,
    offline_codex_models, PI_OPENAI_GPT5,
};
#[cfg(feature = "pi-compat")]
use crate::pi::{PiEntryType, PiSession};
use crate::provider_catalog;
use crate::providers::{
    configured_provider_id, providers_summary, push_system_message, run_login_from_tui,
};
use crate::tui::{
    bounded_plan_preview, tool_color, tool_detail, tool_result_summary, wrap_scrollback_line,
};

pub(crate) const SPINNER_FRAMES: [&str; 10] = [
    "\u{280B}", "\u{2819}", "\u{2839}", "\u{2838}", "\u{283C}", "\u{2834}", "\u{2826}", "\u{2827}",
    "\u{2807}", "\u{280F}",
];

pub(crate) const LARGE_PASTE_LINES: usize = 10;
pub(crate) const LARGE_PASTE_CHARS: usize = 1000;
pub(crate) const PLAN_PREVIEW_MAX_LINES: usize = 24;
pub(crate) const PLAN_PREVIEW_LINE_LIMIT: usize = 400;
pub(crate) const MAX_BUDGET_DURATION_SECONDS: u64 = 24 * 60 * 60;
pub(crate) const MAX_BUDGET_TURNS: usize = rx4::guardrails::MAX_TOOL_ITERATIONS_CEILING;
/// Coalesce `git ls-files` searches while the user types an `@` mention.
pub(crate) const FILE_SEARCH_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(150);
/// Throttle JSONL session appends (fsync per tool event is wasteful).
pub(crate) const SESSION_PERSIST_INTERVAL: std::time::Duration =
    std::time::Duration::from_millis(500);
/// How long the picker claims a provider-model refresh is still in flight.
pub(crate) const MODELS_REFRESH_HINT: std::time::Duration = std::time::Duration::from_secs(2);

/// (command, description) — pi-style autocomplete shows the description next
/// to each command name.
pub(crate) const SLASH_COMMANDS: &[(&str, &str)] = &[
    ("/login", "sign in with a provider"),
    ("/providers", "browse and configure providers"),
    ("/provider", "alias for /providers"),
    ("/apikey", "show API-key setup for a provider"),
    ("/keys", "alias for /apikey"),
    ("/auth", "alias for /providers"),
    ("/config", "interactive config menu"),
    ("/model", "pick or set the model"),
    (
        "/scope",
        if cfg!(feature = "computer-use") {
            "coding · research · plan · ask · computer_use"
        } else {
            "coding · research · plan · ask"
        },
    ),
    ("/plan", "read-only implementation plan"),
    ("/review", "read-only review of the workspace"),
    ("/subagent", "spawn · list · cancel subagents"),
    ("/budget", "set cost, time, or turn limits"),
    ("/approvals", "ask before tool calls, or bypass"),
    ("/plan-approval", "approve or bypass whole-turn plans"),
    (
        "/mcp",
        if cfg!(feature = "mcp") {
            "list MCP tools + config help"
        } else {
            "requires rebuild --features mcp (or full)"
        },
    ),
    (
        "/search",
        if cfg!(feature = "search") {
            "web_search tool (darash)"
        } else {
            "requires rebuild --features search (or full)"
        },
    ),
    ("/todo", "read or append .tasks/TODO.md"),
    ("/todos", "show the agent's todo list"),
    ("/memory", "search MEMORY.md and memory/*.md"),
    ("/changes", "preview file undo: /changes [restore] [count]"),
    ("/undo", "undo eligible file changes: /undo [count]"),
    ("/restore", "redo undone file changes: /restore [count]"),
    ("/clear", "clear messages and reset cost"),
    ("/cost", "show cost breakdown"),
    ("/usage", "local request/token totals per provider"),
    (
        "/commands",
        "list commands (with /commands <name> for usage)",
    ),
    ("/help", "list commands and keys"),
    ("/quit", "quit"),
    ("/exit", "quit"),
    ("/queue", "list, undo, clear or resume paused follow-ups"),
];

pub(crate) fn slash_description(command: &str) -> &'static str {
    SLASH_COMMANDS
        .iter()
        .find(|(name, _)| *name == command)
        .map(|(_, description)| *description)
        .unwrap_or("")
}

pub(crate) fn context_color(pct: usize) -> &'static str {
    if pct >= 90 {
        "red-400"
    } else if pct >= 70 {
        "amber-400"
    } else {
        "green-400"
    }
}

pub(crate) fn effort_color(effort: &str) -> &'static str {
    match effort {
        "low" => "green-400",
        "medium" => "blue-400",
        "high" => "amber-400",
        _ => "fuchsia-400",
    }
}

pub(crate) fn format_tokens(count: usize) -> String {
    if count < 1000 {
        count.to_string()
    } else if count < 10000 {
        format!("{:.1}k", count as f64 / 1000.0)
    } else if count < 1000000 {
        format!("{}k", count / 1000)
    } else {
        format!("{:.1}M", count as f64 / 1000000.0)
    }
}

pub(crate) fn project_name() -> String {
    std::env::current_dir()
        .ok()
        .and_then(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "-".to_string())
}

pub(crate) fn git_branch() -> String {
    std::process::Command::new("git")
        .args(["branch", "--show-current"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|branch| branch.trim().to_string())
        .filter(|branch| !branch.is_empty())
        .unwrap_or_else(|| "-".to_string())
}

pub(crate) fn spinner_frame(start: Instant) -> &'static str {
    let elapsed = start.elapsed().as_millis();
    let idx = ((elapsed / 100) % SPINNER_FRAMES.len() as u128) as usize;
    SPINNER_FRAMES[idx]
}

pub(crate) fn file_query(input: &str) -> Option<&str> {
    let token = input
        .rsplit_once(char::is_whitespace)
        .map_or(input, |(_, token)| token);
    token.strip_prefix('@')
}

pub(crate) fn matching_slash_commands(input: &str) -> Vec<String> {
    if input.starts_with('/') && !input.contains(char::is_whitespace) {
        SLASH_COMMANDS
            .iter()
            .filter(|(command, _)| command.starts_with(input))
            .map(|(command, _)| (*command).to_string())
            .collect()
    } else {
        Vec::new()
    }
}

/// Port of pi's fuzzy matcher (`packages/tui/src/fuzzy.ts`): subsequence match
/// with word-boundary and consecutive-match bonuses, plus a letter↔digit swap
/// fallback ("gpt55" finds "gpt-5.5"). Lower score = better match; `None` when
/// the query does not match the text at all.
pub(crate) fn fuzzy_match(query: &str, text: &str) -> Option<i64> {
    let query: Vec<char> = query.to_lowercase().chars().collect();
    let text: Vec<char> = text.to_lowercase().chars().collect();
    if query.is_empty() {
        return Some(0);
    }
    if query.len() > text.len() {
        return None;
    }

    fn score_query(query: &[char], text: &[char]) -> Option<i64> {
        let mut query_index = 0usize;
        let mut score = 0i64;
        let mut last_match: Option<usize> = None;
        let mut consecutive = 0i64;
        for (index, &character) in text.iter().enumerate() {
            if query_index >= query.len() {
                break;
            }
            if character == query[query_index] {
                let is_word_boundary =
                    index == 0 || matches!(text[index - 1], ' ' | '-' | '_' | '.' | '/' | ':');
                if last_match.is_some_and(|last| last + 1 == index) {
                    consecutive += 1;
                    score -= consecutive * 5;
                } else {
                    consecutive = 0;
                    if let Some(last) = last_match {
                        score += (index - last - 1) as i64 * 2;
                    }
                }
                if is_word_boundary {
                    score -= 10;
                }
                score += (index as i64) / 10;
                last_match = Some(index);
                query_index += 1;
            }
        }
        if query_index < query.len() {
            return None;
        }
        if query == text {
            score -= 100;
        }
        Some(score)
    }

    let primary = score_query(&query, &text);
    if primary.is_some() {
        return primary;
    }

    // pi's swap fallback: a query that is entirely letters+digits can also be
    // tried with the letter/digit halves swapped ("gpt55" ↔ "55gpt").
    let letters: String = query.iter().filter(|c| c.is_alphabetic()).collect();
    let digits: String = query.iter().filter(|c| c.is_ascii_digit()).collect();
    if !letters.is_empty()
        && !digits.is_empty()
        && query
            .iter()
            .all(|c| c.is_alphabetic() || c.is_ascii_digit())
    {
        let swapped = if query[0].is_alphabetic() {
            format!("{digits}{letters}")
        } else {
            format!("{letters}{digits}")
        };
        if let Some(score) = score_query(&swapped.chars().collect::<Vec<_>>(), &text) {
            return Some(score + 5);
        }
    }
    primary
}

/// Filter and rank `items` by fuzzy match quality (pi's `fuzzyFilter`): whitespace
/// and `/`-separated tokens must all match, best matches first.
pub(crate) fn fuzzy_filter<'a, T>(
    items: &'a [T],
    query: &str,
    text_of: impl Fn(&T) -> String,
) -> Vec<&'a T> {
    let query = query.trim();
    if query.is_empty() {
        return items.iter().collect();
    }
    let tokens: Vec<&str> = query
        .split(|character: char| character.is_whitespace() || character == '/')
        .filter(|token| !token.is_empty())
        .collect();
    if tokens.is_empty() {
        return items.iter().collect();
    }
    let mut results: Vec<(&'a T, i64)> = items
        .iter()
        .filter_map(|item| {
            let text = text_of(item);
            let mut total = 0i64;
            for token in &tokens {
                total += fuzzy_match(token, &text)?;
            }
            Some((item, total))
        })
        .collect();
    results.sort_by_key(|(_, score)| *score);
    results.into_iter().map(|(item, _)| item).collect()
}

pub(crate) fn search_files(query: &str, limit: usize) -> Vec<String> {
    let Ok(output) = std::process::Command::new("git")
        .args(["ls-files", "-co", "--exclude-standard", "-z"])
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let query = query.to_ascii_lowercase();
    output
        .stdout
        .split(|byte| *byte == 0)
        .filter_map(|path| std::str::from_utf8(path).ok())
        .filter(|path| path.to_ascii_lowercase().contains(&query))
        .take(limit)
        .map(str::to_string)
        .collect()
}

pub(crate) fn blink_cursor(start: Instant) -> &'static str {
    if (start.elapsed().as_millis() / 500).is_multiple_of(2) {
        "▏"
    } else {
        " "
    }
}

/// One model source's answer: the provider it speaks for and what it listed.
type ModelAnswer = Vec<(String, Vec<ModelInfo>)>;

/// One source's contribution to the picker; the app merges and dedups.
/// `replaces_provider` marks a list the provider itself published.
fn send_model_choices(
    tx: &tokio::sync::mpsc::UnboundedSender<AppEvent>,
    provider: String,
    infos: Vec<ModelInfo>,
    replaces_provider: bool,
) {
    let _ = tx.send(AppEvent::ModelChoices {
        provider,
        // An empty answer taught us nothing, so the offline entries stay.
        authoritative: replaces_provider && !infos.is_empty(),
        models: infos,
    });
}

/// Offline catalog for one provider: the codex list, the provider spec's
/// models, or pi's OpenAI GPT-5 family. Used until the provider answers.
fn offline_models_for(provider: &ConfiguredProvider) -> Vec<ModelInfo> {
    let mut models = Vec::new();
    if provider.id == "openai-codex" {
        models.extend(offline_codex_models().map(|id| host_model_info("openai-codex", id)));
    }
    if let Some(spec) = provider_catalog::by_id(&provider.id) {
        models.extend(
            spec.models
                .iter()
                .map(|id| host_model_info(&provider.id, id)),
        );
    }
    if provider.id == "openai" {
        models.extend(
            PI_OPENAI_GPT5
                .iter()
                .map(|id| host_model_info("openai", id)),
        );
    }
    models
}

/// Glyph for one engine-owned todo item in the host status block.
pub(crate) fn todo_mark(status: &TodoStatus) -> &'static str {
    match status {
        TodoStatus::Pending => "·",
        TodoStatus::InProgress => "▸",
        TodoStatus::PendingVerification => "?",
        TodoStatus::Completed => "✔",
    }
}

fn todo_status_label(status: &TodoStatus) -> &'static str {
    match status {
        TodoStatus::Pending => "pending",
        TodoStatus::InProgress => "in progress",
        TodoStatus::PendingVerification => "needs verification",
        TodoStatus::Completed => "done",
    }
}

/// One-line todo progress for the status area.
pub(crate) fn todo_summary(state: &TodoState) -> String {
    let done = state
        .items
        .iter()
        .filter(|item| item.status == TodoStatus::Completed)
        .count();
    format!("todos · {done}/{} done", state.items.len())
}

/// `/todo` body: the model's own task list, as the engine holds it.
pub(crate) fn todo_report(state: &TodoState) -> String {
    if state.items.is_empty() {
        return "No todos. The agent records multi-step work here with the `todo` tool."
            .to_string();
    }
    let mut lines = vec![todo_summary(state)];
    for item in &state.items {
        lines.push(format!(
            "  {} {} — {}",
            todo_mark(&item.status),
            item.content,
            todo_status_label(&item.status)
        ));
    }
    lines.join("\n")
}

pub(crate) fn load_template(path: Option<&std::ffi::OsStr>) -> anyhow::Result<Template> {
    match path {
        Some(path) => Template::from_path(PathBuf::from(path)).map_err(|e| anyhow::anyhow!("{e}")),
        None => Ok(Template::from_source(include_str!("../shell.crepus"))),
    }
}

pub(crate) struct ChatMessage {
    pub(crate) role: String,
    pub(crate) content: String,
    pub(crate) is_tool: bool,
    pub(crate) tool_name: String,
    pub(crate) tool_call_id: String,
    pub(crate) is_streaming: bool,
}

fn needs_block_break(previous_was_tool: bool, is_tool: bool) -> bool {
    previous_was_tool && !is_tool
}

fn starts_with_blank(lines: &[Line<'static>]) -> bool {
    lines
        .first()
        .is_some_and(|line| line.to_string().trim().is_empty())
}

fn close_streaming_assistant(messages: &mut [ChatMessage]) {
    if let Some(message) = messages
        .iter_mut()
        .rev()
        .find(|message| message.role == "assistant" && message.is_streaming)
    {
        message.is_streaming = false;
    }
}

fn open_assistant_after_tools(messages: &mut Vec<ChatMessage>) {
    // Steering and /queue can add rows in the middle of a streamed reply.
    if messages
        .iter()
        .rev()
        .find(|m| m.is_tool || m.role == "assistant")
        .is_some_and(|m| m.is_streaming && !m.is_tool)
    {
        return;
    }
    close_streaming_assistant(messages);
    messages.push(ChatMessage {
        role: "assistant".to_string(),
        content: String::new(),
        is_tool: false,
        tool_name: String::new(),
        tool_call_id: String::new(),
        is_streaming: true,
    });
}

fn render_scrollback_message(message: ChatMessage, width: usize) -> Vec<Line<'static>> {
    use crepuscularity_tui::ratatui::style::Color;

    if message.is_tool {
        let color = if message.role == "error" {
            Color::Red
        } else {
            tool_color(&message.tool_name)
        };
        let text = if message.content.is_empty() {
            message.tool_name
        } else {
            format!("{} {}", message.tool_name, message.content)
        };
        wrap_scrollback_line("| ", &text, width, color)
    } else if message.role == "user" {
        message
            .content
            .lines()
            .enumerate()
            .flat_map(|(index, line)| {
                wrap_scrollback_line(
                    if index == 0 { "> " } else { "  " },
                    line,
                    width,
                    Color::Cyan,
                )
            })
            .collect()
    } else if message.role == "error" {
        message
            .content
            .lines()
            .flat_map(|line| wrap_scrollback_line("", line, width, Color::Red))
            .collect()
    } else if message.content.trim().is_empty() {
        Vec::new()
    } else {
        markdown::render(&message.content, width)
    }
}

#[derive(Clone)]
pub(crate) struct ConfiguredProvider {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) client: Arc<dyn Provider>,
}

#[derive(Clone)]
pub(crate) struct ModelChoice {
    pub(crate) id: String,
    pub(crate) provider: String,
}

pub(crate) struct App {
    pub(crate) input: String,
    /// Character index of the edit cursor inside `input` (pi-style editing).
    pub(crate) cursor: usize,
    /// (input, cursor) snapshots before each edit for Ctrl+Z undo (pi-style).
    pub(crate) undo_stack: Vec<(String, usize)>,
    pub(crate) pastes: Vec<String>,
    pub(crate) messages: Vec<ChatMessage>,
    pub(crate) model: String,
    pub(crate) effort: String,
    pub(crate) model_choices: Vec<ModelChoice>,
    pub(crate) model_context_windows: HashMap<String, usize>,
    pub(crate) model_registry: ModelRegistry,
    pub(crate) model_choice: Option<usize>,
    pub(crate) selecting_model: bool,
    pub(crate) providers: Vec<ConfiguredProvider>,
    pub(crate) provider_choice: usize,
    pub(crate) busy: bool,
    pub(crate) auto_scroll: bool,
    pub(crate) scroll_offset: usize,
    pub(crate) input_history: Vec<String>,
    pub(crate) history_index: Option<usize>,
    pub(crate) history_draft: String,
    pub(crate) file_suggestions: Vec<String>,
    pub(crate) file_choice: usize,
    pub(crate) pending_file_query: Option<String>,
    /// Debounce deadline for the in-flight `@` file search.
    pub(crate) file_search_deadline: Option<Instant>,
    /// Last JSONL session flush, for throttling appends.
    pub(crate) last_persist: Option<Instant>,
    pub(crate) slash_suggestions: Vec<String>,
    pub(crate) slash_choice: usize,
    pub(crate) input_tokens: usize,
    pub(crate) output_tokens: usize,
    pub(crate) cache_read_tokens: usize,
    pub(crate) cache_write_tokens: usize,
    pub(crate) cost: f64,
    /// rx4 keeps a session-wide cost total; this baseline makes `/clear`
    /// reset the host view without duplicating pricing logic.
    pub(crate) cost_baseline: f64,
    pub(crate) spinner_start: Instant,
    model_round: usize,
    pub(crate) cursor_start: Instant,
    pub(crate) show_header: bool,
    pub(crate) permission_prompt: bool,
    pub(crate) permission_tool: String,
    /// Ones-shot reply channel while UI waits for y/n.
    pub(crate) permission_respond: Option<std::sync::mpsc::SyncSender<Decision>>,
    /// Whole-turn plan approval gate (rx4 owns the blocking wait).
    pub(crate) plan_prompt: bool,
    pub(crate) plan_rows: Vec<String>,
    pub(crate) plan_respond: Option<tokio::sync::oneshot::Sender<PlanDecision>>,
    pub(crate) session_name: String,
    pub(crate) context_pct: usize,
    pub(crate) context_tokens: usize,
    pub(crate) context_window: usize,
    pub(crate) agent: Option<Arc<Mutex<Agent>>>,
    pub(crate) steering: Option<Steering>,
    stop_prompt: Option<tokio::sync::oneshot::Sender<()>>,
    pub(crate) cancellation_requested: bool,
    pub(crate) event_rx: Option<tokio::sync::mpsc::UnboundedReceiver<AppEvent>>,
    pub(crate) approval_rx: Option<std::sync::mpsc::Receiver<PendingApproval>>,
    pub(crate) plan_rx: Option<tokio::sync::mpsc::Receiver<PendingPlanApproval>>,
    /// Auto-approved plans (plan_display): shown while the agent works.
    pub(crate) auto_plan_rx: Option<tokio::sync::mpsc::UnboundedReceiver<PendingPlanApproval>>,
    pub(crate) active_plan: Vec<String>,
    pub(crate) approval_mode: Option<ApprovalMode>,
    pub(crate) usage: crate::model_mode::UsageLedger,
    pub(crate) separate_child_model: bool,
    #[cfg(feature = "pi-compat")]
    pub(crate) pi_command: Option<crate::slash::PendingExtensionCommand>,
    #[cfg(feature = "pi-compat")]
    pub(crate) pi_dialog: Option<crate::pi::extensions::UiRequest>,
    #[cfg(feature = "pi-compat")]
    pub(crate) pi_dialog_input: String,
    #[cfg(feature = "pi-compat")]
    pub(crate) pi_dialog_choice: usize,
    /// Interactive `/config` menu state.
    pub(crate) config: crate::config_menu::ConfigMenu,
    /// Searchable provider/API-key catalog, distinct from runtime config.
    /// Searchable provider catalog menu — see provider_menu.rs.
    pub(crate) provider_menu: crate::provider_menu::ProviderMenu,
    /// OAuth login provider selector (crepuscularity-rendered).
    pub(crate) login_menu: crate::login_menu::LoginMenu,
    /// API-key management panel (keychain save/delete) — see apikey.rs.
    pub(crate) apikey: crate::apikey::ApikeyPanel,
    /// Only the live TUI persists prefs; `App::new()` (tests) leaves them alone.
    pub(crate) prefs_enabled: bool,
    pub(crate) prompt_char: String,
    pub(crate) agent_mode: String,
    /// Fully-qualified MCP tool names registered at startup (`mcp__server__tool`).
    pub(crate) mcp_tools: Vec<String>,
    pub(crate) mcp_connecting: bool,
    pub(crate) pending_mcp_prompt: Option<String>,
    /// True while background provider setup is still connecting; prompts
    /// submitted in this window are queued instead of erroring.
    pub(crate) providers_connecting: bool,
    /// Deadline for the "refreshing provider models…" hint in the picker.
    pub(crate) models_refreshing_until: Option<Instant>,
    /// Current model metadata per provider: seeded from the offline catalog,
    /// replaced by what the provider lists, enriched by models.dev.
    pub(crate) provider_models: HashMap<String, Vec<ModelInfo>>,
    /// Provider that owns `model`, so a provider listing can tell whether the
    /// model in use is still offered without consulting the picker.
    pub(crate) model_provider: Option<String>,
    /// Engine-owned todo list, mirrored from rx4 `TodoUpdated` events.
    pub(crate) todos: TodoState,
    /// Model preferred by prefs, applied once providers connect.
    #[allow(dead_code)]
    pub(crate) pending_model: Option<String>,
    /// Pending prompts stay out of history and Pi until rx4 records them.
    pub(crate) queued_prompts: VecDeque<String>,
    pub(crate) queue_paused: bool,
    pub(crate) subagent_manager: Option<Arc<ParkingMutex<SubagentManager>>>,
    pub(crate) project: String,
    pub(crate) branch: String,
    pub(crate) branch_checked: Option<Instant>,
    #[cfg(feature = "pi-compat")]
    pub(crate) session: Option<(PiSession, PathBuf)>,
}

// The agent mutex is held throughout prompt(). Only rx4 can safely decide
// when all results for an assistant's tool calls have been recorded.
pub(crate) struct Steering {
    handle: rx4::agent::SteeringHandle,
    cancellation: rx4::agent::CancellationHandle,
}

impl Steering {
    pub(crate) fn new(agent: &Agent) -> Self {
        Self {
            handle: agent.steering_handle(),
            cancellation: agent.cancellation_handle(),
        }
    }
}

pub(crate) enum AppEvent {
    Rx4(Rx4Event),
    UserPrompt(String),
    BackgroundMessage(rx4::provider::Message),
    Error(String),
    PromptFailed {
        prompt: String,
    },
    FileSuggestions {
        query: String,
        paths: Vec<String>,
    },
    /// One model source's answer for a single provider. `authoritative` marks
    /// a list the provider itself published, which replaces the offline
    /// catalog entries for that provider.
    ModelChoices {
        provider: String,
        models: Vec<ModelInfo>,
        authoritative: bool,
    },
    #[allow(dead_code)]
    ProvidersReady(Vec<(ConfiguredProvider, String)>),
    Idle {
        retained_backups: Vec<PathBuf>,
    },
}

pub(crate) fn backup_warning(path: &std::path::Path) -> String {
    format!("Retained backup (inspect before deleting): {path:?}")
}

pub(crate) type PendingPlanApproval = (PlanProposal, tokio::sync::oneshot::Sender<PlanDecision>);

impl App {
    pub(crate) fn new() -> Self {
        Self {
            input: String::new(),
            cursor: 0,
            undo_stack: Vec::new(),
            pastes: Vec::new(),
            messages: Vec::new(),
            model: "no-model".to_string(),
            effort: "high".to_string(),
            model_choices: Vec::new(),
            model_context_windows: HashMap::new(),
            model_registry: ModelRegistry::new(),
            model_choice: None,
            selecting_model: false,
            providers: Vec::new(),
            provider_choice: 0,
            busy: false,
            auto_scroll: true,
            scroll_offset: 0,
            input_history: load_history(),
            history_index: None,
            history_draft: String::new(),
            file_suggestions: Vec::new(),
            file_choice: 0,
            pending_file_query: None,
            file_search_deadline: None,
            last_persist: None,
            slash_suggestions: Vec::new(),
            slash_choice: 0,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            cost: 0.0,
            cost_baseline: 0.0,
            spinner_start: Instant::now(),
            model_round: 0,
            cursor_start: Instant::now(),
            show_header: false,
            permission_prompt: false,
            permission_tool: String::new(),
            permission_respond: None,
            plan_prompt: false,
            plan_rows: Vec::new(),
            plan_respond: None,
            session_name: "default".to_string(),
            context_pct: 0,
            context_tokens: 0,
            context_window: 128_000,
            agent: None,
            steering: None,
            stop_prompt: None,
            cancellation_requested: false,
            event_rx: None,
            approval_rx: None,
            plan_rx: None,
            auto_plan_rx: None,
            active_plan: Vec::new(),
            approval_mode: None,
            usage: crate::model_mode::UsageLedger::default(),
            separate_child_model: false,
            #[cfg(feature = "pi-compat")]
            pi_command: None,
            #[cfg(feature = "pi-compat")]
            pi_dialog: None,
            #[cfg(feature = "pi-compat")]
            pi_dialog_input: String::new(),
            #[cfg(feature = "pi-compat")]
            pi_dialog_choice: 0,
            config: crate::config_menu::ConfigMenu::default(),
            provider_menu: crate::provider_menu::ProviderMenu::default(),
            login_menu: crate::login_menu::LoginMenu::default(),
            apikey: crate::apikey::ApikeyPanel::default(),
            prefs_enabled: false,
            prompt_char: ">".to_string(),
            agent_mode: "coding".to_string(),
            mcp_tools: Vec::new(),
            mcp_connecting: false,
            pending_mcp_prompt: None,
            providers_connecting: false,
            models_refreshing_until: None,
            provider_models: HashMap::new(),
            model_provider: None,
            todos: TodoState::default(),
            pending_model: None,
            queued_prompts: VecDeque::new(),
            queue_paused: false,
            subagent_manager: None,
            project: project_name(),
            branch: "-".to_string(),
            branch_checked: None,
            #[cfg(feature = "pi-compat")]
            session: None,
        }
    }

    pub(crate) fn refresh_branch(&mut self) {
        if self
            .branch_checked
            .is_none_or(|checked| checked.elapsed() >= std::time::Duration::from_secs(5))
        {
            self.branch = git_branch();
            self.branch_checked = Some(Instant::now());
        }
    }

    pub(crate) fn clear_input(&mut self) {
        self.input.clear();
        self.cursor = 0;
        self.pastes.clear();
    }

    pub(crate) fn expanded_input(&self) -> String {
        self.pastes
            .iter()
            .enumerate()
            .fold(self.input.clone(), |input, (index, paste)| {
                input.replace(&format!("[paste #{}]", index + 1), paste)
            })
    }

    /// Byte offset of the character-indexed cursor (pi-style editing).
    pub(crate) fn cursor_byte(&self) -> usize {
        self.input
            .char_indices()
            .nth(self.cursor)
            .map(|(byte, _)| byte)
            .unwrap_or(self.input.len())
    }

    /// Remember the pre-edit state for Ctrl+Z undo (pi's undo-stack).
    pub(crate) fn snapshot_undo(&mut self) {
        if self
            .undo_stack
            .last()
            .is_some_and(|(input, cursor)| *input == self.input && *cursor == self.cursor)
        {
            return;
        }
        self.undo_stack.push((self.input.clone(), self.cursor));
        if self.undo_stack.len() > 50 {
            self.undo_stack.remove(0);
        }
    }

    pub(crate) fn undo(&mut self) {
        if let Some((input, cursor)) = self.undo_stack.pop() {
            self.input = input;
            self.cursor = cursor;
        }
    }

    pub(crate) fn cursor_to_start(&mut self) {
        self.cursor = 0;
    }

    pub(crate) fn cursor_to_end(&mut self) {
        self.cursor = self.input.chars().count();
    }

    pub(crate) fn move_cursor(&mut self, delta: isize) {
        let len = self.input.chars().count() as isize;
        self.cursor = (self.cursor as isize + delta).clamp(0, len) as usize;
    }

    pub(crate) fn insert_at_cursor(&mut self, text: &str) {
        self.snapshot_undo();
        let byte = self.cursor_byte();
        self.input.insert_str(byte, text);
        self.cursor += text.chars().count();
    }

    pub(crate) fn delete_back_at_cursor(&mut self) {
        if self.cursor == 0 {
            return;
        }
        self.snapshot_undo();
        let byte = self.cursor_byte();
        let start = self.input[..byte]
            .char_indices()
            .next_back()
            .map(|(index, _)| index)
            .unwrap_or(0);
        self.input.replace_range(start..byte, "");
        self.cursor -= 1;
    }

    pub(crate) fn delete_forward_at_cursor(&mut self) {
        let byte = self.cursor_byte();
        if byte == self.input.len() {
            return;
        }
        self.snapshot_undo();
        let end = self.input[byte..]
            .char_indices()
            .nth(1)
            .map(|(index, _)| byte + index)
            .unwrap_or(self.input.len());
        self.input.replace_range(byte..end, "");
    }

    pub(crate) fn move_word(&mut self, delta: isize) {
        let chars: Vec<char> = self.input.chars().collect();
        let mut position = self.cursor as isize;
        if delta > 0 {
            while (position as usize) < chars.len() && !chars[position as usize].is_whitespace() {
                position += 1;
            }
            while (position as usize) < chars.len() && chars[position as usize].is_whitespace() {
                position += 1;
            }
        } else {
            if position > 0 {
                position -= 1;
            }
            while position > 0 && chars[position as usize].is_whitespace() {
                position -= 1;
            }
            while position > 0 && !chars[position as usize - 1].is_whitespace() {
                position -= 1;
            }
        }
        self.cursor = position.clamp(0, chars.len() as isize) as usize;
    }

    pub(crate) fn delete_word_back(&mut self) {
        let before = self.cursor;
        self.move_word(-1);
        let after = self.cursor;
        if after == before {
            return;
        }
        self.snapshot_undo();
        let start = self
            .input
            .char_indices()
            .nth(after)
            .map(|(index, _)| index)
            .unwrap_or(self.input.len());
        let end = self
            .input
            .char_indices()
            .nth(before)
            .map(|(index, _)| index)
            .unwrap_or(self.input.len());
        self.input.replace_range(start..end, "");
        self.cursor = after;
    }

    pub(crate) fn delete_to_start(&mut self) {
        if self.cursor == 0 {
            return;
        }
        self.snapshot_undo();
        let byte = self.cursor_byte();
        self.input.replace_range(..byte, "");
        self.cursor = 0;
    }

    pub(crate) fn delete_to_end(&mut self) {
        let byte = self.cursor_byte();
        if byte == self.input.len() {
            return;
        }
        self.snapshot_undo();
        self.input.truncate(byte);
    }

    pub(crate) fn paste(&mut self, pasted: &str) {
        let pasted: String = pasted
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace('\t', "    ")
            .chars()
            .filter(|character| *character == '\n' || !character.is_control())
            .collect();
        if pasted.is_empty() {
            return;
        }
        if pasted.split('\n').count() > LARGE_PASTE_LINES
            || pasted.chars().count() > LARGE_PASTE_CHARS
        {
            self.pastes.push(pasted);
            self.insert_at_cursor(&format!("[paste #{}]", self.pastes.len()));
        } else {
            self.insert_at_cursor(&pasted);
        }
        self.dismiss_suggestions();
    }

    pub(crate) fn insert_newline(&mut self) {
        self.insert_at_cursor("\n");
        self.file_suggestions.clear();
        self.pending_file_query = None;
        self.slash_suggestions.clear();
    }

    #[cfg(feature = "pi-compat")]
    pub(crate) fn persist(&mut self) -> std::io::Result<()> {
        if let Some((session, dir)) = &mut self.session {
            session.save_jsonl(dir)?;
        }
        Ok(())
    }

    #[cfg(feature = "pi-compat")]
    pub(crate) fn persist_with_error(&mut self) {
        if let Err(error) = self.persist() {
            self.messages.push(ChatMessage {
                role: "error".to_string(),
                content: format!("Session save failed: {error}"),
                is_tool: false,
                tool_name: String::new(),
                tool_call_id: String::new(),
                is_streaming: false,
            });
        }
    }

    #[cfg(feature = "pi-compat")]
    pub(crate) fn append_session(&mut self, entry: PiEntryType) {
        if let Some((session, _)) = &mut self.session {
            session.append(entry);
            // Throttle fsync-heavy JSONL appends: entries stay buffered in
            // memory and a final flush happens on turn end (Idle) and exit.
            let due = self
                .last_persist
                .is_none_or(|last| last.elapsed() >= SESSION_PERSIST_INTERVAL);
            if !due {
                return;
            }
            self.last_persist = Some(Instant::now());
            self.persist_with_error();
        }
    }

    /// Force-write any buffered session entries (turn end / exit).
    #[cfg(feature = "pi-compat")]
    pub(crate) fn flush_session(&mut self) {
        self.last_persist = Some(Instant::now());
        self.persist_with_error();
    }

    pub(crate) fn poll_pending_approvals(&mut self) {
        let Some(rx) = self.approval_rx.as_ref() else {
            return;
        };
        // One prompt at a time: later requests wait in the channel (their
        // tool workers stay blocked) until this one is answered. Replacing
        // the responder would drop it and silently deny that call.
        if self.permission_prompt {
            return;
        }
        if let Ok(pending) = rx.try_recv() {
            self.permission_prompt = true;
            let detail = tool_detail(&pending.tool_name, &pending.arguments);
            self.permission_tool = if detail.is_empty() {
                pending.tool_name
            } else {
                format!("{} {detail}", pending.tool_name)
            };
            self.permission_respond = Some(pending.respond);
        }
    }

    pub(crate) fn poll_pending_plan_approvals(&mut self) {
        if let Some(rx) = self.plan_rx.as_mut() {
            while let Ok((proposal, respond)) = rx.try_recv() {
                self.plan_prompt = true;
                self.plan_rows = bounded_plan_preview(&proposal);
                self.plan_respond = Some(respond);
                self.auto_scroll = false;
                self.scroll_offset = 0;
            }
        }
        if let Some(rx) = self.auto_plan_rx.as_mut() {
            while let Ok((proposal, _respond)) = rx.try_recv() {
                // A single command is already visible in the transcript.
                self.active_plan = if proposal.calls.len() > 1 {
                    bounded_plan_preview(&proposal)
                } else {
                    Vec::new()
                };
            }
        }
    }

    pub(crate) fn resolve_permission(&mut self, allow: bool) {
        if let Some(tx) = self.permission_respond.take() {
            let _ = tx.send(if allow {
                Decision::Allow
            } else {
                Decision::Deny
            });
        }
        self.permission_prompt = false;
        self.permission_tool.clear();
    }

    pub(crate) fn resolve_plan(&mut self, approve: bool) {
        if let Some(tx) = self.plan_respond.take() {
            let decision = if approve {
                PlanDecision::Approve
            } else {
                PlanDecision::Reject("rejected by user".to_string())
            };
            let _ = tx.send(decision);
        }
        self.plan_prompt = false;
        self.plan_rows.clear();
        self.auto_scroll = true;
        self.scroll_offset = 0;
    }

    pub(crate) fn cancel_turn(&mut self) {
        self.clear_queue();
        if !self.busy {
            return;
        }
        if self.pending_mcp_prompt.take().is_some() {
            self.busy = false;
            self.cancellation_requested = true;
            return;
        }
        self.cancellation_requested = true;
        if let Some(stop) = self.stop_prompt.take() {
            let _ = stop.send(());
        }
        if let Some(steering) = &self.steering {
            steering.handle.take_pending();
            steering.cancellation.cancel();
        }
        if self.permission_prompt {
            self.resolve_permission(false);
        }
        // Deny queued tool approvals too, so they do not prompt after cancel.
        if let Some(rx) = self.approval_rx.as_ref() {
            while let Ok(pending) = rx.try_recv() {
                let _ = pending.respond.send(Decision::Deny);
            }
        }
        if self.plan_prompt {
            self.resolve_plan(false);
        }
        for message in &mut self.messages {
            message.is_streaming = false;
        }
    }

    pub(crate) fn tool_approval_bypassed(&self) -> bool {
        self.approval_mode
            .as_ref()
            .is_some_and(|mode| mode.is_bypass())
    }

    /// Switch the session's tool gate without adding transcript noise.
    pub(crate) fn set_tool_approval_bypass(&mut self, bypass: bool) {
        let Some(mode) = &self.approval_mode else {
            crate::providers::push_system_message(self, "No tool approval gate in this session.");
            return;
        };
        mode.set_bypass(bypass);
        if bypass && self.permission_prompt {
            self.resolve_permission(true);
        }
    }

    pub(crate) fn refresh_cost(&mut self) {
        let total = self
            .agent
            .as_ref()
            .and_then(|agent| agent.try_lock().ok().map(|agent| agent.total_cost()));
        if let Some(total) = total {
            self.cost = (total - self.cost_baseline).max(0.0);
        }
    }

    pub(crate) fn scroll_live(&mut self, direction: isize, width: u16, height: u16) {
        use crepuscularity_tui::ratatui::widgets::{Paragraph, Wrap};

        let row_height = |text: String| {
            Paragraph::new(text)
                .wrap(Wrap { trim: false })
                .line_count(width.max(1))
        };
        let total: usize = if self.plan_prompt {
            1 + self
                .plan_rows
                .iter()
                .map(|text| row_height(format!("  {text}")))
                .sum::<usize>()
        } else {
            self.messages
                .iter()
                .map(|message| {
                    let text = if message.is_tool {
                        format!("| {}\n  {}", message.tool_name, message.content)
                    } else {
                        message.content.clone()
                    };
                    row_height(text) + 1
                })
                .sum()
        };
        let visible = usize::from(height.saturating_sub(6)).max(1);
        let max_offset = total.saturating_sub(visible);
        let current = if self.auto_scroll {
            max_offset
        } else {
            self.scroll_offset
        };
        self.scroll_offset = current
            .saturating_add_signed(direction * visible as isize)
            .min(max_offset);
        self.auto_scroll = self.scroll_offset == max_offset;
    }

    fn running_subagents(&self) -> impl Iterator<Item = rx4::subagent::SubagentHandle> + '_ {
        self.subagent_manager
            .iter()
            .flat_map(|manager| manager.lock().list())
            .filter(|handle| {
                matches!(
                    handle.status(),
                    SubagentStatus::Pending | SubagentStatus::Running
                )
            })
    }

    pub(crate) fn inline_height(&self, width: u16, terminal_height: u16) -> u16 {
        use crepuscularity_tui::ratatui::widgets::{Paragraph, Wrap};
        #[cfg(feature = "pi-compat")]
        if self.pi_dialog.is_some() {
            return terminal_height.clamp(1, 12);
        }
        let menu = self.config.open
            || self.provider_menu.open
            || self.login_menu.open
            || self.apikey.open
            || self.selecting_model
            || !self.slash_suggestions.is_empty()
            || !self.file_suggestions.is_empty();
        if menu || self.plan_prompt {
            return terminal_height.clamp(1, 12);
        }
        let live: usize = self
            .messages
            .iter()
            .map(|message| {
                Paragraph::new(message.content.clone())
                    .wrap(Wrap { trim: false })
                    .line_count(width.max(1))
                    + usize::from(message.is_tool)
                    + 1
            })
            .sum();
        let rows = 2
            + live
            + usize::from(self.show_header)
            + self.running_subagents().take(1).count()
            + if self.permission_prompt { 3 } else { 0 }
            + if self.busy { 1 } else { 0 }
            + usize::from(!self.queued_prompts.is_empty())
            + if !self.todos.items.is_empty() { 2 } else { 0 }
            + if self.busy && !self.active_plan.is_empty() {
                2
            } else {
                0
            };
        (rows.min(usize::from(terminal_height.min(12))) as u16).max(1)
    }

    /// Keep the selected menu row and the edit caret visible in an inline terminal.
    /// The draft itself is never truncated; newlines are shown as return markers.
    pub(crate) fn prepare_frame(&mut self, tpl: &mut Template, width: u16, height: u16) {
        self.update_template(tpl);
        if self.busy && self.model_round > 0 {
            let suffix = if width >= 60 {
                format!("step {} · Esc to stop · {}", self.model_round, self.model)
            } else {
                format!("Esc stop · step {}", self.model_round)
            };
            tpl.set("active_model", suffix);
        }
        // Keep context and Ask visible by clipping model details first.
        let context = format!(
            "{}%/{}",
            self.context_pct,
            format_tokens(self.context_window)
        );
        let reserved = Line::raw(context).width()
            + 2
            + if self.approval_mode.is_some() && !self.tool_approval_bypassed() {
                5
            } else {
                0
            };
        let status = tpl.context().get_str("model_status");
        tpl.set(
            "model_status_width",
            Line::raw(status)
                .width()
                .min(usize::from(width).saturating_sub(reserved)) as i64,
        );
        let compact = height < 12;
        tpl.set("compact", compact);
        tpl.set("show_header", self.show_header && height >= 3);
        let prefix = if self.selecting_model { 9 } else { 3 };
        let available = usize::from(width.saturating_sub(prefix)).max(1);
        let byte = self.cursor_byte();
        let before = self.input[..byte].replace('\n', "↵");
        let after = self.input[byte..].replace('\n', "↵");
        let mut start = before.len();
        let mut used = 0;
        for (index, character) in before.char_indices().rev() {
            let cells = Line::raw(character.to_string()).width();
            if used + cells >= available {
                break;
            }
            used += cells;
            start = index;
        }
        let mut end = 0;
        for (index, character) in after.char_indices() {
            let cells = Line::raw(character.to_string()).width();
            if used + cells >= available {
                break;
            }
            used += cells;
            end = index + character.len_utf8();
        }
        tpl.set("input_before", before[start..].to_string());
        tpl.set("input_after", after[..end].to_string());

        // Catalog/config rows have up to three display lines each. Window the
        // existing rows around their selection, rather than clipping the choice.
        for (key, row_height) in [
            ("provider_rows", 3),
            ("login_rows", 2),
            ("config_rows", 2),
            ("model_rows", 1),
            ("slash_rows", 1),
            ("file_rows", 1),
        ] {
            let rows = tpl.context().get_list_ref(key);
            let limit = usize::from(height.saturating_sub(6)).max(1) / row_height;
            let limit = limit.max(1);
            let selected = rows
                .iter()
                .position(|row| row.get_bool("selected"))
                .unwrap_or(0);
            let start = selected.saturating_sub(limit / 2);
            let visible = rows.iter().skip(start).take(limit).cloned().collect();
            tpl.set(key, TemplateValue::List(visible));
        }
        for key in ["todo_rows", "active_plan_rows", "running_subagents"] {
            let rows = tpl
                .context()
                .get_list_ref(key)
                .iter()
                .take(1)
                .cloned()
                .collect();
            tpl.set(key, TemplateValue::List(rows));
        }
    }

    pub(crate) fn update_template(&mut self, tpl: &mut Template) {
        self.refresh_cost();
        tpl.set("pi_dialog", false);
        #[cfg(feature = "pi-compat")]
        if let Some(dialog) = &self.pi_dialog {
            tpl.set("pi_dialog", true);
            let title = dialog.value["title"].as_str().unwrap_or("");
            let message = dialog.value["message"].as_str().unwrap_or("");
            tpl.set(
                "pi_dialog_title",
                crate::slash::clean_search_text(title, 600),
            );
            tpl.set(
                "pi_dialog_message",
                crate::slash::clean_search_text(message, 600),
            );
            let selection = dialog.value["options"]
                .as_array()
                .and_then(|options| options.get(self.pi_dialog_choice))
                .and_then(|value| value.as_str())
                .unwrap_or("");
            let text = match dialog.value["kind"].as_str() {
                Some("select") => format!(
                    "‹ {} › · ↑/↓ choose · enter accept · esc cancel",
                    crate::slash::clean_search_text(selection, 600)
                ),
                Some("confirm") => "y confirm · n/esc deny".into(),
                _ => format!("{}▌ · enter accept · esc cancel", self.pi_dialog_input),
            };
            tpl.set("pi_dialog_text", text);
        }
        tpl.set("input", self.input.clone());
        tpl.set("input_len", self.input.chars().count() as i64);
        let cursor_byte = self.cursor_byte();
        tpl.set("input_before", self.input[..cursor_byte].to_string());
        tpl.set("input_after", self.input[cursor_byte..].to_string());
        let model = self.model_display();
        let details = format!("{} · {}", self.effort, self.agent_mode);
        let status = if self.busy {
            details
        } else {
            format!("{model} · {details}")
        };
        tpl.set("model", model);
        tpl.set("model_status_width", Line::raw(&status).width() as i64);
        tpl.set("model_status", status);
        tpl.set("effort", self.effort.clone());
        tpl.set("input_color", effort_color(&self.effort));
        tpl.set("selecting_model", self.selecting_model);
        self.provider_menu.set_template(tpl, self.input.trim());
        self.config.set_template(tpl, self);
        tpl.set(
            "selected_provider",
            self.providers
                .get(self.provider_choice)
                .map(|provider| provider.name.clone())
                .unwrap_or_default(),
        );
        // Only the model selector renders these; skip the fuzzy work otherwise.
        let filtered_models = if self.selecting_model {
            self.filtered_models()
        } else {
            Vec::new()
        };
        tpl.set(
            "no_model_matches",
            self.selecting_model && !self.input.trim().is_empty() && filtered_models.is_empty(),
        );
        tpl.set(
            "selected_model",
            self.model_choice
                .and_then(|index| filtered_models.get(index).map(|model| model.id.clone()))
                .unwrap_or_default(),
        );
        let model_rows = if self.selecting_model {
            filtered_models
                .into_iter()
                .enumerate()
                .skip(self.model_choice.unwrap_or_default().saturating_sub(2))
                .take(5)
                .map(|(index, model)| {
                    let mut row = TemplateContext::new();
                    // Always qualify: codex/gpt-5.6-luna, clinepass/
                    // deepseek-v4-flash — the same id can exist at several
                    // providers, and the prefix doubles as /model syntax.
                    row.set("model_id", format!("{}/{}", model.provider, model.id));
                    row.set("selected", Some(index) == self.model_choice);
                    row
                })
                .collect()
        } else {
            Vec::new()
        };
        tpl.set("model_rows", TemplateValue::List(model_rows));
        self.login_menu.set_template(tpl);
        // API-key detail panel
        self.apikey.set_template(tpl);
        let file_rows = if self.file_suggestions.is_empty() {
            Vec::new()
        } else {
            self.file_suggestions
                .iter()
                .enumerate()
                .map(|(index, path)| {
                    let mut row = TemplateContext::new();
                    row.set("path", path.clone());
                    row.set("selected", index == self.file_choice);
                    row
                })
                .collect()
        };
        tpl.set("has_file_suggestions", !self.file_suggestions.is_empty());
        tpl.set("file_rows", TemplateValue::List(file_rows));
        let slash_rows = if self.slash_suggestions.is_empty() {
            Vec::new()
        } else {
            self.slash_suggestions
                .iter()
                .enumerate()
                .map(|(index, command)| {
                    let mut row = TemplateContext::new();
                    row.set("command", command.clone());
                    row.set("desc", self.slash_row_description(command));
                    row.set("selected", index == self.slash_choice);
                    row
                })
                .collect()
        };
        tpl.set("has_slash_suggestions", !self.slash_suggestions.is_empty());
        tpl.set("slash_rows", TemplateValue::List(slash_rows));
        tpl.set("busy", self.busy);
        tpl.set("has_queue", !self.queued_prompts.is_empty());
        if let Some(next) = self.queued_prompts.front() {
            let action = if self.queue_paused {
                "paused · /queue resume"
            } else {
                "↑ undo"
            };
            let preview: String = next.chars().take(60).collect();
            tpl.set(
                "queue",
                format!(
                    "{} queued · {action} · {}",
                    self.queued_prompts.len(),
                    preview.replace('\n', "↵")
                ),
            );
        }
        tpl.set("auto_scroll", self.auto_scroll);
        tpl.set("scroll_offset", self.scroll_offset as i64);
        tpl.set("version", env!("CARGO_PKG_VERSION"));
        tpl.set("session_name", self.session_name.clone());
        tpl.set("show_header", self.show_header);
        tpl.set(
            "spinner",
            if self.busy {
                spinner_frame(self.spinner_start)
            } else {
                ""
            },
        );
        tpl.set("cursor", blink_cursor(self.cursor_start));
        tpl.set("prompt_char", self.prompt_char.clone());
        tpl.set("prompt_color", effort_color(&self.effort));
        if self.busy {
            tpl.set("activity", self.activity().to_owned());
            tpl.set("elapsed", self.spinner_start.elapsed().as_secs() as i64);
            tpl.set("active_model", self.model.clone());
        }
        tpl.set("agent_mode", self.agent_mode.clone());
        tpl.set("providers_connecting", self.providers_connecting);
        tpl.set(
            "models_refreshing",
            self.models_refreshing_until
                .is_some_and(|until| Instant::now() < until),
        );
        tpl.set("permission_prompt", self.permission_prompt);
        tpl.set("permission_tool", self.permission_tool.clone());
        tpl.set("plan_prompt", self.plan_prompt);
        tpl.set("has_active_plan", self.busy && !self.active_plan.is_empty());
        let active_plan_rows: Vec<TemplateContext> = if self.busy && !self.active_plan.is_empty() {
            self.active_plan
                .iter()
                .map(|text| {
                    let mut row = TemplateContext::new();
                    row.set("text", text.clone());
                    row
                })
                .collect()
        } else {
            Vec::new()
        };
        tpl.set("active_plan_rows", TemplateValue::List(active_plan_rows));
        let plan_rows = self
            .plan_rows
            .iter()
            .map(|line| {
                let mut row = TemplateContext::new();
                row.set("text", line.clone());
                row
            })
            .collect::<Vec<_>>();
        tpl.set("plan_rows", TemplateValue::List(plan_rows));
        tpl.set(
            "approval_ask",
            self.approval_mode.is_some() && !self.tool_approval_bypassed(),
        );
        tpl.set("project", self.project.clone());
        tpl.set("branch", self.branch.clone());
        tpl.set("cost", format!("{:.3}", self.cost));
        tpl.set(
            "usage",
            telekinesis_router::format_short(&telekinesis_router::load_log()),
        );
        tpl.set("context_pct", self.context_pct.to_string());
        tpl.set("context_window", format_tokens(self.context_window));
        tpl.set("context_color", context_color(self.context_pct));
        let running_subagents = self
            .running_subagents()
            .map(|handle| {
                let mut subagent = TemplateContext::new();
                subagent.set("name", handle.name().to_string());
                subagent
            })
            .collect::<Vec<_>>();
        tpl.set("has_running_subagents", !running_subagents.is_empty());
        tpl.set("running_subagents", TemplateValue::List(running_subagents));
        tpl.set("has_todos", !self.todos.items.is_empty());
        tpl.set("todo_summary", todo_summary(&self.todos));
        let todo_rows = self
            .todos
            .items
            .iter()
            .map(|item| {
                let mut row = TemplateContext::new();
                row.set("mark", todo_mark(&item.status));
                row.set("content", item.content.clone());
                row
            })
            .collect::<Vec<_>>();
        tpl.set("todo_rows", TemplateValue::List(todo_rows));

        let msgs: Vec<TemplateContext> = self
            .messages
            .iter()
            .enumerate()
            .map(|(index, m)| {
                let mut mc = TemplateContext::new();
                mc.set(
                    "block_break",
                    index > 0 && needs_block_break(self.messages[index - 1].is_tool, m.is_tool),
                );
                mc.set("is_user", m.role == "user");
                mc.set("is_tool", m.is_tool);
                mc.set("tool_name", m.tool_name.clone());
                mc.set("is_streaming", m.is_streaming);
                // A streaming assistant message with no text yet is "thinking":
                // surface it as a trail instead of a bare, duplicate caret.
                mc.set(
                    "is_thinking",
                    !self.busy && m.is_streaming && !m.is_tool && m.content.trim().is_empty(),
                );
                let lines: Vec<TemplateContext> = m
                    .content
                    .lines()
                    .map(|line| {
                        let mut lc = TemplateContext::new();
                        lc.set("text", line.to_string());
                        lc
                    })
                    .collect();
                mc.set("lines", TemplateValue::List(lines));
                mc
            })
            .collect();
        tpl.set("messages", TemplateValue::List(msgs));
    }

    fn activity(&self) -> &str {
        if self.cancellation_requested {
            return "cancelling";
        }
        if self.pending_mcp_prompt.is_some() {
            return "connecting MCP";
        }
        if self.permission_prompt || self.plan_prompt {
            return "approval";
        }
        match self.messages.iter().rev().find(|m| m.is_streaming) {
            Some(m) if m.is_tool => match m.tool_name.as_str() {
                name if !name.is_empty()
                    && name.len() <= 12
                    && !name.contains(char::is_control) =>
                {
                    name
                }
                _ => "running tool",
            },
            Some(m) if !m.content.trim().is_empty() => "writing",
            _ => "thinking",
        }
    }

    pub(crate) fn submit_prompt(
        &mut self,
        agent: &Arc<Mutex<Agent>>,
        tx: tokio::sync::mpsc::UnboundedSender<AppEvent>,
    ) {
        let text = self.expanded_input().trim().to_string();
        if text.is_empty() {
            return;
        }

        if self.busy && self.cancellation_requested {
            return;
        }
        self.clear_input();
        self.dismiss_suggestions();
        self.history_index = None;
        if self.providers_connecting && self.queued_prompts.is_empty() {
            push_system_message(
                self,
                "Connecting providers — your prompt will run as soon as one is ready.",
            );
        }
        if self.busy || self.providers_connecting {
            self.queued_prompts.push_back(text);
        } else {
            // Retrying a failed prompt must not submit the paused queue first.
            self.start_prompt(text, agent, tx);
        }
    }

    pub(crate) fn dispatch_next(
        &mut self,
        agent: &Arc<Mutex<Agent>>,
        tx: &tokio::sync::mpsc::UnboundedSender<AppEvent>,
    ) {
        if self.busy || self.providers_connecting || self.queue_paused {
            return;
        }
        let Some(text) = self.queued_prompts.pop_front() else {
            return;
        };
        self.start_prompt(text, agent, tx.clone());
    }

    fn start_prompt(
        &mut self,
        text: String,
        agent: &Arc<Mutex<Agent>>,
        tx: tokio::sync::mpsc::UnboundedSender<AppEvent>,
    ) {
        self.cancellation_requested = false;
        self.spinner_start = Instant::now();
        self.model_round = 0;
        self.busy = true;
        if self.mcp_connecting {
            self.pending_mcp_prompt = Some(text);
            return;
        }
        self.run_prompt(text, agent, tx);
    }

    pub(crate) fn run_prompt(
        &mut self,
        text: String,
        agent: &Arc<Mutex<Agent>>,
        tx: tokio::sync::mpsc::UnboundedSender<AppEvent>,
    ) {
        let (stop, mut stopped) = tokio::sync::oneshot::channel();
        self.stop_prompt = Some(stop);
        let agent = agent.clone();
        tokio::spawn(async move {
            let mut agent = agent.lock().await;
            host::load_skills(&mut agent);
            crate::harness::sync_prewalk_model(&mut agent);
            // rx4 resets its token when the prompt starts. A stop received
            // while waiting for the mutex must prevent that start entirely.
            let result = if stopped.try_recv().is_ok() {
                Err(AgentError::Cancelled)
            } else {
                let cancellation = agent.cancellation_handle();
                let prompt = agent.prompt(&text);
                tokio::pin!(prompt);
                tokio::select! {
                    biased;
                    result = &mut prompt => result,
                    _ = stopped => {
                        cancellation.cancel();
                        prompt.await
                    }
                }
            };
            crate::harness::sync_prewalk_model(&mut agent);
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            let retained_backups = agent.take_file_checkpoint_backups();
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            let retained_backups = Vec::new();
            drop(agent);
            if let Err(error) = result {
                if !matches!(error, AgentError::Cancelled) {
                    let _ = tx.send(AppEvent::PromptFailed { prompt: text });
                }
            }
            let _ = tx.send(AppEvent::Idle { retained_backups });
        });
    }

    pub(crate) fn steer_prompt(&mut self) {
        let text = self.expanded_input().trim().to_string();
        if !self.busy
            || self.pending_mcp_prompt.is_some()
            || self.cancellation_requested
            || text.is_empty()
        {
            return;
        }
        let Some(steering) = &self.steering else {
            return;
        };
        steering.handle.push(text);
        push_system_message(self, "Steering queued for the next model request.");
        self.clear_input();
        self.dismiss_suggestions();
        self.history_index = None;
    }

    pub(crate) fn take_back_prompt(&mut self) -> bool {
        if !self.input.is_empty() {
            return false;
        }
        let Some(text) = self.queued_prompts.pop_back() else {
            return false;
        };
        if self.queued_prompts.is_empty() {
            self.queue_paused = false;
        }
        self.input = text;
        self.cursor_to_end();
        self.history_index = None;
        true
    }

    pub(crate) fn clear_queue(&mut self) {
        self.queue_paused = false;
        if !self.queued_prompts.is_empty() {
            self.queued_prompts.clear();
            push_system_message(self, "Cleared queued prompts.");
        }
    }

    fn record_user_prompt(&mut self, text: &str) {
        self.input_history.insert(0, text.to_string());
        self.history_index = self.history_index.map(|index| index + 1);
        if self.prefs_enabled {
            save_history(&self.input_history);
        }
        // Rotary opens the next reply before consuming steers. Keep that slot last.
        let mut index = self.messages.len();
        if self
            .messages
            .last()
            .is_some_and(|m| m.role == "assistant" && m.is_streaming && m.content.is_empty())
        {
            index -= 1;
        }
        self.messages.insert(
            index,
            ChatMessage {
                role: "user".to_string(),
                content: text.to_string(),
                is_tool: false,
                tool_name: String::new(),
                tool_call_id: String::new(),
                is_streaming: false,
            },
        );
        #[cfg(feature = "pi-compat")]
        self.append_session(PiEntryType::Message {
            role: Role::User,
            content: text.to_string(),
            tool_call_id: None,
        });
    }

    pub(crate) fn handle_event(&mut self, event: AppEvent) {
        match event {
            AppEvent::Rx4(e) => self.handle_rx4_event(e),
            AppEvent::UserPrompt(text) => self.record_user_prompt(&text),
            AppEvent::BackgroundMessage(message) => {
                if let Some(activity) = crate::tui::background_activity(&message.content) {
                    self.messages.push(activity);
                }
                #[cfg(feature = "pi-compat")]
                self.append_session(PiEntryType::Message {
                    role: message.role,
                    content: message.content,
                    tool_call_id: message.tool_call_id,
                });
            }
            AppEvent::Error(msg) => {
                self.messages.push(ChatMessage {
                    role: "error".to_string(),
                    content: format!("Error: {msg}"),
                    is_tool: false,
                    tool_name: String::new(),
                    tool_call_id: String::new(),
                    is_streaming: false,
                });
            }
            AppEvent::PromptFailed { prompt } => {
                self.queue_paused = true;
                if self.input.is_empty() {
                    self.input = prompt;
                    self.cursor_to_end();
                }
                self.file_suggestions.clear();
                self.pending_file_query = None;
            }
            AppEvent::FileSuggestions { query, paths } => {
                if file_query(&self.input) == Some(query.as_str()) {
                    self.file_suggestions = paths;
                    self.file_choice = 0;
                }
                if self.pending_file_query.as_deref() == Some(query.as_str()) {
                    self.pending_file_query = None;
                }
            }
            AppEvent::ModelChoices {
                provider,
                models,
                authoritative,
            } => {
                // A provider that answered replaces its offline entries: the
                // catalog cannot know what this account can actually reach.
                let missing_selected = authoritative
                    && self.model_provider.as_deref() == Some(provider.as_str())
                    && !models.iter().any(|model| model.id == self.model);
                if authoritative {
                    self.provider_models.insert(provider.clone(), models);
                } else if let Some(stored) = self.provider_models.get_mut(&provider) {
                    // Enrichment carries metadata only, never membership.
                    for info in &models {
                        if let Some(entry) = stored.iter_mut().find(|entry| entry.id == info.id) {
                            entry.supports_tools |= info.supports_tools;
                            entry.supports_vision |= info.supports_vision;
                            entry.supports_reasoning |= info.supports_reasoning;
                            entry.supports_reasoning_effort |= info.supports_reasoning_effort;
                            if entry.context_window == context_window_for_model(&entry.id) {
                                entry.context_window = info.context_window;
                            }
                            if entry.max_output_tokens == 8_192 {
                                entry.max_output_tokens = info.max_output_tokens;
                            }
                        }
                    }
                }
                self.refresh_model_choices();
                // Listings may omit aliases, private models or staged rollouts.
                // Discovery must not silently change the user's model choice.
                if missing_selected {
                    let message = format!(
                        "{provider} did not list {}; keeping your selected model. Use /model to choose another.",
                        self.model
                    );
                    push_system_message(self, message);
                }
                self.refresh_context_window();
                if self.selecting_model {
                    self.reset_model_choice();
                }
            }
            AppEvent::Idle { retained_backups } => {
                for path in retained_backups {
                    push_system_message(self, backup_warning(&path));
                }
                self.stop_prompt = None;
                self.busy = false;
                // Drain here, not in the worker: Alt+Enter can arrive after
                // prompt() returns but before the TUI receives Idle.
                if let Some(steering) = &self.steering {
                    let pending = steering.handle.take_pending();
                    if !self.cancellation_requested {
                        for text in pending.into_iter().rev() {
                            self.queued_prompts.push_front(text);
                        }
                    }
                }
                self.queue_paused &= !self.queued_prompts.is_empty();
                self.active_plan.clear();
                #[cfg(feature = "pi-compat")]
                self.flush_session();
                if let Some(preview) = self
                    .messages
                    .iter()
                    .rev()
                    .find(|message| message.role == "assistant" && !message.is_tool)
                    .map(|message| message.content.clone())
                {
                    if let Some(agent) = &self.agent {
                        if let Ok(agent) = agent.try_lock() {
                            let _ =
                                crate::memory::append_session_note(&agent.workspace_root, &preview);
                        }
                    }
                }
            }
            AppEvent::ProvidersReady(configured) => {
                self.providers_connecting = false;
                self.providers = configured.into_iter().map(|(p, _)| p).collect();
                if self.agent.is_none() || self.providers.is_empty() {
                    let queued = std::mem::take(&mut self.queued_prompts);
                    if !queued.is_empty() {
                        if !self.input.is_empty() {
                            self.input.push('\n');
                        }
                        self.input.push_str(&Vec::from(queued).join("\n"));
                        self.cursor_to_end();
                    }
                }
            }
        }
    }

    pub(crate) fn refresh_file_suggestions(&mut self) {
        let Some(query) = file_query(&self.input).map(str::to_string) else {
            self.file_suggestions.clear();
            self.pending_file_query = None;
            self.file_search_deadline = None;
            return;
        };
        if self.pending_file_query.as_deref() == Some(query.as_str()) {
            return;
        }
        // Debounce: typing "@src/mai" spawns one `git ls-files` after the
        // typing settles instead of one process per keystroke.
        self.pending_file_query = Some(query);
        self.file_search_deadline = Some(Instant::now() + FILE_SEARCH_DEBOUNCE);
    }

    /// Called from the main loop each tick; runs the debounced file search once
    /// its quiet window has elapsed.
    pub(crate) fn maybe_run_file_search(
        &mut self,
        tx: tokio::sync::mpsc::UnboundedSender<AppEvent>,
    ) {
        let Some(deadline) = self.file_search_deadline else {
            return;
        };
        if Instant::now() < deadline {
            return;
        }
        self.file_search_deadline = None;
        let Some(query) = self.pending_file_query.take() else {
            return;
        };
        tokio::task::spawn_blocking(move || {
            let paths = search_files(&query, 8);
            let _ = tx.send(AppEvent::FileSuggestions { query, paths });
        });
    }

    pub(crate) fn move_file_choice(&mut self, delta: isize) {
        if self.file_suggestions.is_empty() {
            return;
        }
        self.file_choice = (self.file_choice as isize + delta)
            .rem_euclid(self.file_suggestions.len() as isize) as usize;
    }

    pub(crate) fn refresh_slash_suggestions(&mut self) {
        // `/model <partial>` gets pi-style argument completion: fuzzy model
        // ids across every configured provider, shown as full commands.
        if let Some(arg) = self
            .input
            .strip_prefix("/model ")
            .filter(|arg| !arg.is_empty())
        {
            self.slash_suggestions = fuzzy_filter(&self.model_choices, arg, |model| {
                format!("{} {}/{}", model.provider, model.provider, model.id)
            })
            .into_iter()
            .take(8)
            .map(|model| format!("/model {}", model.id))
            .collect();
        } else {
            self.slash_suggestions = matching_slash_commands(&self.input);
        }
        self.slash_choice = 0;
    }

    /// Description shown next to a slash suggestion (pi-style autocomplete):
    /// command descriptions for commands, provider names for model arguments.
    pub(crate) fn slash_row_description(&self, suggestion: &str) -> String {
        if let Some(arg) = suggestion
            .strip_prefix("/model ")
            .filter(|arg| !arg.is_empty())
        {
            return self
                .model_choices
                .iter()
                .find(|model| model.id == arg)
                .map(|model| model.provider.clone())
                .unwrap_or_else(|| "model".to_string());
        }
        slash_description(suggestion).to_string()
    }

    pub(crate) fn move_slash_choice(&mut self, delta: isize) {
        if self.slash_suggestions.is_empty() {
            return;
        }
        self.slash_choice = (self.slash_choice as isize + delta)
            .rem_euclid(self.slash_suggestions.len() as isize) as usize;
    }

    pub(crate) fn choose_slash_command(&mut self) {
        let Some(command) = self.slash_suggestions.get(self.slash_choice).cloned() else {
            return;
        };
        self.refresh_slash_suggestions();
        if !self.slash_suggestions.contains(&command) {
            return;
        }
        self.snapshot_undo();
        self.input = format!("{command} ");
        self.cursor_to_end();
        self.slash_suggestions.clear();
    }

    pub(crate) fn dismiss_suggestions(&mut self) {
        self.slash_suggestions.clear();
        self.file_suggestions.clear();
        self.pending_file_query = None;
        self.file_search_deadline = None;
    }

    pub(crate) fn choose_file(&mut self) {
        let Some(path) = self.file_suggestions.get(self.file_choice).cloned() else {
            return;
        };
        let Some(query) = file_query(&self.input).map(str::to_string) else {
            return;
        };
        let start = self.input.len() - query.len();
        self.snapshot_undo();
        self.input.replace_range(start.., &path);
        self.input.push(' ');
        self.cursor_to_end();
        self.file_suggestions.clear();
        self.pending_file_query = None;
    }

    pub(crate) fn handle_rx4_event(&mut self, event: Rx4Event) {
        if let Some(surface) = event.host_surface() {
            self.render_host_surface(surface);
            return;
        }
        match event {
            Rx4Event::AgentStart => {}
            Rx4Event::ContextUsage {
                used_tokens,
                context_window,
                ..
            } => {
                self.context_window = context_window;
                self.context_tokens = used_tokens;
                self.refresh_context_pct();
            }
            Rx4Event::Usage { usage, .. } => {
                self.input_tokens += usage.input_tokens;
                // Anthropic reports uncached input. Count the whole prompt now,
                // before a later model switch can change how we interpret it.
                if self.model_provider.as_deref() == Some("anthropic") {
                    self.input_tokens += usage.cache_read_tokens + usage.cache_write_tokens;
                }
                self.output_tokens += usage.output_tokens;
                self.cache_read_tokens += usage.cache_read_tokens;
                self.cache_write_tokens += usage.cache_write_tokens;
            }
            Rx4Event::CompactionStart { .. } => {
                self.messages.push(ChatMessage {
                    role: "tool".to_string(),
                    content: String::new(),
                    is_tool: true,
                    tool_name: "compacting context".to_string(),
                    tool_call_id: String::new(),
                    is_streaming: false,
                });
            }
            Rx4Event::CompactionEnd { result, .. } => {
                self.messages.push(ChatMessage {
                    role: "tool".to_string(),
                    content: format!("{} tokens remain", result.remaining_tokens),
                    is_tool: true,
                    tool_name: "compacted context".to_string(),
                    tool_call_id: String::new(),
                    is_streaming: false,
                });
                #[cfg(feature = "pi-compat")]
                self.append_session(PiEntryType::Compaction {
                    summary: result.summary,
                    cut_at: result.removed_count,
                });
            }
            Rx4Event::SkillActivated { name, .. } => {
                self.messages.push(ChatMessage {
                    role: "tool".to_string(),
                    content: String::new(),
                    is_tool: true,
                    tool_name: format!("skill {name}"),
                    tool_call_id: String::new(),
                    is_streaming: false,
                });
            }
            Rx4Event::ToolSource { tool, source } => {
                let activity = match source {
                    ToolSource::Builtin => None,
                    ToolSource::Mcp { server } => Some(format!("used {server} (MCP)")),
                    ToolSource::ComputerUse => Some(format!("used {tool}")),
                };
                if let Some(tool_name) = activity {
                    self.messages.push(ChatMessage {
                        role: "tool".to_string(),
                        content: String::new(),
                        is_tool: true,
                        tool_name,
                        tool_call_id: String::new(),
                        is_streaming: false,
                    });
                }
            }
            Rx4Event::TurnStart { turn } => {
                self.model_round = turn + 1;
                self.active_plan.clear();
                self.messages.push(ChatMessage {
                    role: "assistant".to_string(),
                    content: String::new(),
                    is_tool: false,
                    tool_name: String::new(),
                    tool_call_id: String::new(),
                    is_streaming: true,
                });
            }
            Rx4Event::MessageStart { role } => {
                if role == Role::Assistant
                    && self
                        .messages
                        .last()
                        .is_none_or(|m| m.role != "assistant" || !m.content.is_empty())
                {
                    close_streaming_assistant(&mut self.messages);
                    self.messages.push(ChatMessage {
                        role: "assistant".to_string(),
                        content: String::new(),
                        is_tool: false,
                        tool_name: String::new(),
                        tool_call_id: String::new(),
                        is_streaming: true,
                    });
                }
            }
            Rx4Event::MessageDelta { delta } => {
                open_assistant_after_tools(&mut self.messages);
                if let Some(msg) = self
                    .messages
                    .iter_mut()
                    .rev()
                    .find(|message| message.role == "assistant" && message.is_streaming)
                {
                    msg.content.push_str(&delta);
                }
            }
            Rx4Event::MessageEnd { content, .. } => {
                if let Some(msg) = self
                    .messages
                    .iter_mut()
                    .rev()
                    .find(|message| message.role == "assistant" && message.is_streaming)
                {
                    if !content.is_empty() {
                        msg.content = content.clone();
                    }
                    msg.is_streaming = false;
                }
                if !content.is_empty() {
                    #[cfg(feature = "pi-compat")]
                    self.append_session(PiEntryType::Message {
                        role: Role::Assistant,
                        content,
                        tool_call_id: None,
                    });
                }
            }
            Rx4Event::ToolCall(call) => {
                #[cfg(feature = "pi-compat")]
                self.append_session(PiEntryType::Custom {
                    extension: "telekinesis.tool_call".to_string(),
                    payload: serde_json::json!({
                        "id": &call.id,
                        "name": &call.name,
                        "arguments": &call.arguments,
                    }),
                });
                self.messages.push(ChatMessage {
                    role: "tool".to_string(),
                    content: tool_detail(&call.name, &call.arguments),
                    is_tool: true,
                    tool_name: call.name,
                    tool_call_id: call.id,
                    is_streaming: true,
                });
            }
            Rx4Event::ApprovalRequired(_) => {}
            Rx4Event::ToolExecutionStart(_) => {}
            Rx4Event::ToolExecutionEnd(result) => {
                if let Some(msg) = self.messages.iter_mut().rev().find(|message| {
                    message.is_tool && message.is_streaming && message.tool_call_id == result.id
                }) {
                    let detail = std::mem::take(&mut msg.content);
                    let summary =
                        tool_result_summary(&msg.tool_name, &result.content, result.is_error);
                    msg.content = if detail.is_empty() {
                        summary
                    } else {
                        format!("{detail} → {summary}")
                    };
                    msg.role = if result.is_error { "error" } else { "tool" }.to_string();
                    msg.is_streaming = false;
                }
                #[cfg(feature = "pi-compat")]
                self.append_session(PiEntryType::Custom {
                    extension: "telekinesis.tool_result".to_string(),
                    payload: serde_json::json!({
                        "id": &result.id,
                        "content": &result.content,
                        "is_error": result.is_error,
                    }),
                });
            }
            Rx4Event::TurnEnd { .. } => {}
            // The engine todo tool is opt-in (see `host::build_agent`); when
            // it is on, this is the host's only view of the model's task list,
            // so it is mirrored into the session for the next start.
            Rx4Event::TodoUpdated { todos } => {
                #[cfg(feature = "pi-compat")]
                self.append_session(PiEntryType::Custom {
                    extension: crate::pi::TODOS_EXTENSION.to_string(),
                    payload: serde_json::to_value(&todos).unwrap_or(serde_json::Value::Null),
                });
                self.todos = todos;
            }
            // Optional rx4 0.6.4 host-observability events. The detailed UI
            // wiring follows separately; keeping them no-op preserves the
            // existing transcript behaviour while accepting the additive API.
            Rx4Event::TurnEnded { .. }
            | Rx4Event::CacheAudit(_)
            | Rx4Event::GateResult(_)
            | Rx4Event::MemoryRecalled { .. } => {}
            Rx4Event::AgentEnd => {
                close_streaming_assistant(&mut self.messages);
                if let Some(msg) = self.messages.last_mut() {
                    msg.is_streaming = false;
                }
            }
            // rx4 0.6.0 runs guardrails, self-healing and a plan gate inside
            // the loop. Surface them: a warning the user never sees is a
            // turn that changes behaviour for no visible reason.
            Rx4Event::GuardrailWarning { tool, reason } => {
                self.messages.push(ChatMessage {
                    role: "system".to_string(),
                    content: format!("guardrail on `{tool}`: {reason}"),
                    is_tool: false,
                    tool_name: String::new(),
                    tool_call_id: String::new(),
                    is_streaming: false,
                });
            }
            Rx4Event::GuardrailStop { tool, reason } => {
                self.messages.push(ChatMessage {
                    role: "error".to_string(),
                    content: crate::host_events::stop_message(&tool, &reason),
                    is_tool: false,
                    tool_name: String::new(),
                    tool_call_id: String::new(),
                    is_streaming: false,
                });
                self.queue_paused = true;
                self.active_plan.clear();
            }
            Rx4Event::SelfHealing {
                attempt,
                max_attempts,
                ..
            } => {
                self.messages.push(ChatMessage {
                    role: "system".to_string(),
                    content: format!("retrying after a tool failure ({attempt}/{max_attempts})"),
                    is_tool: false,
                    tool_name: String::new(),
                    tool_call_id: String::new(),
                    is_streaming: false,
                });
            }
            Rx4Event::PlanProposed(_) => {
                // The interactive proposal is rendered by `poll_pending_plan_approvals`.
                // Keeping the event itself quiet avoids duplicating the full plan in chat.
            }
            Rx4Event::PlanDecided { decision } => {
                let summary = match decision {
                    PlanDecision::Approve => return,
                    PlanDecision::Reject(reason) => {
                        self.queue_paused = true;
                        format!("Plan rejected: {reason}")
                    }
                    PlanDecision::Revise(guidance) => {
                        format!("Plan revision requested: {guidance}")
                    }
                };
                self.messages.push(ChatMessage {
                    role: "system".to_string(),
                    content: summary,
                    is_tool: false,
                    tool_name: String::new(),
                    tool_call_id: String::new(),
                    is_streaming: false,
                });
            }
            Rx4Event::Error(msg) => {
                if self.cancellation_requested && msg.to_ascii_lowercase().contains("cancel") {
                    return;
                }
                self.messages.push(ChatMessage {
                    role: "error".to_string(),
                    content: format!("Error: {msg}"),
                    is_tool: false,
                    tool_name: String::new(),
                    tool_call_id: String::new(),
                    is_streaming: false,
                });
            }
            Rx4Event::BudgetExceeded { reason } => {
                self.messages.push(ChatMessage {
                    role: "error".to_string(),
                    content: format!("Budget exceeded: {reason}"),
                    is_tool: false,
                    tool_name: String::new(),
                    tool_call_id: String::new(),
                    is_streaming: false,
                });
            }
            other => {
                if let Some(surface) = other.host_surface() {
                    self.render_host_surface(surface);
                }
            }
        }
    }

    pub(crate) fn render_host_surface(&mut self, surface: HostSurface) {
        match surface {
            HostSurface::RetryReason {
                retry_reason,
                layer,
            } => {
                let content = match (retry_reason.is_empty(), layer.is_empty()) {
                    (true, true) => "retry".to_string(),
                    (false, true) => format!("retry: {retry_reason}"),
                    (true, false) => format!("retry ({layer})"),
                    (false, false) => format!("retry: {retry_reason} ({layer})"),
                };
                self.messages.push(ChatMessage {
                    role: "system".to_string(),
                    content,
                    is_tool: false,
                    tool_name: String::new(),
                    tool_call_id: String::new(),
                    is_streaming: false,
                });
            }
            HostSurface::ProcessStdin { process_id, bytes } => {
                let line = format!("{bytes} bytes");
                if let Some(msg) = self.messages.iter_mut().rev().find(|message| {
                    message.is_tool && !process_id.is_empty() && message.tool_call_id == process_id
                }) {
                    if !msg.content.is_empty() {
                        msg.content.push('\n');
                    }
                    msg.content.push_str(&line);
                    msg.is_streaming = true;
                } else {
                    self.messages.push(ChatMessage {
                        role: "tool".to_string(),
                        content: line,
                        is_tool: true,
                        tool_name: "pty".to_string(),
                        tool_call_id: process_id,
                        is_streaming: true,
                    });
                }
            }
            HostSurface::ProcessStart {
                process_id,
                program,
            } => {
                let line = if program.is_empty() {
                    "start".to_string()
                } else {
                    program
                };
                if let Some(msg) = self.messages.iter_mut().rev().find(|message| {
                    message.is_tool && !process_id.is_empty() && message.tool_call_id == process_id
                }) {
                    if !msg.content.is_empty() {
                        msg.content.push('\n');
                    }
                    msg.content.push_str(&line);
                    msg.is_streaming = true;
                } else {
                    self.messages.push(ChatMessage {
                        role: "tool".to_string(),
                        content: line,
                        is_tool: true,
                        tool_name: "pty".to_string(),
                        tool_call_id: process_id,
                        is_streaming: true,
                    });
                }
            }
            HostSurface::ProcessEnd {
                process_id,
                exit_code,
            } => {
                let line = match exit_code {
                    Some(code) => format!("exit {code}"),
                    None => "exit".to_string(),
                };
                if let Some(msg) = self.messages.iter_mut().rev().find(|message| {
                    message.is_tool && !process_id.is_empty() && message.tool_call_id == process_id
                }) {
                    if !msg.content.is_empty() {
                        msg.content.push('\n');
                    }
                    msg.content.push_str(&line);
                    msg.is_streaming = false;
                } else {
                    self.messages.push(ChatMessage {
                        role: "tool".to_string(),
                        content: line,
                        is_tool: true,
                        tool_name: "pty".to_string(),
                        tool_call_id: process_id,
                        is_streaming: false,
                    });
                }
            }
            HostSurface::RequestPermissions { tool, paths } => {
                // In bypass mode the ask is granted without a gate, so the
                // message is pure noise on top of the tool row that already
                // shows the call. Only surface it when a gate is real.
                if !self.tool_approval_bypassed() {
                    let detail = paths.join(" ");
                    let content = if detail.is_empty() {
                        format!("Approval required: {tool}")
                    } else {
                        format!("Approval required: {tool} ({detail})")
                    };
                    self.messages.push(ChatMessage {
                        role: "system".to_string(),
                        content,
                        is_tool: false,
                        tool_name: String::new(),
                        tool_call_id: String::new(),
                        is_streaming: false,
                    });
                }
            }
            HostSurface::PatchHunk { path, hunk } => {
                if let Some(msg) = self.messages.iter_mut().rev().find(|message| {
                    message.is_tool && message.tool_name == "patch" && message.tool_call_id == path
                }) {
                    msg.content.push_str(&hunk);
                    msg.is_streaming = true;
                } else {
                    self.messages.push(ChatMessage {
                        role: "tool".to_string(),
                        content: hunk,
                        is_tool: true,
                        tool_name: "patch".to_string(),
                        tool_call_id: path,
                        is_streaming: true,
                    });
                }
            }
            HostSurface::Recovery { action, reason } => {
                let verb = match action {
                    rx4::RecoveryKind::Prefill => "prefill",
                    rx4::RecoveryKind::Nudge => "nudge",
                    rx4::RecoveryKind::Retry => "retry",
                    rx4::RecoveryKind::Halt => "halt",
                };
                let content = if matches!(action, rx4::RecoveryKind::Nudge) {
                    reason
                } else if reason.is_empty() {
                    format!("recovery {verb}")
                } else {
                    format!("recovery {verb}: {reason}")
                };
                self.messages.push(ChatMessage {
                    role: if matches!(action, rx4::RecoveryKind::Halt) {
                        "error"
                    } else {
                        "system"
                    }
                    .to_string(),
                    content,
                    is_tool: false,
                    tool_name: String::new(),
                    tool_call_id: String::new(),
                    is_streaming: false,
                });
            }
            HostSurface::ToolSpill {
                status: rx4::SpillStatus::SpillFailed,
                locator,
                original_bytes,
            } => {
                let mut content = format!("Could not save the full tool output ({original_bytes} bytes). Only a preview is available.");
                if !locator.is_empty() {
                    content.push(' ');
                    content.push_str(&locator);
                }
                self.messages.push(ChatMessage {
                    role: "error".to_string(),
                    content,
                    is_tool: false,
                    tool_name: String::new(),
                    tool_call_id: String::new(),
                    is_streaming: false,
                });
            }
            HostSurface::ToolSpill { .. } => {}
        }
    }

    pub(crate) fn history_get(&self) -> String {
        if let Some(idx) = self.history_index {
            self.input_history.get(idx).cloned().unwrap_or_default()
        } else {
            String::new()
        }
    }

    /// Rebuild the model catalog for every configured provider.
    ///
    /// The host-owned offline catalog is used until logged-in providers are
    /// refreshed from their live `/models` endpoints.
    pub(crate) fn refresh_model_choices(&mut self) {
        // A provider that has answered owns its entries; the offline catalog
        // only seeds providers we have not heard from.
        for provider in &self.providers {
            if !self.provider_models.contains_key(&provider.id) {
                self.provider_models
                    .insert(provider.id.clone(), offline_models_for(provider));
            }
        }
        let mut registry = ModelRegistry::new();
        let mut context_windows = HashMap::new();
        let mut choices = Vec::new();
        let mut models = Vec::new();
        for infos in self.provider_models.values() {
            for info in infos {
                context_windows.insert(info.id.clone(), info.context_window);
                choices.push(ModelChoice {
                    id: info.id.clone(),
                    provider: info.provider.clone(),
                });
                models.push(info.clone());
            }
        }
        choices.sort_by(|a, b| a.provider.cmp(&b.provider).then(a.id.cmp(&b.id)));
        choices.dedup_by(|a, b| a.provider == b.provider && a.id == b.id);
        self.model_context_windows = context_windows;
        self.model_choices = choices;
        registry.extend(models);
        self.model_registry = registry;
        if let Some(agent) = &self.agent {
            if let Ok(mut agent) = agent.try_lock() {
                agent.set_model_registry(self.model_registry.clone());
            }
        }
    }

    /// Refresh live OAuth, OpenRouter, and configured-provider `/models`
    /// metadata off the UI thread. Each source reports as soon as it answers,
    /// so one slow provider cannot hold the picker back; a provider outage
    /// leaves the offline catalog intact.
    pub(crate) fn refresh_remote_model_choices(
        &mut self,
        tx: tokio::sync::mpsc::UnboundedSender<AppEvent>,
    ) {
        let provider_ids: Vec<String> = self.providers.iter().map(|p| p.id.clone()).collect();
        let live_targets = live_models_targets(&provider_ids);
        let openrouter_key = provider_ids
            .iter()
            .any(|id| id == "openrouter")
            .then(|| provider_catalog::by_id("openrouter").and_then(provider_catalog::env_key))
            .flatten();
        // Only claim a refresh when a configured provider can answer; with no
        // providers the picker is empty for another reason.
        if !self.providers.is_empty() {
            self.models_refreshing_until = Some(Instant::now() + MODELS_REFRESH_HINT);
        }

        std::thread::spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            // The Codex listing needs the ChatGPT OAuth token; fetch it before
            // the async block, since refreshing it blocks.
            let codex_token = provider_ids
                .iter()
                .any(|id| id == "openai-codex")
                .then(|| crate::providers::saved_token("openai", &runtime))
                .flatten();
            runtime.block_on(async move {
                let mut sources: futures::stream::FuturesUnordered<
                    futures::future::LocalBoxFuture<'static, ModelAnswer>,
                > = futures::stream::FuturesUnordered::new();

                // One provider's outage must not hide the others, and the
                // generic `/models` call does not work for every plan.
                for provider in rs_ai_oauth::credentials::logged_in_providers() {
                    let Some(provider_id) = configured_provider_id(provider, &provider_ids) else {
                        continue;
                    };
                    // Codex has a dedicated account-scoped listing below.
                    if provider_id == "openai-codex" {
                        continue;
                    }
                    sources.push(Box::pin(async move {
                        let Some(token) =
                            crate::providers::saved_token_async(provider.name()).await
                        else {
                            return Vec::new();
                        };
                        let Ok(models) = rs_ai_oauth::fetch_models_async(provider, &token).await
                        else {
                            return Vec::new();
                        };
                        vec![(
                            provider_id.clone(),
                            models
                                .into_iter()
                                .map(|model| oauth_model_info(&provider_id, model))
                                .collect(),
                        )]
                    }));
                }

                // ChatGPT accounts get their own listing: the plan decides which
                // Codex models exist, and the offline catalog cannot know that.
                if let Some(token) = codex_token {
                    sources.push(Box::pin(async move {
                        let account_id = rs_ai_oauth::codex::ChatGptCodexClient::new(token.clone())
                            .account_id()
                            .map(str::to_string);
                        vec![(
                            "openai-codex".to_string(),
                            fetch_codex_models(token, account_id).await,
                        )]
                    }));
                }

                // Configured providers publish their own catalog: merge it so
                // a model the provider ships today is selectable today instead
                // of waiting for the next `rs_ai_providers` release.
                for target in live_targets {
                    sources.push(Box::pin(
                        async move { vec![fetch_live_models(target).await] },
                    ));
                }

                if let Some(key) = openrouter_key {
                    sources.push(Box::pin(async move {
                        vec![(
                            "openrouter".to_string(),
                            fetch_openrouter_models(Some(key)).await,
                        )]
                    }));
                }

                let mut listed = std::collections::HashSet::new();
                while let Some(answers) = sources.next().await {
                    for (provider, infos) in answers {
                        if !infos.is_empty() {
                            listed.insert(provider.clone());
                        }
                        send_model_choices(&tx, provider, infos, true);
                    }
                }

                // Public fallback membership is used only when this provider
                // did not answer. Never widen a successful account listing.
                for provider in &provider_ids {
                    if !listed.contains(provider) {
                        let infos = fetch_models_dev_fallback(provider).await;
                        send_model_choices(&tx, provider.clone(), infos, true);
                    }
                }
            });
        });
    }

    pub(crate) fn open_model_selector(&mut self) {
        self.refresh_model_choices();
        if let Some(choice) = self
            .model_choices
            .iter()
            .find(|choice| choice.id == self.model)
        {
            self.provider_choice = self
                .providers
                .iter()
                .position(|provider| provider.id == choice.provider)
                .unwrap_or(0);
        }
        self.clear_input();
        self.selecting_model = true;
        self.reset_model_choice();
    }

    pub(crate) fn filtered_models(&self) -> Vec<&ModelChoice> {
        let query = self.input.trim();
        // A query searches the whole catalog across every configured provider
        // (the provider rails collapse) with pi-style fuzzy ranking, matching
        // against `provider`, `provider/id`, and the bare id.
        if !query.is_empty() {
            return fuzzy_filter(&self.model_choices, query, |model| {
                format!(
                    "{} {}/{} {}",
                    model.provider, model.provider, model.id, model.id
                )
            });
        }
        let Some(provider) = self.providers.get(self.provider_choice) else {
            return Vec::new();
        };
        self.model_choices
            .iter()
            .filter(|model| model.provider == provider.id)
            .collect()
    }

    pub(crate) fn reset_model_choice(&mut self) {
        let query = self.input.trim();
        let choices = self.filtered_models();
        self.model_choice = if !query.is_empty() {
            // Searching: highlight the top-ranked match. Pinning the selection
            // to the model in use instead parks it below the picker's small
            // viewport, hiding the row the user actually asked for (an exact
            // match can rank above it and scroll out of view).
            (!choices.is_empty()).then_some(0)
        } else {
            choices
                .iter()
                .position(|model| model.id == self.model)
                .or((!choices.is_empty()).then_some(0))
        };
    }

    pub(crate) fn move_provider_choice(&mut self, offset: isize) {
        if !self.selecting_model || self.providers.is_empty() {
            return;
        }
        let start = self.provider_choice;
        loop {
            self.provider_choice = (self.provider_choice as isize + offset)
                .rem_euclid(self.providers.len() as isize)
                as usize;
            self.reset_model_choice();
            if self.model_choice.is_some() || self.provider_choice == start {
                break;
            }
        }
    }

    pub(crate) fn move_model_choice(&mut self, offset: isize) {
        let Some(index) = self.model_choice else {
            return;
        };
        let len = self.filtered_models().len();
        if len != 0 {
            self.model_choice = Some((index as isize + offset).rem_euclid(len as isize) as usize);
        }
    }

    pub(crate) fn choose_model(&mut self) {
        let Some(index) = self.model_choice.take() else {
            return;
        };
        let Some(model) = self.filtered_models().get(index).cloned().cloned() else {
            return;
        };
        // When a search query is active the provider rails collapse, so resolve
        // the provider from the chosen model rather than the rail position.
        let provider = self
            .providers
            .iter()
            .find(|provider| provider.id == model.provider)
            .cloned()
            .or_else(|| self.providers.get(self.provider_choice).cloned())
            .expect("model choice always belongs to a configured provider");
        if let Some(index) = self
            .providers
            .iter()
            .position(|configured| configured.id == provider.id)
        {
            self.provider_choice = index;
        }
        self.model_provider = Some(provider.id.clone());
        #[cfg(feature = "pi-compat")]
        self.append_session(PiEntryType::ModelChange {
            from: self.model.clone(),
            to: model.id.clone(),
        });
        self.set_model(model.id.clone());
        self.selecting_model = false;
        self.clear_input();
        let inherit_child = !self.separate_child_model;
        if let Some(agent) = &self.agent {
            if let Ok(mut agent) = agent.try_lock() {
                agent.set_provider(self.usage.provider(provider.client.clone(), "main"));
                if inherit_child {
                    agent.set_subagent_provider(Some(
                        self.usage.provider(provider.client.clone(), "child"),
                    ));
                }
                agent.set_model(model.id.clone());
            }
        }
        if let Some(manager) = self.subagent_manager.as_ref().filter(|_| inherit_child) {
            let mut manager = manager.lock();
            manager.set_provider(self.usage.provider(provider.client, "child"));
            manager.set_model(model.id);
        }
    }

    /// Select a model by id from anywhere (slash command, startup restore).
    /// Accepts bare ids (`deepseek-v4-flash`) and provider-qualified ids
    /// (`clinepass/deepseek-v4-flash`, `cline/…` via aliases). Switches the
    /// active provider when the model belongs to another one.
    pub(crate) fn select_model(&mut self, model_id: &str) {
        let model_id = model_id.trim();
        // Qualified form: strip a leading provider prefix so "clinepass/x",
        // "cline/x", "codex/gpt-5.6-luna" resolve to that provider's copy.
        // Ids that naturally contain slashes (openrouter/auto) are matched
        // against the full remainder, so only a known provider prefix strips.
        let qualified = model_id.split_once('/').and_then(|(prefix, rest)| {
            let provider_id = self.resolve_provider_prefix(prefix)?;
            Some((provider_id, rest.to_string()))
        });
        let choice = match qualified {
            Some((provider_id, bare)) => self
                .model_choices
                .iter()
                .find(|choice| choice.provider == provider_id && choice.id == bare)
                .cloned(),
            None => None,
        }
        .or_else(|| {
            // Bare id: prefer a copy from the currently active provider, then
            // the first configured provider that has it.
            let current = self
                .providers
                .get(self.provider_choice)
                .map(|configured| configured.id.clone());
            self.model_choices
                .iter()
                .filter(|choice| choice.id == model_id)
                .cloned()
                .min_by_key(|choice| {
                    if current.as_deref() == Some(choice.provider.as_str()) {
                        0
                    } else {
                        1
                    }
                })
        });
        let choice = match choice {
            Some(choice) => choice,
            // Not in the picker (provider unconfigured or unknown id):
            // keep the current provider, just set the model string.
            None => {
                self.set_model(model_id.to_string());
                return;
            }
        };
        let Some(provider) = self
            .providers
            .iter()
            .find(|configured| configured.id == choice.provider)
            .cloned()
        else {
            self.set_model(model_id.to_string());
            return;
        };
        if let Some(index) = self
            .providers
            .iter()
            .position(|configured| configured.id == provider.id)
        {
            self.provider_choice = index;
        }
        self.model_provider = Some(provider.id.clone());
        self.set_model(choice.id.clone());
        let inherit_child = !self.separate_child_model;
        if let Some(agent) = &self.agent {
            if let Ok(mut agent) = agent.try_lock() {
                agent.set_provider(self.usage.provider(provider.client.clone(), "main"));
                if inherit_child {
                    agent.set_subagent_provider(Some(
                        self.usage.provider(provider.client.clone(), "child"),
                    ));
                }
                agent.set_model(choice.id.clone());
            }
        }
        if let Some(manager) = self.subagent_manager.as_ref().filter(|_| inherit_child) {
            let mut manager = manager.lock();
            manager.set_provider(self.usage.provider(provider.client, "child"));
            manager.set_model(choice.id);
        }
    }

    /// Resolve a picker prefix ("codex", "claude", "clinepass", "router"…)
    /// to a configured provider id. Aliases come from the catalog; OAuth
    /// providers get their own well-known short names.
    fn resolve_provider_prefix(&self, prefix: &str) -> Option<String> {
        let lower = prefix.trim().to_ascii_lowercase();
        // OAuth providers aren't in the catalog; accept their short names.
        if matches!(lower.as_str(), "codex" | "chatgpt" | "openai-codex") {
            return self
                .providers
                .iter()
                .find(|configured| configured.id == "openai-codex")
                .map(|configured| configured.id.clone());
        }
        let catalog_id = provider_catalog::find(&lower).map(|spec| spec.id.to_string());
        self.providers
            .iter()
            .find(|configured| {
                Some(configured.id.as_str()) == catalog_id.as_deref()
                    || catalog_id.as_deref()
                        == provider_catalog::by_id(&configured.id).map(|spec| spec.id)
            })
            .map(|configured| configured.id.clone())
            .or(catalog_id)
    }

    /// Status-bar display: qualified model id so the owning provider is
    /// always visible (codex/gpt-5.6-luna).
    fn model_display(&self) -> String {
        let provider = self
            .providers
            .get(self.provider_choice)
            .map(|configured| configured.id.as_str())
            .unwrap_or_default();
        let prefix = match provider {
            "openai-codex" => "codex",
            "" => return self.model.clone(),
            other => other,
        };
        format!("{prefix}/{}", self.model)
    }

    pub(crate) fn set_model(&mut self, model: String) {
        self.model = model;
        self.context_window = self
            .model_context_windows
            .get(&self.model)
            .copied()
            .unwrap_or_else(|| context_window_for_model(&self.model));
        self.refresh_context_pct();
        self.persist_prefs();
    }

    pub(crate) fn persist_prefs(&self) {
        if !self.prefs_enabled {
            return;
        }
        let mut plugins = host::load_prefs().plugins;
        if let Some(mode) = plugins.model_mode.as_mut().filter(|mode| mode.enabled) {
            if let Some(provider) = &self.model_provider {
                mode.main = Some(crate::model_mode::ModelTarget {
                    provider: provider.clone(),
                    model: self.model.clone(),
                });
            }
        }
        save_prefs(&Prefs {
            model: Some(self.model.clone()),
            effort: Some(self.effort.clone()),
            scope: Some(self.agent_mode.clone()),
            provider: self
                .providers
                .get(self.provider_choice)
                .map(|configured| configured.id.clone()),
            plugins,
        });
    }

    /// A live catalog can report a different window than the offline
    /// heuristic; keep the status bar honest about the model in use.
    pub(crate) fn refresh_context_window(&mut self) {
        if let Some(window) = self.model_context_windows.get(&self.model).copied() {
            if window != self.context_window {
                self.context_window = window;
                self.refresh_context_pct();
            }
        }
    }

    pub(crate) fn refresh_context_pct(&mut self) {
        self.context_pct = self
            .context_tokens
            .saturating_mul(100)
            .checked_div(self.context_window)
            .unwrap_or(0);
    }

    pub(crate) fn cycle_effort(&mut self) {
        self.effort = match self.effort.as_str() {
            "low" => "medium",
            "medium" => "high",
            "high" => "xhigh",
            _ => "low",
        }
        .to_string();
        #[cfg(feature = "pi-compat")]
        self.append_session(PiEntryType::ThinkingLevelChange {
            level: self.effort.clone(),
        });
        if let Some(agent) = &self.agent {
            if let Ok(mut agent) = agent.try_lock() {
                agent.set_reasoning_effort(Some(self.effort.clone()));
            }
        }
        self.persist_prefs();
    }

    /// Cycle the agent scope (`coding → research → plan → ask → computer_use`)
    /// with a single keystroke, mirroring how `BackTab` cycles reasoning effort.
    pub(crate) fn cycle_scope(&mut self, offset: isize, agent: &Arc<Mutex<Agent>>) {
        let scopes = host::cycle_scopes();
        let current = self.agent_mode.as_str();
        let index = scopes
            .iter()
            .position(|scope| *scope == current)
            .unwrap_or(0);
        let next = scopes[(index as isize + offset).rem_euclid(scopes.len() as isize) as usize];
        if let Ok(scope) = host::parse_host_scope(next) {
            if let Ok(mut agent) = agent.try_lock() {
                host::apply_scope(&mut agent, scope);
            }
        }
        self.agent_mode = next.to_string();
        self.persist_prefs();
    }

    pub(crate) fn provider_names(&self) -> String {
        if self.providers.is_empty() {
            "none".to_string()
        } else {
            self.providers
                .iter()
                .map(|provider| provider.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        }
    }

    pub(crate) fn open_config(&mut self) {
        self.config.open();
        self.clear_input();
    }

    pub(crate) fn open_provider_menu(&mut self) {
        self.close_config();
        self.selecting_model = false;
        self.provider_menu.open = true;
        self.clear_input();
    }

    pub(crate) fn close_provider_menu(&mut self) {
        self.provider_menu.open = false;
        self.clear_input();
    }

    pub(crate) fn open_login_menu(&mut self) {
        self.close_config();
        self.selecting_model = false;
        self.login_menu.open();
        self.clear_input();
    }

    pub(crate) fn close_config(&mut self) {
        self.config.close();
    }

    pub(crate) fn move_config_choice(&mut self, delta: isize) {
        let len = crate::config_menu::ConfigMenu::rows(self).len();
        self.config.move_choice(delta, len);
    }

    /// Run the currently highlighted config-menu entry. Returns `true` when the
    /// menu should stay open (state changed in place), `false` to close it.
    pub(crate) fn activate_config(
        &mut self,
        agent: &Arc<Mutex<Agent>>,
        tx: &tokio::sync::mpsc::UnboundedSender<AppEvent>,
    ) -> bool {
        match self.config.choice() {
            0 => {
                self.close_config();
                self.open_model_selector();
                self.refresh_remote_model_choices(tx.clone());
                false
            }
            1 => {
                self.cycle_scope(1, agent);
                true
            }
            2 => {
                self.cycle_effort();
                true
            }
            3 => {
                // OAuth login is interactive (browser flow); drop raw mode here.
                let result = run_login_from_tui(None);
                push_system_message(
                    self,
                    match result {
                        Ok(()) => {
                            "Login complete. Restart tk to load the new provider.".to_string()
                        }
                        Err(error) => format!("Login failed: {error}"),
                    },
                );
                false
            }
            _ => {
                let summary = providers_summary(self);
                push_system_message(self, summary);
                false
            }
        }
    }

    pub(crate) fn take_scrollback(&mut self, width: usize) -> Vec<Line<'static>> {
        // Keep a paused live response in place when its completion event arrives.
        // Returning to follow mode commits it to the terminal's native history.
        if !self.auto_scroll || width == 0 {
            return Vec::new();
        }
        let count = self
            .messages
            .iter()
            .take_while(|message| !message.is_streaming)
            .count();
        let trailing_break = count > 0
            && self.messages[count - 1].is_tool
            && self
                .messages
                .get(count)
                .is_some_and(|message| !message.is_tool);
        let completed: Vec<ChatMessage> = self.messages.drain(..count).collect();
        let mut lines = Vec::new();
        let mut previous_was_tool = false;
        for message in completed {
            let is_tool = message.is_tool;
            let rendered = render_scrollback_message(message, width);
            if needs_block_break(previous_was_tool, is_tool)
                && !rendered.is_empty()
                && !starts_with_blank(&rendered)
            {
                lines.push(Line::raw(""));
            }
            lines.extend(rendered);
            previous_was_tool = is_tool;
        }
        if trailing_break {
            lines.push(Line::raw(""));
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::{
        file_query, load_template, matching_slash_commands, search_files, todo_report, App,
        AppEvent, ChatMessage, ConfiguredProvider, HostSurface, MODELS_REFRESH_HINT,
    };
    use crate::models::{
        context_window_for_model, host_model_info, offline_codex_models, GPT_5_CONTEXT_WINDOW,
        PI_CODEX_GPT56,
    };
    #[cfg(feature = "pi-compat")]
    use crate::pi::{PiEntryType, PiSession};
    use crate::slash::{
        apply_budget_command, budget_summary, clean_search_text, handle_slash_command,
        plan_request, review_request,
    };
    #[cfg(feature = "pi-compat")]
    use crate::tui::restored_chat;
    use crate::tui::{bounded_plan_preview, tool_result_summary};
    use rx4::permissions::{PlanApprover, PlanDecision, PlanProposal};
    use rx4::provider::OpenAIProvider;
    use rx4::{TodoState, TodoStatus};
    use std::sync::Arc;
    use std::time::Instant;
    use tokio::sync::Mutex;

    fn provider(id: &str) -> ConfiguredProvider {
        ConfiguredProvider {
            id: id.to_string(),
            name: id.to_string(),
            client: Arc::new(OpenAIProvider::with_base_url(
                "http://localhost",
                "test",
                id,
                id,
            )),
        }
    }

    #[test]
    fn plan_and_review_requests_are_read_only_and_specific() {
        let plan = plan_request("add a session browser");
        assert!(plan.contains("add a session browser"));
        assert!(plan.contains("Do not modify the workspace"));
        let review = review_request("ui/tui/src/main.rs");
        assert!(review.contains("ui/tui/src/main.rs"));
        assert!(review.contains("actionable findings"));
        assert!(review.contains("Do not modify the workspace"));
    }

    #[tokio::test]
    async fn plan_approval_preview_round_trips_through_the_tui_channel() {
        let (approver, rx) = rx4::permissions::ChannelPlanApprover::pair();
        let proposal = PlanProposal {
            prompt: "ship the change".to_string(),
            plan: "Inspect, implement, and verify.".to_string(),
            calls: vec![rx4::agent::ToolCall {
                id: "call-1".to_string(),
                name: "bash".to_string(),
                arguments: r#"{"command":"cargo test"}"#.to_string(),
            }],
            turn: 0,
        };
        let worker = tokio::spawn(async move { approver.approve_plan(&proposal).await });
        let mut app = App::new();
        app.plan_rx = Some(rx);
        for _ in 0..10 {
            app.poll_pending_plan_approvals();
            if app.plan_prompt {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(app.plan_prompt);
        assert!(app.plan_rows.iter().any(|line| line.contains("cargo test")));
        app.resolve_plan(true);
        assert_eq!(worker.await.unwrap(), PlanDecision::Approve);
        assert!(!app.plan_prompt);
    }

    #[test]
    fn plan_preview_is_bounded_and_terminal_safe() {
        let proposal = PlanProposal {
            prompt: "inspect".to_string(),
            plan: "\u{1b}[31munsafe\u{1b}[0m".to_string(),
            calls: (0..30)
                .map(|index| rx4::agent::ToolCall {
                    id: format!("call-{index}"),
                    name: "read".to_string(),
                    arguments: "{}".to_string(),
                })
                .collect(),
            turn: 0,
        };
        let rows = bounded_plan_preview(&proposal);
        assert!(rows.len() <= super::PLAN_PREVIEW_MAX_LINES + 1);
        assert!(rows.iter().all(|row| !row.contains('\u{1b}')));
        assert!(rows.last().is_some_and(|row| row.contains("truncated")));
    }

    #[test]
    fn plan_preview_renders_tool_details_not_raw_json() {
        let proposal = PlanProposal {
            prompt: "status".to_string(),
            plan: "Check the tree.".to_string(),
            calls: vec![rx4::agent::ToolCall {
                id: "call-1".into(),
                name: "bash".into(),
                arguments: r#"{"command":"pwd && ls","timeout_sec":10}"#.into(),
            }],
            turn: 0,
        };
        let rows = bounded_plan_preview(&proposal);
        assert!(rows.contains(&"Check the tree.".to_string()));
        assert!(
            rows.iter().any(|row| row == "1. bash: pwd && ls"),
            "steps show the tool's primary argument, got {rows:?}"
        );
        assert!(
            !rows.iter().any(|row| row.contains("{\"")),
            "no raw JSON arguments in the plan rows: {rows:?}"
        );
    }

    #[test]
    fn budget_command_exposes_bounded_turn_controls() {
        let mut agent = rx4::agent::Agent::new();
        assert!(budget_summary(&agent).contains("max_turns=50"));
        agent.set_model("unpriced-model");
        let confirmation = apply_budget_command(&mut agent, "cost 1.25");
        assert!(confirmation.contains("1.2500"));
        assert!(confirmation.contains("No price"));
        assert!(budget_summary(&agent).contains("No price"));
        agent.set_model("gpt-4o");
        assert!(!budget_summary(&agent).contains("No price"));
        assert!(apply_budget_command(&mut agent, "time 90").contains("90s"));
        assert_eq!(
            apply_budget_command(&mut agent, "turns 7"),
            "Budget max_turns set to 7"
        );
        assert_eq!(agent.max_tool_iterations, 7);
        assert!(apply_budget_command(&mut agent, "time 999999").contains("capped"));
        assert_eq!(
            agent
                .budget
                .as_ref()
                .and_then(|budget| budget.max_duration_seconds),
            Some(super::MAX_BUDGET_DURATION_SECONDS)
        );
        assert!(apply_budget_command(&mut agent, "turns 999999").contains("capped"));
        assert_eq!(agent.max_tool_iterations, super::MAX_BUDGET_TURNS);
        assert!(apply_budget_command(&mut agent, "clear").contains("reset to 50"));
        assert_eq!(agent.max_tool_iterations, 50);
    }

    #[test]
    fn cost_counts_cached_input_once_across_provider_switches() {
        let mut app = App::new();
        let agent = Arc::new(Mutex::new(rx4::agent::Agent::new()));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        for (provider, input) in [("anthropic", 10), ("openai", 100)] {
            app.model_provider = Some(provider.into());
            app.handle_rx4_event(super::Rx4Event::Usage {
                model: "test".into(),
                estimated: false,
                usage: rx4::cost::TokenUsage {
                    input_tokens: input,
                    output_tokens: 5,
                    cache_read_tokens: 70,
                    cache_write_tokens: 20,
                },
            });
        }
        handle_slash_command(&mut app, "/cost", &agent, &tx);
        assert!(app.messages.iter().any(|message| {
            message.content.contains("200 tokens") && message.content.contains("70.0%")
        }));
    }

    #[test]
    fn file_query_tracks_only_the_active_mention() {
        assert_eq!(file_query("review @src/ma"), Some("src/ma"));
        assert_eq!(file_query("review @src/main.rs next"), None);
        assert_eq!(file_query("plain"), None);
    }

    #[test]
    fn file_search_is_bounded_and_ignore_aware() {
        let paths = search_files("src/", 2);
        assert!(!paths.is_empty());
        assert!(paths.len() <= 2);
        assert!(paths.iter().all(|path| path.contains("src/")));
    }

    #[test]
    fn file_selection_replaces_the_active_mention() {
        let mut app = App::new();
        app.input = "review @src/ma".to_string();
        app.file_suggestions = vec!["src/main.rs".to_string(), "src/markdown.rs".to_string()];
        app.move_file_choice(1);
        app.choose_file();
        assert_eq!(app.input, "review @src/markdown.rs ");
        assert!(app.file_suggestions.is_empty());
    }

    #[test]
    fn pasted_prefix_does_not_select_a_command() {
        for prefix in ["/q", "/res", "/que"] {
            let mut app = App::new();
            app.paste(prefix);
            assert!(app.slash_suggestions.is_empty());
            app.choose_slash_command();
            assert_eq!(app.input, prefix);
        }
    }

    #[test]
    fn pasted_arguments_cannot_be_replaced_by_stale_slash_choices() {
        for (prefix, suffix) in [("/re", "sume 2"), ("/queue", " clear")] {
            let mut app = App::new();
            app.input = prefix.into();
            app.cursor_to_end();
            app.refresh_slash_suggestions();
            let stale = app.slash_suggestions.clone();
            assert!(!stale.is_empty());
            app.paste(suffix);
            assert!(app.slash_suggestions.is_empty());
            app.slash_suggestions = stale;
            app.choose_slash_command();
            assert_eq!(app.input, format!("{prefix}{suffix}"));
        }
    }

    #[test]
    fn slash_suggestions_filter_and_insert_commands() {
        assert_eq!(
            matching_slash_commands("/co"),
            vec![
                "/config".to_string(),
                "/cost".to_string(),
                "/commands".to_string()
            ]
        );
        assert!(matching_slash_commands("/config show").is_empty());

        let mut app = App::new();
        app.input = "/m".to_string();
        app.refresh_slash_suggestions();
        assert!(app.slash_suggestions.contains(&"/mcp".to_string()));
        app.slash_choice = app
            .slash_suggestions
            .iter()
            .position(|command| command == "/model")
            .expect("model suggestion");
        app.choose_slash_command();
        assert_eq!(app.input, "/model ");
        assert!(app.slash_suggestions.is_empty());
    }

    #[test]
    fn provider_catalog_contains_opencode_go_and_every_xiaomi_token_region() {
        assert_eq!(
            super::provider_catalog::find("opencode").unwrap().id,
            "opencode-go"
        );
        for provider in [
            "xiaomi-token-plan-cn",
            "xiaomi-token-plan-ams",
            "xiaomi-token-plan-sgp",
        ] {
            assert!(super::provider_catalog::find(provider).is_some());
        }
        assert_eq!(
            super::provider_catalog::find("claude").unwrap().env_vars[0],
            "ANTHROPIC_API_KEY"
        );
    }

    #[test]
    fn provider_menu_is_searchable_and_reports_safe_key_setup() {
        let mut app = App::new();
        app.open_provider_menu();
        app.input = "opencode".to_string();
        app.provider_menu.reset_choice(&app.input);
        let selected = app.provider_menu.selected(&app.input).unwrap();
        assert_eq!(selected.id, "opencode-go");
        let details = crate::apikey::help_text(selected);
        assert!(details.contains("OPENCODE_API_KEY"));
        assert!(details.contains("keychain"));
    }

    #[test]
    fn search_results_are_bounded_and_terminal_safe() {
        assert_eq!(clean_search_text("a\tb", 20), "a b");
        assert_eq!(clean_search_text("\u{1b}[31mred", 20), " [31mred");
    }

    #[test]
    fn dismissing_suggestions_keeps_the_input() {
        let mut app = App::new();
        app.input = "/m".to_string();
        app.slash_suggestions = vec!["/model".to_string()];
        app.file_suggestions = vec!["src/main.rs".to_string()];
        app.pending_file_query = Some("src/ma".to_string());

        app.dismiss_suggestions();

        assert_eq!(app.input, "/m");
        assert!(app.slash_suggestions.is_empty());
        assert!(app.file_suggestions.is_empty());
        assert!(app.pending_file_query.is_none());
    }

    #[test]
    fn failed_prompt_is_restored_for_editing() {
        let mut app = App::new();
        app.handle_event(super::AppEvent::PromptFailed {
            prompt: "try this".to_string(),
        });
        assert_eq!(app.input, "try this");
        assert!(app.messages.is_empty());

        app.input = "next prompt".to_string();
        app.handle_event(super::AppEvent::PromptFailed {
            prompt: "try this".to_string(),
        });
        assert_eq!(app.input, "next prompt");
        assert!(app.messages.is_empty());
    }

    #[cfg(feature = "pi-compat")]
    #[test]
    fn continued_session_restores_transcript_and_tool_summary() {
        let mut session = PiSession::new("/project", "grok-4.5");
        session.append_message(rx4::provider::Role::User, "inspect");
        session.append(PiEntryType::Custom {
            extension: "telekinesis.tool_call".to_string(),
            payload: serde_json::json!({
                "id": "call-1",
                "name": "bash",
                "arguments": "{\"command\":\"pwd\"}",
            }),
        });
        session.append(PiEntryType::Custom {
            extension: "telekinesis.tool_result".to_string(),
            payload: serde_json::json!({
                "id": "call-1",
                "content": "/project",
                "is_error": false,
            }),
        });
        session.append_message(rx4::provider::Role::Assistant, "done");

        let messages = restored_chat(&session);
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0].content, "inspect");
        assert_eq!(messages[1].content, "pwd → /project");
        assert_eq!(messages[2].content, "done");
    }

    #[cfg(feature = "pi-compat")]
    #[test]
    fn slash_session_listing_and_resume() {
        const CHILD: &str = "TK_SESSION_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "app::tests::slash_session_listing_and_resume",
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

        let dir = crate::pi::pi_sessions_dir(&std::env::current_dir().unwrap());
        let mut other = PiSession::new("/project", "other-model");
        other.append_message(rx4::provider::Role::User, "different prompt");
        other.save_jsonl(&dir).unwrap();
        let mut session = PiSession::new("/project", "test-model");
        session.append_message(rx4::provider::Role::User, "saved message");
        let todos = TodoState {
            items: vec![rx4::TodoItem {
                id: "one".into(),
                content: "saved todo".into(),
                status: TodoStatus::InProgress,
                creation_confidence: 60,
                completion_confidence: None,
                verification_attempts: 0,
            }],
        };
        session.append(PiEntryType::Custom {
            extension: crate::pi::TODOS_EXTENSION.into(),
            payload: serde_json::to_value(&todos).unwrap(),
        });
        session.save_jsonl(&dir).unwrap();

        let mut app = App::new();
        let agent = Arc::new(Mutex::new(rx4::agent::Agent::new()));
        app.agent = Some(agent.clone());
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        handle_slash_command(&mut app, "/sessions", &agent, &tx);
        assert!(app.messages.last().unwrap().content.contains("[1]"));
        let files = crate::tui::session_files();
        let saved_index = files
            .iter()
            .position(|path| PiSession::load_jsonl(path).unwrap().header.model == "test-model")
            .unwrap()
            + 1;
        let other_index = 3 - saved_index;
        for query in ["TEST-MODEL", "SAVED MESSAGE"] {
            handle_slash_command(&mut app, &format!("/sessions {query}"), &agent, &tx);
            let listing = &app.messages.last().unwrap().content;
            assert!(listing.contains(&format!("[{saved_index}]")), "{listing}");
            assert!(!listing.contains(&format!("[{other_index}]")), "{listing}");
        }
        let filename = files[other_index - 1]
            .file_name()
            .unwrap()
            .to_string_lossy();
        handle_slash_command(&mut app, &format!("/sessions {filename}"), &agent, &tx);
        let listing = &app.messages.last().unwrap().content;
        assert!(listing.contains(&format!("[{other_index}]")), "{listing}");
        assert!(!listing.contains(&format!("[{saved_index}]")), "{listing}");
        handle_slash_command(&mut app, "/sessions no-such-session", &agent, &tx);
        assert!(app
            .messages
            .last()
            .unwrap()
            .content
            .contains("No matching sessions"));
        let guard = agent.try_lock().unwrap();
        handle_slash_command(&mut app, &format!("/resume {saved_index}"), &agent, &tx);
        assert!(app
            .messages
            .last()
            .unwrap()
            .content
            .contains("agent is busy"));
        assert!(app.session.is_none());
        assert!(guard.messages.read().is_empty());
        drop(guard);

        handle_slash_command(&mut app, &format!("/resume {saved_index}"), &agent, &tx);
        assert!(app
            .messages
            .iter()
            .any(|message| message.content == "saved message"));
        assert!(app
            .messages
            .iter()
            .any(|message| message.content.contains("load status: verified")));
        assert_eq!(app.todos.items[0].content, "saved todo");
        let guard = agent.try_lock().unwrap();
        assert_eq!(guard.messages.read().len(), 1);
        assert_eq!(guard.todos().items[0].content, "saved todo");
        drop(guard);

        app.queued_prompts = ["missed steer".into(), "follow-up".into()].into();
        app.queue_paused = true;
        let switch = format!("/resume {other_index}");
        handle_slash_command(&mut app, &switch, &agent, &tx);
        assert_eq!(app.session.as_ref().unwrap().0.header.model, "test-model");
        assert_eq!(
            agent.try_lock().unwrap().messages.read()[0].content,
            "saved message"
        );
        assert!(app.queue_paused);
        assert_eq!(app.queued_prompts, ["missed steer", "follow-up"]);
        let notice = &app.messages.last().unwrap().content;
        assert!(notice.contains("/queue resume") && notice.contains("/queue clear"));

        handle_slash_command(&mut app, "/queue clear", &agent, &tx);
        handle_slash_command(&mut app, &switch, &agent, &tx);
        assert_eq!(app.session.as_ref().unwrap().0.header.model, "other-model");
        assert!(app.queued_prompts.is_empty());

        use std::io::Write as _;
        let source = &files[saved_index - 1];
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(source)
            .unwrap();
        file.write_all(b"{\"partial\":").unwrap();
        drop(file);
        let source_bytes = std::fs::read(source).unwrap();
        let index = crate::tui::session_files()
            .iter()
            .position(|path| path == source)
            .unwrap()
            + 1;
        handle_slash_command(&mut app, &format!("/resume {index}"), &agent, &tx);
        assert!(app.messages.iter().any(|message| {
            message.content.contains("verified to record")
                && message.content.contains("partial trailing record")
        }));
        let (recovered, dir) = app.session.as_ref().unwrap();
        assert_ne!(recovered.jsonl_path(dir), *source);
        assert!(recovered.jsonl_path(dir).is_file());
        assert_eq!(std::fs::read(source).unwrap(), source_bytes);
    }

    #[test]
    fn embedded_template_ignores_stale_home_template() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join(".telekinesis")).unwrap();
        std::fs::write(
            home.path().join(".telekinesis/shell.crepus"),
            "stale template",
        )
        .unwrap();
        let template = load_template(None).unwrap();
        assert!(template.source().contains("Telekinesis v{version}"));
        assert!(!template.source().contains("stale template"));
    }

    #[test]
    fn explicit_template_override_is_available_for_development() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shell.crepus");
        std::fs::write(&path, "div\n  \"override\"").unwrap();
        assert!(load_template(Some(path.as_os_str())).is_ok());
    }

    #[test]
    fn queue_rejected_plan_pauses_unconsumed_steering_before_dispatch() {
        let engine = rx4::Agent::new();
        let mut app = App::new();
        app.steering = Some(super::Steering::new(&engine));
        app.busy = true;
        app.input = "use staging".into();
        app.steer_prompt();
        app.handle_event(AppEvent::Rx4(rx4::agent::Event::PlanDecided {
            decision: PlanDecision::Reject("rejected by user".into()),
        }));
        app.handle_event(AppEvent::Idle {
            retained_backups: vec![],
        });

        let agent = Arc::new(Mutex::new(engine));
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        app.mcp_connecting = true;
        app.dispatch_next(&agent, &tx);
        assert!(app.queue_paused && !app.busy);
        assert_eq!(app.queued_prompts, ["use staging"]);
        handle_slash_command(&mut app, "/queue resume", &agent, &tx);
        assert_eq!(app.pending_mcp_prompt.as_deref(), Some("use staging"));
    }

    #[test]
    fn queue_user_events_keep_browsed_history_and_unsent_draft() {
        let mut app = App::new();
        app.input_history = vec!["recent".into(), "older".into()];
        app.history_draft = "unsent".into();
        app.history_index = Some(1);
        app.input = app.history_get();
        for text in ["queued prompt", "consumed steering"] {
            app.handle_event(AppEvent::UserPrompt(text.into()));
            assert_eq!(app.history_get(), "older");
            assert_eq!(app.input, "older");
            assert_eq!(app.history_draft, "unsent");
        }
        assert_eq!(app.history_index, Some(3));
    }

    #[test]
    fn routine_spills_and_approval_stay_quiet_but_plan_feedback_survives() {
        let mut app = App::new();
        for status in [rx4::SpillStatus::Inline, rx4::SpillStatus::Spilled] {
            app.render_host_surface(HostSurface::ToolSpill {
                status,
                locator: "spill-id".into(),
                original_bytes: 8192,
            });
        }
        app.handle_rx4_event(rx4::agent::Event::PlanDecided {
            decision: PlanDecision::Approve,
        });
        assert!(app.messages.is_empty());
        app.handle_rx4_event(rx4::agent::Event::PlanDecided {
            decision: PlanDecision::Reject("wrong directory".into()),
        });
        app.handle_rx4_event(rx4::agent::Event::PlanDecided {
            decision: PlanDecision::Revise("use staging".into()),
        });
        assert_eq!(app.messages[0].content, "Plan rejected: wrong directory");
        assert_eq!(
            app.messages[1].content,
            "Plan revision requested: use staging"
        );
    }

    #[test]
    fn completed_activity_moves_to_terminal_scrollback() {
        let mut app = App::new();
        app.handle_rx4_event(rx4::agent::Event::ToolCall(rx4::agent::ToolCall {
            id: "read-1".to_string(),
            name: "read".to_string(),
            arguments: r#"{"path":"AGENTS.md"}"#.to_string(),
        }));
        assert!(app.take_scrollback(80).is_empty());
        app.handle_rx4_event(rx4::agent::Event::ToolExecutionEnd(
            rx4::agent::ToolResult {
                id: "read-1".to_string(),
                content: "one\ntwo".to_string(),
                is_error: false,
                error_kind: None,
                spill: None,
            },
        ));
        assert_eq!(
            app.take_scrollback(80)
                .into_iter()
                .map(|line| line.to_string())
                .collect::<Vec<_>>(),
            ["| read AGENTS.md → 2 lines"]
        );
        assert!(app.messages.is_empty());

        app.messages.push(ChatMessage {
            role: "user".to_string(),
            content: "review this repo".to_string(),
            is_tool: false,
            tool_name: String::new(),
            tool_call_id: String::new(),
            is_streaming: false,
        });
        assert_eq!(
            app.take_scrollback(80)
                .into_iter()
                .map(|line| line.to_string())
                .collect::<Vec<_>>(),
            ["> review this repo"]
        );
    }

    #[test]
    fn thinking_header_after_tools_starts_a_new_scrollback_group() {
        let mut app = App::new();
        app.messages.extend([
            ChatMessage {
                role: "assistant".to_string(),
                content: "## Inspecting top-level files".to_string(),
                is_tool: false,
                tool_name: String::new(),
                tool_call_id: String::new(),
                is_streaming: false,
            },
            ChatMessage {
                role: "tool".to_string(),
                content: " → 4 entries".to_string(),
                is_tool: true,
                tool_name: "ls".to_string(),
                tool_call_id: "ls-1".to_string(),
                is_streaming: false,
            },
            ChatMessage {
                role: "assistant".to_string(),
                content: "## Reviewing README for overview".to_string(),
                is_tool: false,
                tool_name: String::new(),
                tool_call_id: String::new(),
                is_streaming: false,
            },
            ChatMessage {
                role: "tool".to_string(),
                content: "README.md → 40 lines".to_string(),
                is_tool: true,
                tool_name: "read".to_string(),
                tool_call_id: "read-1".to_string(),
                is_streaming: false,
            },
        ]);

        let lines: Vec<String> = app
            .take_scrollback(80)
            .into_iter()
            .map(|line| line.to_string())
            .collect();
        let inspecting = lines
            .iter()
            .position(|line| line.contains("Inspecting top-level files"))
            .expect("first thinking header");
        let ls = lines
            .iter()
            .position(|line| line.starts_with("| ls"))
            .expect("first tool row");
        let reviewing = lines
            .iter()
            .position(|line| line.contains("Reviewing README for overview"))
            .expect("second thinking header");
        let read = lines
            .iter()
            .position(|line| line.starts_with("| read"))
            .expect("second tool row");

        assert!(inspecting < ls);
        assert!(ls < reviewing);
        assert!(reviewing < read);
        assert!(
            lines[reviewing - 1].trim().is_empty(),
            "expected a blank line before the next thinking header, got {lines:?}"
        );
        assert!(
            lines[inspecting + 1..ls]
                .iter()
                .all(|line| line.trim().is_empty() || line.starts_with("| ")),
            "tools should stay under the thinking header that precedes them: {lines:?}"
        );
        assert!(
            !lines[ls + 1..reviewing]
                .iter()
                .any(|line| !line.trim().is_empty()),
            "tool block should not run into the next thinking header: {lines:?}"
        );
    }

    #[test]
    fn message_delta_after_tools_opens_a_new_assistant_group() {
        let mut app = App::new();
        app.handle_rx4_event(rx4::agent::Event::MessageDelta {
            delta: "## Inspecting top-level files\n".to_string(),
        });
        app.handle_rx4_event(rx4::agent::Event::ToolCall(rx4::agent::ToolCall {
            id: "ls-1".to_string(),
            name: "ls".to_string(),
            arguments: r#"{"path":"."}"#.to_string(),
        }));
        app.handle_rx4_event(rx4::agent::Event::ToolExecutionEnd(
            rx4::agent::ToolResult {
                id: "ls-1".to_string(),
                content: "README.md\n".to_string(),
                is_error: false,
                error_kind: None,
                spill: None,
            },
        ));
        app.handle_rx4_event(rx4::agent::Event::MessageDelta {
            delta: "## Reviewing README for overview\n".to_string(),
        });

        assert!(app
            .messages
            .iter()
            .any(|message| message.is_tool && message.tool_name == "ls"));
        let headers: Vec<&str> = app
            .messages
            .iter()
            .filter(|message| !message.is_tool && message.role == "assistant")
            .map(|message| message.content.as_str())
            .collect();
        assert!(
            headers.iter().any(|content| content.contains("Inspecting")),
            "{headers:?}"
        );
        assert!(
            headers
                .iter()
                .any(|content| content.contains("Reviewing README")),
            "second thinking header should not append onto the previous assistant/tool widget: {headers:?}"
        );
        let review = app
            .messages
            .iter()
            .position(|message| !message.is_tool && message.content.contains("Reviewing README"))
            .unwrap();
        let ls = app
            .messages
            .iter()
            .position(|message| message.is_tool && message.tool_name == "ls")
            .unwrap();
        assert!(
            ls < review,
            "thinking header should lead the next tool sequence, not sit inside the previous one"
        );
    }

    #[test]
    fn live_template_inserts_gap_before_thinking_header_after_tools() {
        use crepuscularity_tui::ratatui::backend::TestBackend;
        use crepuscularity_tui::ratatui::Terminal;

        let mut template = load_template(None).unwrap();
        let mut app = App::new();
        app.messages.extend([
            ChatMessage {
                role: "tool".to_string(),
                content: " → 4 entries".to_string(),
                is_tool: true,
                tool_name: "ls".to_string(),
                tool_call_id: "ls-1".to_string(),
                is_streaming: false,
            },
            ChatMessage {
                role: "assistant".to_string(),
                content: "Reviewing README for overview".to_string(),
                is_tool: false,
                tool_name: String::new(),
                tool_call_id: String::new(),
                is_streaming: false,
            },
            ChatMessage {
                role: "tool".to_string(),
                content: "README.md → 40 lines".to_string(),
                is_tool: true,
                tool_name: "read".to_string(),
                tool_call_id: "read-1".to_string(),
                is_streaming: false,
            },
        ]);
        app.update_template(&mut template);
        let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
        terminal
            .draw(|frame| template.draw(frame, frame.area()).unwrap())
            .unwrap();
        let buffer = terminal.backend().buffer();
        let width = buffer.area.width as usize;
        let rows: Vec<String> = buffer
            .content()
            .chunks(width)
            .map(|row| {
                row.iter()
                    .map(|cell| cell.symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect();
        let ls = rows
            .iter()
            .position(|row| row.contains("| ls"))
            .expect("tool row");
        let header = rows
            .iter()
            .position(|row| row.contains("Reviewing README for overview"))
            .expect("thinking header");
        let read = rows
            .iter()
            .position(|row| row.contains("| read"))
            .expect("next tool row");
        assert!(ls < header);
        assert!(header < read);
        assert!(
            rows[ls + 1..header]
                .iter()
                .any(|row| row.trim().is_empty()),
            "expected a blank row between the previous tool block and the next thinking header: {rows:?}"
        );
    }

    #[test]
    fn parallel_tool_results_update_the_matching_activity() {
        let mut app = App::new();
        for (id, name, arguments) in [
            ("read-1", "read", r#"{"path":"AGENTS.md"}"#),
            ("bash-1", "bash", r#"{"command":"pwd"}"#),
        ] {
            app.handle_rx4_event(rx4::agent::Event::ToolCall(rx4::agent::ToolCall {
                id: id.to_string(),
                name: name.to_string(),
                arguments: arguments.to_string(),
            }));
        }
        app.handle_rx4_event(rx4::agent::Event::ToolExecutionEnd(
            rx4::agent::ToolResult {
                id: "read-1".to_string(),
                content: "one\ntwo".to_string(),
                is_error: false,
                error_kind: None,
                spill: None,
            },
        ));

        assert!(!app.messages[0].is_streaming);
        assert!(app.messages[0].content.ends_with("2 lines"));
        assert!(app.messages[1].is_streaming);
        assert_eq!(app.messages[1].tool_call_id, "bash-1");
    }

    #[test]
    fn host_surfaces_render_like_tool_and_approval_events() {
        let mut app = App::new();
        app.render_host_surface(HostSurface::RetryReason {
            retry_reason: "sandbox deny".into(),
            layer: "NestedFs".into(),
        });
        app.render_host_surface(HostSurface::ProcessStdin {
            process_id: "pty-9".into(),
            bytes: 3,
        });
        app.render_host_surface(HostSurface::ProcessStdin {
            process_id: "pty-9".into(),
            bytes: 4,
        });
        // Ask mode (the default) gates on a real approval, so the notice
        // renders. Explicit bypass suppresses it; asserted below.
        let (approver, _approval_rx) = crate::channel_approver::ChannelApprover::pair();
        app.approval_mode = Some(approver.mode());
        app.render_host_surface(HostSurface::RequestPermissions {
            tool: "write".into(),
            paths: vec!["src/lib.rs".into()],
        });
        app.render_host_surface(HostSurface::PatchHunk {
            path: "src/lib.rs".into(),
            hunk: "@@ -1 +1 @@\n".into(),
        });
        app.render_host_surface(HostSurface::PatchHunk {
            path: "src/lib.rs".into(),
            hunk: "+fn main() {}\n".into(),
        });
        app.render_host_surface(HostSurface::ProcessStart {
            process_id: "pty-9".into(),
            program: "cat".into(),
        });
        app.render_host_surface(HostSurface::ProcessEnd {
            process_id: "pty-9".into(),
            exit_code: Some(0),
        });
        app.render_host_surface(HostSurface::Recovery {
            action: rx4::RecoveryKind::Prefill,
            reason: "Continue from where you left off.".into(),
        });
        app.render_host_surface(HostSurface::Recovery {
            action: rx4::RecoveryKind::Nudge,
            reason: "The same tool call is repeating. Change arguments or stop.".into(),
        });
        app.render_host_surface(HostSurface::Recovery {
            action: rx4::RecoveryKind::Halt,
            reason: "empty turn limit reached (2/3)".into(),
        });
        app.render_host_surface(HostSurface::ToolSpill {
            status: rx4::SpillStatus::SpillFailed,
            locator: String::new(),
            original_bytes: 20,
        });

        assert_eq!(app.messages[0].role, "system");
        assert_eq!(app.messages[0].content, "retry: sandbox deny (NestedFs)");
        assert_eq!(app.messages[1].tool_name, "pty");
        assert_eq!(app.messages[1].content, "3 bytes\n4 bytes\ncat\nexit 0");
        assert!(!app.messages[1].is_streaming);
        assert_eq!(
            app.messages[2].content,
            "Approval required: write (src/lib.rs)"
        );
        assert_eq!(app.messages[3].tool_name, "patch");
        assert_eq!(app.messages[3].content, "@@ -1 +1 @@\n+fn main() {}\n");
        assert!(app.messages[3].is_streaming);
        assert_eq!(app.messages[4].role, "system");
        assert_eq!(
            app.messages[4].content,
            "recovery prefill: Continue from where you left off."
        );
        assert_eq!(app.messages[5].role, "system");
        assert_eq!(
            app.messages[5].content,
            "The same tool call is repeating. Change arguments or stop."
        );
        assert_eq!(app.messages[6].role, "error");
        assert_eq!(
            app.messages[6].content,
            "recovery halt: empty turn limit reached (2/3)"
        );
        assert_eq!(app.messages[7].role, "error");
        assert_eq!(
            app.messages[7].content,
            "Could not save the full tool output (20 bytes). Only a preview is available."
        );
    }

    #[test]
    fn bypass_mode_suppresses_permission_notices() {
        let mut app = App::new();
        let (approver, _approval_rx) = crate::channel_approver::ChannelApprover::pair();
        app.approval_mode = Some(approver.mode());
        app.set_tool_approval_bypass(true);
        app.messages.clear();
        app.render_host_surface(HostSurface::RequestPermissions {
            tool: "bash".into(),
            paths: Vec::new(),
        });
        assert!(
            !app.messages
                .iter()
                .any(|message| message.content.starts_with("Approval required")),
            "bypass auto-grants, so the notice is noise"
        );
    }

    #[test]
    fn scrollback_wraps_unicode_without_splitting_characters() {
        let mut app = App::new();
        app.messages.push(ChatMessage {
            role: "user".to_string(),
            content: "review — then fix".to_string(),
            is_tool: false,
            tool_name: String::new(),
            tool_call_id: String::new(),
            is_streaming: false,
        });
        assert_eq!(
            app.take_scrollback(10)
                .into_iter()
                .map(|line| line.to_string())
                .collect::<Vec<_>>(),
            ["> review", "  — then", "  fix"]
        );
    }

    #[test]
    fn bash_failures_are_tidy() {
        assert_eq!(
            tool_result_summary("bash", "permission denied\n(exit code: -1)", false),
            "failed · exit -1"
        );
        assert_eq!(
            tool_result_summary("bash", "(exit code: 23)\nnested log\n(exit code: 4)", false),
            "failed · exit 23"
        );
        assert_eq!(tool_result_summary("bash", "hello\n", false), "hello");
    }

    #[test]
    fn cancelling_active_turn_denies_prompt_and_stops_streaming() {
        let mut app = App::new();
        let agent = rx4::agent::Agent::new();
        app.steering = Some(super::Steering::new(&agent));
        app.busy = true;
        app.permission_prompt = true;
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        app.permission_respond = Some(tx);
        app.messages.push(ChatMessage {
            role: "assistant".to_string(),
            content: "working".to_string(),
            is_tool: false,
            tool_name: String::new(),
            tool_call_id: String::new(),
            is_streaming: true,
        });

        app.cancel_turn();

        assert_eq!(rx.recv().unwrap(), rx4::permissions::Decision::Deny);
        assert!(!app.permission_prompt);
        assert!(!app.messages[0].is_streaming);
        assert!(app.busy);
        app.handle_event(super::AppEvent::Idle {
            retained_backups: vec![],
        });
        assert!(!app.busy);
    }

    #[test]
    fn cancelling_before_mcp_connects_discards_the_pending_turn() {
        let mut app = App::new();
        app.mcp_connecting = true;
        app.pending_mcp_prompt = Some("do not run".into());
        app.busy = true;
        app.cancel_turn();
        assert!(app.pending_mcp_prompt.is_none());
        assert!(!app.busy);
        assert!(app.mcp_connecting);
    }

    #[test]
    fn cancellation_events_are_not_rendered_as_errors() {
        let mut app = App::new();
        app.cancellation_requested = true;
        app.handle_rx4_event(rx4::agent::Event::Error("request cancelled".to_string()));
        assert!(app.messages.is_empty());

        app.handle_rx4_event(rx4::agent::Event::Error("provider unavailable".to_string()));
        assert_eq!(app.messages.len(), 1);
    }

    #[test]
    fn model_selector_and_effort_cycle_update_state() {
        let mut app = App::new();
        app.providers = vec![provider("openai")];
        app.open_model_selector();
        assert!(app.model_choice.is_some());
        assert!(!app.model_choices.is_empty());
        assert!(app
            .filtered_models()
            .iter()
            .all(|model| model.provider == "openai"));
        app.move_model_choice(1);
        app.choose_model();
        assert!(app.model_choice.is_none());
        assert!(app.model.starts_with("gpt-"));

        app.cycle_effort();
        assert_eq!(app.effort, "xhigh");
        app.cycle_effort();
        assert_eq!(app.effort, "low");
    }

    #[test]
    fn codex_and_gpt5_models_use_their_context_window() {
        let mut app = App::new();
        app.providers = vec![provider("openai-codex")];
        app.open_model_selector();
        // The codex catalog matches pi's openai-codex.json, minus models a
        // ChatGPT account cannot call.
        for model in offline_codex_models() {
            assert!(
                app.model_choices.iter().any(|choice| choice.id == model),
                "missing codex model {model}"
            );
            if model.starts_with("gpt-5.5") {
                assert_eq!(context_window_for_model(model), GPT_5_CONTEXT_WINDOW);
            }
        }
        for model in PI_CODEX_GPT56 {
            assert!(
                app.model_choices.iter().any(|choice| choice.id == model),
                "missing codex model {model}"
            );
            assert_eq!(context_window_for_model(model), GPT_5_CONTEXT_WINDOW);
        }
        // pi parity: models that belong to the openai API catalog, not codex.
        for model in ["gpt-5.5-pro", "gpt-5.4-pro", "gpt-5.4-nano"] {
            assert!(
                !app.model_choices
                    .iter()
                    .any(|choice| choice.id == model && choice.provider == "openai-codex"),
                "{model} is not in pi's codex catalog"
            );
        }

        app.context_tokens = 525_000;
        app.set_model("gpt-5.5".to_string());
        assert_eq!(app.context_window, GPT_5_CONTEXT_WINDOW);
        assert_eq!(app.context_pct, 50);
    }

    #[test]
    fn openai_provider_lists_pi_gpt5_catalog() {
        let mut app = App::new();
        app.providers = vec![provider("openai")];
        app.open_model_selector();
        for model in super::PI_OPENAI_GPT5 {
            assert!(
                app.model_choices.iter().any(|choice| choice.id == model),
                "missing openai model {model}"
            );
        }
        // Context windows follow pi's catalog for models rx4 lacks.
        assert_eq!(
            context_window_for_model("gpt-5.5-pro"),
            GPT_5_CONTEXT_WINDOW
        );
        assert_eq!(
            context_window_for_model("gpt-5.4-pro"),
            GPT_5_CONTEXT_WINDOW
        );
        assert_eq!(context_window_for_model("gpt-5-mini"), 400_000);
        assert_eq!(context_window_for_model("gpt-5.3-codex-spark"), 128_000);
    }

    #[test]
    fn model_search_collapses_providers() {
        let mut app = App::new();
        app.providers = vec![provider("openai"), provider("openai-codex")];
        app.open_model_selector();
        // The provider rail sits on the first configured provider ("openai"), so
        // without a query only that provider's models show.
        assert!(app
            .filtered_models()
            .iter()
            .all(|model| model.provider == "openai"));
        // A query searches the whole catalog across every configured provider.
        app.input = "gpt-5.4".to_string();
        app.reset_model_choice();
        let ids: Vec<&str> = app
            .filtered_models()
            .iter()
            .map(|model| model.id.as_str())
            .collect();
        assert!(
            ids.contains(&"gpt-5.4"),
            "search should cross providers, got {ids:?}"
        );
        assert!(ids.iter().all(|id| id.contains("gpt-5.4")));
    }

    #[test]
    fn config_menu_and_thinking_render_without_template_errors() {
        use crepuscularity_tui::ratatui::backend::TestBackend;
        use crepuscularity_tui::ratatui::Terminal;

        let mut template = load_template(None).unwrap();
        let mut app = App::new();
        app.config.open();
        for _ in 0..1 {
            app.config
                .move_choice(1, crate::config_menu::ConfigMenu::rows(&app).len());
        }
        app.messages.push(ChatMessage {
            role: "assistant".to_string(),
            content: String::new(),
            is_tool: false,
            tool_name: String::new(),
            tool_call_id: String::new(),
            is_streaming: true,
        });
        app.update_template(&mut template);
        let mut terminal = Terminal::new(TestBackend::new(200, 20)).unwrap();
        terminal
            .draw(|frame| template.draw(frame, frame.area()).unwrap())
            .unwrap();
        let output =
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .fold(String::new(), |mut out, cell| {
                    out.push_str(cell.symbol());
                    out
                });
        assert!(output.contains("config ·"));
        assert!(output.contains("scope ·"));
        assert!(output.contains("thinking"));
    }

    #[test]
    fn cycle_scope_wraps_through_all_scopes() {
        let mut app = App::new();
        let agent = rx4::agent::Agent::new();
        let agent = Arc::new(Mutex::new(agent));
        app.agent_mode = "coding".to_string();
        app.cycle_scope(1, &agent);
        assert_eq!(app.agent_mode, "research");
        app.cycle_scope(1, &agent);
        assert_eq!(app.agent_mode, "plan");
        if cfg!(feature = "computer-use") {
            app.cycle_scope(2, &agent);
            assert_eq!(app.agent_mode, "computer_use");
            app.cycle_scope(1, &agent);
            assert_eq!(app.agent_mode, "coding");
            app.cycle_scope(-1, &agent);
            assert_eq!(app.agent_mode, "computer_use");
        } else {
            app.cycle_scope(1, &agent);
            assert_eq!(app.agent_mode, "ask");
            app.cycle_scope(1, &agent);
            assert_eq!(app.agent_mode, "coding");
            app.cycle_scope(-1, &agent);
            assert_eq!(app.agent_mode, "ask");
        }
    }

    #[test]
    fn config_menu_opens_and_activates() {
        let mut app = App::new();
        app.config.close();
        app.open_config();
        assert!(app.config.open);
        assert_eq!(app.config.choice(), 0);
        let agent = rx4::agent::Agent::new();
        let agent = Arc::new(Mutex::new(agent));
        let (_tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        // Choice 1 cycles scope in place and keeps the menu open.
        while app.config.choice() != 1 {
            app.config
                .move_choice(1, crate::config_menu::ConfigMenu::rows(&app).len());
        }
        assert!(app.activate_config(&agent, &_tx));
        assert!(app.config.open);
        // Choice 4 shows the summary; a `false` return tells the caller to close.
        while app.config.choice() != 4 {
            app.config
                .move_choice(1, crate::config_menu::ConfigMenu::rows(&app).len());
        }
        assert!(!app.activate_config(&agent, &_tx));
        app.close_config();
        assert!(!app.config.open);
        assert!(app.messages.iter().any(|m| m.role == "system"));
    }

    #[test]
    fn busy_line_moves_model_out_of_footer_until_idle() {
        use crepuscularity_tui::ratatui::{backend::TestBackend, Terminal};

        let mut app = App::new();
        app.model = "test-model-with-a-long-name".into();
        app.busy = true;
        app.spinner_start = Instant::now() - std::time::Duration::from_secs(42);
        let mut template = load_template(None).unwrap();
        let mut render = |app: &mut App, width| {
            let height = app.inline_height(width, 24);
            app.prepare_frame(&mut template, width, height);
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| template.draw(frame, frame.area()).unwrap())
                .unwrap();
            terminal
                .backend()
                .buffer()
                .content()
                .chunks(width as usize)
                .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
                .collect::<Vec<_>>()
        };
        let rows = render(&mut app, 32);
        assert_eq!(rows.len(), 3);
        assert!(rows[0].contains("thinking · 42s · test-model"), "{rows:?}");
        assert!(rows[1].starts_with("> "));
        assert_eq!(rows.join("\n").matches("test-model").count(), 1);

        app.handle_rx4_event(rx4::agent::Event::TurnStart { turn: 2 });
        let busy = render(&mut app, 80).join("\n");
        assert!(busy.contains("step 3 · Esc to stop · test-model"), "{busy}");
        assert!(render(&mut app, 32).join("\n").contains("Esc stop"));

        app.handle_rx4_event(rx4::agent::Event::MessageDelta {
            delta: "Hello".into(),
        });
        assert_eq!(app.activity(), "writing");
        app.handle_event(AppEvent::Idle {
            retained_backups: vec![],
        });
        let idle = render(&mut app, 80).join("\n");
        assert!(!idle.contains("writing"));
        assert!(idle.contains("test-model-with-a-long-name · high"));
    }

    #[test]
    fn embedded_template_renders_compact_header_and_prompt() {
        use crepuscularity_tui::ratatui::backend::TestBackend;
        use crepuscularity_tui::ratatui::Terminal;

        let mut template = load_template(None).unwrap();
        App::new().update_template(&mut template);
        let mut terminal = Terminal::new(TestBackend::new(200, 9)).unwrap();
        terminal
            .draw(|frame| template.draw(frame, frame.area()).unwrap())
            .unwrap();
        let output =
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .fold(String::new(), |mut output, cell| {
                    output.push_str(cell.symbol());
                    output
                });
        assert!(output.contains("$0.000"));
        assert!(output.contains("no-model · high"));
        assert!(output.contains("> "));
    }

    #[test]
    fn live_tail_and_edit_caret_survive_compact_normal_and_wide_frames() {
        use crepuscularity_tui::ratatui::{backend::TestBackend, Terminal};

        for (width, height) in [(32, 8), (80, 12), (180, 12)] {
            let mut app = App::new();
            let draft = format!("{}tail界", "long draft ".repeat(80));
            app.insert_at_cursor(&draft);
            app.messages.push(ChatMessage {
                role: "assistant".into(),
                content: format!("{}live-tail", "earlier line\n".repeat(200)),
                is_tool: false,
                tool_name: String::new(),
                tool_call_id: String::new(),
                is_streaming: true,
            });
            let mut template = load_template(None).unwrap();
            app.prepare_frame(&mut template, width, height);
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| {
                    template.draw_if_changed(frame, frame.area()).unwrap();
                })
                .unwrap();
            let output = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(output.contains("live-tail"), "{width}x{height}: {output}");
            assert!(output.contains("tail界"), "{width}x{height}: {output}");
            assert!(output.contains("no-model"), "{width}x{height}: {output}");
            assert_eq!(app.expanded_input(), draft);
            app.cursor_to_start();
            app.prepare_frame(&mut template, width, height);
            assert!(template
                .context()
                .get_str("input_after")
                .starts_with("long draft"));
        }
    }

    #[test]
    fn narrow_live_messages_wrap_before_and_after_overflow() {
        use crepuscularity_tui::ratatui::{backend::TestBackend, Terminal};

        for role in ["assistant", "user", "tool"] {
            for repeats in [3, 40] {
                let mut app = App::new();
                app.messages.push(ChatMessage {
                    role: role.into(),
                    content: format!("{}visible-tail", "some words here ".repeat(repeats)),
                    is_tool: role == "tool",
                    tool_name: "bash".into(),
                    tool_call_id: String::new(),
                    is_streaming: true,
                });
                let mut template = load_template(None).unwrap();
                app.prepare_frame(&mut template, 32, 10);
                let mut terminal = Terminal::new(TestBackend::new(32, 10)).unwrap();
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
                assert!(
                    output.contains("visible-tail"),
                    "{role} {repeats}: {output}"
                );
            }
        }
    }

    #[test]
    fn compact_command_window_keeps_last_selection_visible() {
        use crepuscularity_tui::ratatui::{backend::TestBackend, Terminal};

        let mut app = App::new();
        app.input = "/".into();
        app.cursor_to_end();
        app.refresh_slash_suggestions();
        app.slash_choice = app.slash_suggestions.len() - 1;
        let expected = app.slash_suggestions.last().unwrap().clone();
        let mut template = load_template(None).unwrap();
        app.prepare_frame(&mut template, 40, 8);
        let mut terminal = Terminal::new(TestBackend::new(40, 8)).unwrap();
        terminal
            .draw(|frame| {
                template.draw_if_changed(frame, frame.area()).unwrap();
            })
            .unwrap();
        let output = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(output.contains(&expected), "{output}");
        assert!(output.contains("> /"), "{output}");
    }

    #[test]
    fn unchanged_frame_repaints_after_resize_and_invalidation() {
        use crepuscularity_tui::ratatui::{backend::TestBackend, Terminal};

        let mut app = App::new();
        app.insert_at_cursor("recoverable draft");
        let mut template = load_template(None).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
        for (width, height) in [(80, 12), (32, 8), (120, 12)] {
            terminal.backend_mut().resize(width, height);
            app.prepare_frame(&mut template, width, height);
            template.invalidate();
            terminal
                .draw(|frame| {
                    template.draw_if_changed(frame, frame.area()).unwrap();
                })
                .unwrap();
            let output = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(
                output.contains("recoverable draft"),
                "{width}x{height}: {output}"
            );
        }
    }

    #[test]
    fn compact_plan_keeps_decision_visible_while_paging_every_row() {
        use crepuscularity_tui::ratatui::{backend::TestBackend, Terminal};

        let mut app = App::new();
        app.plan_prompt = true;
        app.auto_scroll = false;
        app.plan_rows = (0..24).map(|index| format!("step-{index:02}")).collect();
        let mut template = load_template(None).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(40, 8)).unwrap();
        let mut seen = String::new();
        for _ in 0..24 {
            app.prepare_frame(&mut template, 40, 8);
            terminal
                .draw(|frame| {
                    template.draw_if_changed(frame, frame.area()).unwrap();
                })
                .unwrap();
            let output = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(output.contains("y approve"), "{output}");
            assert!(output.contains("n reject"), "{output}");
            seen.push_str(&output);
            app.scroll_live(1, 40, 8);
        }
        for index in 0..24 {
            assert!(
                seen.contains(&format!("step-{index:02}")),
                "missing step {index}: {seen}"
            );
        }
        app.resolve_plan(false);
        assert!(app.auto_scroll);
    }

    #[test]
    fn paused_completed_response_stays_visible_until_follow_resumes() {
        let mut app = App::new();
        app.messages.push(ChatMessage {
            role: "assistant".into(),
            content: "final response".into(),
            is_tool: false,
            tool_name: String::new(),
            tool_call_id: String::new(),
            is_streaming: false,
        });
        app.auto_scroll = false;
        assert!(app.take_scrollback(80).is_empty());
        assert_eq!(app.messages.len(), 1);
        app.auto_scroll = true;
        assert!(!app.take_scrollback(80).is_empty());
        assert!(app.messages.is_empty());
    }

    #[test]
    fn pasted_code_preserves_indentation_without_terminal_controls() {
        let mut app = App::new();
        app.paste("if ready:\r\n\trun()\u{1b}");
        assert_eq!(app.expanded_input(), "if ready:\n    run()");
    }

    #[test]
    #[ignore = "exports safe-demo cells; set TK_TUI_CAPTURE_DIR to an ignored artifact directory"]
    fn export_terminal_cells() {
        use crepuscularity_tui::ratatui::{
            backend::TestBackend, Terminal, TerminalOptions, Viewport,
        };

        let dir = std::path::PathBuf::from(
            std::env::var_os("TK_TUI_CAPTURE_DIR").expect("TK_TUI_CAPTURE_DIR"),
        );
        std::fs::create_dir_all(&dir).unwrap();
        for (scene, width, height) in [
            ("default", 100, 24),
            ("compact", 40, 8),
            ("tool-role", 100, 24),
            ("long-session", 120, 30),
        ] {
            let mut app = App::new();
            app.project = "demo-project".into();
            app.branch = "main".into();
            app.model = "gpt-5.4".into();
            app.input_history.clear();
            if scene == "compact" {
                app.insert_at_cursor("Review the diff before making changes");
            } else if scene != "default" {
                app.messages.push(ChatMessage {
                    role: "user".into(),
                    content: "Review the workspace and run the focused tests.".into(),
                    is_tool: false,
                    tool_name: String::new(),
                    tool_call_id: String::new(),
                    is_streaming: false,
                });
                for index in 0..if scene == "long-session" { 80 } else { 1 } {
                    app.messages.push(ChatMessage {
                        role: "tool".into(),
                        content: format!("cargo test --lib · pass {} · 42 tests passed", index + 1),
                        is_tool: true,
                        tool_name: "bash".into(),
                        tool_call_id: format!("demo-{index}"),
                        is_streaming: false,
                    });
                }
                app.messages.push(ChatMessage {
                    role: "assistant".into(),
                    content: "The focused tests passed. No files were changed.\n\nThe workspace is ready for review.".into(),
                    is_tool: false,
                    tool_name: String::new(),
                    tool_call_id: String::new(),
                    is_streaming: false,
                });
                app.insert_at_cursor("Show me the relevant diff");
            }
            let mut terminal = Terminal::with_options(
                TestBackend::new(width, height),
                TerminalOptions {
                    viewport: Viewport::Inline(12),
                },
            )
            .unwrap();
            let scrollback = app.take_scrollback(width as usize);
            for chunk in scrollback.chunks(1024) {
                terminal
                    .insert_before(chunk.len() as u16, |buffer| {
                        for (index, line) in chunk.iter().enumerate() {
                            buffer.set_line(0, index as u16, line, width);
                        }
                    })
                    .unwrap();
            }
            let mut template = load_template(None).unwrap();
            app.prepare_frame(&mut template, width, height.min(12));
            // Fixture data only: do not export the machine's request totals.
            template.set("usage", "0 req · 0 tok");
            // Freeze only the blink phase, not the renderer or its styling.
            template.set("cursor", "▌");
            terminal
                .draw(|frame| {
                    template.draw_if_changed(frame, frame.area()).unwrap();
                })
                .unwrap();
            let cells = |buffer: &crepuscularity_tui::ratatui::buffer::Buffer| {
                buffer
                    .content()
                    .chunks(width as usize)
                    .map(|row| {
                        row.iter()
                            .map(|cell| {
                                serde_json::json!({
                                    "symbol": cell.symbol(),
                                    "fg": format!("{:?}", cell.fg),
                                    "bg": format!("{:?}", cell.bg),
                                    "modifier": format!("{:?}", cell.modifier),
                                })
                            })
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>()
            };
            let capture = serde_json::json!({
                "scene": scene, "width": width, "height": height,
                "renderer": "crepuscularity-tui 0.4.24 e3ac4b1c414a16681cb2ed25aeb84df29298b6f3",
                "rows": cells(terminal.backend().buffer()),
                "scrollback": cells(terminal.backend().scrollback()),
            });
            std::fs::write(
                dir.join(format!("{scene}.json")),
                serde_json::to_vec_pretty(&capture).unwrap(),
            )
            .unwrap();
        }
    }

    #[test]
    fn paste_collapses_large_content_and_keeps_short_multiline_content() {
        let mut app = App::new();
        app.insert_newline();
        assert_eq!(app.input, "\n");
        app.clear_input();
        app.paste("first\r\nsecond");
        assert_eq!(app.input, "first\nsecond");

        let large = (1..=11)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        app.clear_input();
        app.paste(&large);
        assert_eq!(app.input, "[paste #1]");
        assert_eq!(app.expanded_input(), large);
    }

    #[test]
    fn input_cursor_edits_in_the_middle_of_the_draft() {
        let mut app = App::new();
        app.input = "fix the bug".to_string();
        app.cursor_to_end();
        app.move_cursor(-3);
        app.insert_at_cursor("real ");
        assert_eq!(app.input, "fix the real bug");

        // Backspace removes the char before the cursor.
        app.input = "fix the bug".to_string();
        app.cursor_to_end();
        app.move_cursor(-3);
        app.delete_back_at_cursor();
        assert_eq!(app.input, "fix thebug");

        // Delete removes the char after the cursor.
        app.input = "fix the bug".to_string();
        app.cursor_to_end();
        app.move_cursor(-3);
        app.delete_forward_at_cursor();
        assert_eq!(app.input, "fix the ug");

        // Ctrl+U / Ctrl+K style deletes.
        app.input = "fix the bug".to_string();
        app.cursor_to_end();
        app.move_cursor(-3);
        app.delete_to_start();
        assert_eq!(app.input, "bug");
        app.delete_to_end();
        assert_eq!(app.input, "");
    }

    #[test]
    fn input_word_navigation_and_delete_word() {
        let mut app = App::new();
        app.input = "one two three".to_string();
        app.cursor_to_start();
        app.move_word(1);
        assert_eq!(app.cursor, 4);
        app.move_word(1);
        assert_eq!(app.cursor, 8);
        app.move_word(-1);
        assert_eq!(app.cursor, 4);

        app.input = "one two three".to_string();
        app.cursor_to_end();
        app.delete_word_back();
        assert_eq!(app.input, "one two ");

        // From the middle of a word, delete back to the word start (emacs-style).
        app.input = "one two three".to_string();
        app.cursor_to_end();
        app.move_cursor(-1);
        app.delete_word_back();
        assert_eq!(app.input, "one two e");
    }

    #[test]
    fn fuzzy_matching_ranks_subsequence_and_swap_matches() {
        use super::fuzzy_match;
        assert!(fuzzy_match("gpt55", "gpt-5.5").is_some(), "swap fallback");
        assert!(fuzzy_match("5.5", "gpt-5.5").is_some());
        assert!(fuzzy_match("openai", "openai gpt-5.5").is_some());
        assert!(fuzzy_match("zzz", "gpt-5.5").is_none());
        // Exact match ranks better than a gap-heavy subsequence.
        let exact = fuzzy_match("gpt-5.5", "gpt-5.5").unwrap();
        let fuzzy = fuzzy_match("gpt55", "gpt-5.5").unwrap();
        assert!(exact < fuzzy);
        // Consecutive matches rank better than spread-out ones.
        let consecutive = fuzzy_match("gpt", "gpt-5.5").unwrap();
        let spread = fuzzy_match("g55", "gpt-5.5").unwrap();
        assert!(consecutive < spread);
    }

    #[test]
    fn model_search_uses_fuzzy_provider_text() {
        let mut app = App::new();
        app.providers = vec![provider("openai-codex")];
        app.open_model_selector();
        // "codex 55" matches via provider + swapped digits, not just the id.
        app.input = "codex 55".to_string();
        app.reset_model_choice();
        let ids: Vec<&str> = app
            .filtered_models()
            .iter()
            .map(|model| model.id.as_str())
            .collect();
        assert!(
            ids.contains(&"gpt-5.5"),
            "fuzzy provider search, got {ids:?}"
        );
    }

    #[test]
    fn undo_restores_previous_edits_and_cursor() {
        let mut app = App::new();
        app.insert_at_cursor("hello ");
        app.insert_at_cursor("world");
        app.undo();
        assert_eq!(app.input, "hello ");
        app.undo();
        assert_eq!(app.input, "");

        // Undo also restores the cursor position.
        app.input = "abc".to_string();
        app.cursor = 1;
        app.delete_forward_at_cursor();
        assert_eq!(app.input, "ac");
        app.undo();
        assert_eq!(app.input, "abc");
        assert_eq!(app.cursor, 1);
    }

    #[test]
    fn slash_commands_have_descriptions() {
        use super::slash_description;
        assert!(slash_description("/model").contains("model"));
        assert!(slash_description("/todos").contains("todo"));
        assert!(slash_description("/clear").contains("clear"));
        assert!(slash_description("/todo").contains("TODO.md"));
        assert!(slash_description("/memory").contains("MEMORY.md"));
        assert_eq!(slash_description("/unknown"), "");
    }

    #[test]
    fn model_argument_completion_lists_fuzzy_models() {
        let mut app = App::new();
        app.providers = vec![provider("openai-codex")];
        app.refresh_model_choices();
        app.input = "/model 5.4".to_string();
        app.refresh_slash_suggestions();
        assert!(app
            .slash_suggestions
            .iter()
            .any(|suggestion| suggestion == "/model gpt-5.4"));
        // Descriptions resolve to the model's provider (pi-style).
        let desc = app.slash_row_description("/model gpt-5.4");
        assert_eq!(desc, "openai-codex");
    }

    #[test]
    fn enter_completes_and_applies_model_argument() {
        let mut app = App::new();
        let agent = rx4::agent::Agent::new();
        let agent = Arc::new(Mutex::new(agent));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        app.providers = vec![provider("openai-codex")];
        app.refresh_model_choices();
        // Type "/model 5.4" → suggestions appear → Enter completes + applies.
        app.input = "/model 5.4".to_string();
        app.refresh_slash_suggestions();
        assert!(!app.slash_suggestions.is_empty());
        app.choose_slash_command();
        assert_eq!(app.input, "/model gpt-5.4 ");
        let text = app.input.trim().to_string();
        handle_slash_command(&mut app, &text, &agent, &tx);
        assert_eq!(app.model, "gpt-5.4");
    }

    #[test]
    fn tool_approval_footer_is_quiet_unless_asking() {
        use crepuscularity_tui::ratatui::backend::TestBackend;
        use crepuscularity_tui::ratatui::Terminal;

        fn status(app: &mut App, width: u16) -> String {
            let mut template = load_template(None).unwrap();
            app.prepare_frame(&mut template, width, 20);
            let mut terminal = Terminal::new(TestBackend::new(width, 20)).unwrap();
            terminal
                .draw(|frame| template.draw(frame, frame.area()).unwrap())
                .unwrap();
            terminal
                .backend()
                .buffer()
                .content()
                .chunks(usize::from(width))
                .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
                .find(|row| row.contains("0%/128k"))
                .expect("context indicator in footer")
        }

        let mut app = App::new();
        app.model = "openai/gpt-6.1-sol".into();
        let agent = Arc::new(Mutex::new(rx4::agent::Agent::new()));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (approver, _approval_rx) = crate::channel_approver::ChannelApprover::pair();
        let mode = approver.mode();
        app.approval_mode = Some(mode.clone());

        mode.set_bypass(true);
        let automatic = status(&mut app, 200);
        assert!(!automatic.contains("ask"));
        assert!(!automatic.contains("BYPASS"));
        assert!(!automatic.contains("auto-approved"));

        let message_count = app.messages.len();
        handle_slash_command(&mut app, "/approvals ask", &agent, &tx);
        assert!(!mode.is_bypass());
        assert_eq!(app.messages.len(), message_count);
        for width in [200, 40] {
            let asking = status(&mut app, width);
            assert!(asking.find("0%/128k").unwrap() < asking.find("ask").unwrap());
            assert!(!asking.contains("approvals: ask"));
        }

        handle_slash_command(&mut app, "/approvals bogus", &agent, &tx);
        assert!(!mode.is_bypass());

        let message_count = app.messages.len();
        handle_slash_command(&mut app, "/approvals bypass", &agent, &tx);
        assert!(mode.is_bypass());
        assert_eq!(app.messages.len(), message_count);
        assert_eq!(status(&mut app, 200), automatic);
    }

    #[test]
    fn concurrent_approvals_are_prompted_one_at_a_time() {
        let mut app = App::new();
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        app.approval_rx = Some(rx);
        let mut answers = Vec::new();
        for command in ["first", "second"] {
            let (respond, answer) = std::sync::mpsc::sync_channel(1);
            tx.send(crate::channel_approver::PendingApproval {
                tool_name: "bash".into(),
                arguments: format!("{{\"command\":\"echo {command}\"}}"),
                respond,
            })
            .unwrap();
            answers.push(answer);
        }

        app.poll_pending_approvals();
        assert!(app.permission_tool.contains("first"));
        app.poll_pending_approvals();
        assert!(app.permission_tool.contains("first"), "second must wait");
        app.resolve_permission(true);
        assert_eq!(answers[0].try_recv(), Ok(rx4::permissions::Decision::Allow));

        app.poll_pending_approvals();
        assert!(app.permission_tool.contains("second"));
        app.resolve_permission(false);
        assert_eq!(answers[1].try_recv(), Ok(rx4::permissions::Decision::Deny));
    }

    #[test]
    fn commands_alias_lists_and_describes_commands() {
        let mut app = App::new();
        let agent = rx4::agent::Agent::new();
        let agent = Arc::new(Mutex::new(agent));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        handle_slash_command(&mut app, "/commands", &agent, &tx);
        assert!(app
            .messages
            .iter()
            .any(|message| message.content.contains("Commands\n")));

        app.messages.clear();
        handle_slash_command(&mut app, "/commands model", &agent, &tx);
        let last = app.messages.last().expect("usage message");
        assert!(last.content.contains("/model"));
        assert!(last.content.contains("pick or set the model"));
    }

    #[test]
    fn mcp_and_search_slash_commands_report_feature_gates() {
        let mut app = App::new();
        let agent = Arc::new(Mutex::new(rx4::agent::Agent::new()));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        handle_slash_command(&mut app, "/mcp", &agent, &tx);
        let mcp = app.messages.last().expect("mcp message").content.clone();
        handle_slash_command(&mut app, "/search", &agent, &tx);
        let search = app.messages.last().expect("search message").content.clone();
        if cfg!(feature = "mcp") {
            assert!(mcp.contains("MCP") || mcp.contains("Config:"));
        } else {
            assert!(mcp.contains("--features mcp"));
        }
        if cfg!(feature = "search") {
            assert!(search.contains("web_search"));
        } else {
            assert!(search.contains("--features search"));
        }
    }

    #[test]
    fn todo_and_memory_slash_commands_use_workspace_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("MEMORY.md"), "Prefers pasta.").unwrap();
        let mut agent = rx4::agent::Agent::new();
        agent.set_workspace_root(dir.path().to_path_buf());
        let agent = Arc::new(Mutex::new(agent));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new();
        handle_slash_command(&mut app, "/todo ship memory", &agent, &tx);
        assert!(app
            .messages
            .last()
            .expect("todo add")
            .content
            .contains("ship memory"));
        handle_slash_command(&mut app, "/todo", &agent, &tx);
        assert!(app
            .messages
            .last()
            .expect("todo list")
            .content
            .contains("ship memory"));
        handle_slash_command(&mut app, "/memory pasta", &agent, &tx);
        assert!(app
            .messages
            .last()
            .expect("memory search")
            .content
            .contains("pasta"));
    }

    #[test]
    fn file_search_debounces_until_deadline() {
        let mut app = App::new();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        app.input = "read @src/ma".to_string();
        app.refresh_file_suggestions();
        assert!(app.pending_file_query.is_some());
        assert!(app.file_search_deadline.is_some());
        // Not yet due → nothing spawns and the query stays pending.
        app.maybe_run_file_search(tx.clone());
        assert!(app.pending_file_query.is_some());
        // Same query → not re-armed.
        app.refresh_file_suggestions();
        assert!(app.pending_file_query.is_some());
        // Dropping the mention cancels the pending search.
        app.input = "read".to_string();
        app.refresh_file_suggestions();
        assert!(app.pending_file_query.is_none());
        assert!(app.file_search_deadline.is_none());
    }

    #[test]
    fn live_choices_merge_into_catalog() {
        let mut app = App::new();
        app.providers = vec![provider("zai-coding-plan")];
        app.refresh_model_choices();
        let catalog_len = app.model_choices.len();
        assert!(catalog_len > 0);

        // models.dev enrichment: metadata for an id the provider already
        // lists, without changing membership.
        let mut enriched = host_model_info("zai-coding-plan", "glm-5.1");
        enriched.context_window = 1_000_000;
        app.handle_event(AppEvent::ModelChoices {
            provider: "zai-coding-plan".to_string(),
            models: vec![enriched],
            authoritative: false,
        });

        assert_eq!(
            app.model_choices.len(),
            catalog_len,
            "enrichment never adds picker entries"
        );
        assert_eq!(
            app.model_context_windows.get("glm-5.1"),
            Some(&1_000_000),
            "the provider's window wins over the family heuristic"
        );
        assert_eq!(
            app.model_registry
                .get("glm-5.1")
                .map(|info| info.context_window),
            Some(1_000_000)
        );
    }

    #[test]
    fn provider_listing_refreshes_choices_without_changing_selected_model() {
        let mut app = App::new();
        app.providers = vec![provider("openai-codex")];
        app.refresh_model_choices();
        // The persisted model is in the offline catalog but not in the
        // account's own listing.
        let current = "gpt-5.6-luna".to_string();
        assert!(app
            .model_choices
            .iter()
            .any(|choice| choice.id == current && choice.provider == "openai-codex"));
        app.set_model(current.clone());
        app.model_provider = Some("openai-codex".to_string());

        app.handle_event(AppEvent::ModelChoices {
            provider: "openai-codex".to_string(),
            models: vec![
                host_model_info("openai-codex", "gpt-5.4"),
                host_model_info("openai-codex", "gpt-5.5"),
            ],
            authoritative: true,
        });

        assert!(
            !app.model_choices.iter().any(|choice| choice.id == current),
            "the account's own list replaces the offline catalog"
        );
        assert_eq!(app.model, current, "discovery preserves the explicit model");
        assert_eq!(app.model_provider.as_deref(), Some("openai-codex"));
        assert!(
            app.messages.last().is_some_and(|message| {
                message.content.contains(&current)
                    && message.content.contains("keeping your selected model")
            }),
            "{:?}",
            app.messages.last().map(|message| message.content.clone())
        );
    }

    #[test]
    fn catalog_enrichment_preserves_provider_limits_and_capabilities() {
        let mut app = App::new();
        app.providers = vec![provider("openai-codex")];
        let mut account = host_model_info("openai-codex", "custom-private-model");
        account.context_window = 64_000;
        account.max_output_tokens = 4_000;
        account.supports_vision = true;
        account.supports_reasoning_effort = true;
        app.handle_event(AppEvent::ModelChoices {
            provider: "openai-codex".to_string(),
            models: vec![account.clone()],
            authoritative: true,
        });
        let mut public = host_model_info("openai-codex", "custom-private-model");
        public.context_window = 1_000_000;
        public.max_output_tokens = 128_000;
        app.handle_event(AppEvent::ModelChoices {
            provider: "openai-codex".to_string(),
            models: vec![public],
            authoritative: false,
        });
        assert_eq!(
            app.model_registry.get("custom-private-model"),
            Some(&account),
            "public catalog must not widen account limits or erase capabilities"
        );
    }

    #[test]
    fn searching_snaps_the_selection_to_the_top_match() {
        let mut app = App::new();
        app.providers = vec![provider("openai-codex")];
        app.refresh_model_choices();
        app.set_model("gpt-5.6-luna".to_string());
        app.model_provider = Some("openai-codex".to_string());

        // The account publishes a newer series; the model in use is not part
        // of it, so an exact match ranks above the current model's fuzzy hit.
        app.handle_event(AppEvent::ModelChoices {
            provider: "openai-codex".to_string(),
            models: vec![
                host_model_info("openai-codex", "gpt-5.5"),
                host_model_info("openai-codex", "gpt-5.6-luna"),
                host_model_info("openai-codex", "gpt-5.6-sol"),
                host_model_info("openai-codex", "gpt-5.6-terra"),
                host_model_info("openai-codex", "gpt-6-astra"),
                host_model_info("openai-codex", "gpt-6-luna"),
                host_model_info("openai-codex", "gpt-6-sol"),
            ],
            authoritative: true,
        });

        app.selecting_model = true;
        app.reset_model_choice();
        assert_eq!(
            app.model_choice,
            app.filtered_models()
                .iter()
                .position(|choice| choice.id == "gpt-5.6-luna"),
            "with no query the selection stays on the model in use"
        );

        // Typing must surface the exact match: the picker's viewport only
        // renders rows around the selection, so a selection parked on the
        // current model's fuzzy rank hides the row the user asked for.
        app.input = "gpt-6-luna".to_string();
        app.reset_model_choice();
        assert_eq!(app.model_choice, Some(0));
        let top = app.filtered_models()[0];
        assert_eq!(top.provider, "openai-codex");
        assert_eq!(top.id, "gpt-6-luna");
    }

    #[test]
    fn qualified_model_ids_pick_the_named_provider() {
        let mut app = App::new();
        app.providers = vec![provider("opencode-go"), provider("zai-coding-plan")];
        app.refresh_model_choices();
        app.handle_event(AppEvent::ModelChoices {
            provider: "zai-coding-plan".to_string(),
            models: vec![
                host_model_info("opencode-go", "glm-5.3-flash"),
                host_model_info("zai-coding-plan", "glm-5.3-flash"),
            ],
            authoritative: true,
        });

        app.select_model("zai-coding-plan/glm-5.3-flash");

        assert_eq!(app.model, "glm-5.3-flash");
        assert_eq!(app.providers[app.provider_choice].id, "zai-coding-plan");
    }

    #[test]
    fn model_selector_reports_a_pending_refresh() {
        use crepuscularity_tui::ratatui::backend::TestBackend;
        use crepuscularity_tui::ratatui::Terminal;

        let mut app = App::new();
        app.providers = vec![provider("zai-coding-plan")];
        app.open_model_selector();
        app.input = "no-such-model".to_string();
        app.models_refreshing_until = Some(Instant::now() + MODELS_REFRESH_HINT);

        let mut template = load_template(None).unwrap();
        app.update_template(&mut template);
        let mut terminal = Terminal::new(TestBackend::new(90, 14)).unwrap();
        terminal
            .draw(|frame| template.draw(frame, frame.area()).unwrap())
            .unwrap();
        let buffer = terminal.backend().buffer();
        let width = buffer.area.width as usize;
        let rows: Vec<String> = buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect();
        assert!(
            rows.iter().any(|row| row.contains("no models match")),
            "{rows:?}"
        );
        assert!(
            rows.iter()
                .any(|row| row.contains("refreshing provider models…")),
            "{rows:?}"
        );
    }

    #[test]
    fn todo_events_fill_the_status_block() {
        use crepuscularity_tui::ratatui::backend::TestBackend;
        use crepuscularity_tui::ratatui::Terminal;
        use rx4::TodoItem;

        let mut app = App::new();
        app.handle_rx4_event(rx4::agent::Event::TodoUpdated {
            todos: TodoState {
                items: vec![
                    TodoItem {
                        id: "one".to_string(),
                        content: "read the catalog".to_string(),
                        status: TodoStatus::Completed,
                        creation_confidence: 80,
                        completion_confidence: Some(85),
                        verification_attempts: 0,
                    },
                    TodoItem {
                        id: "two".to_string(),
                        content: "wire the live refresh".to_string(),
                        status: TodoStatus::InProgress,
                        creation_confidence: 70,
                        completion_confidence: None,
                        verification_attempts: 0,
                    },
                ],
            },
        });
        assert_eq!(app.todos.items.len(), 2);

        let mut template = load_template(None).unwrap();
        app.update_template(&mut template);
        let mut terminal = Terminal::new(TestBackend::new(90, 14)).unwrap();
        terminal
            .draw(|frame| template.draw(frame, frame.area()).unwrap())
            .unwrap();
        let buffer = terminal.backend().buffer();
        let width = buffer.area.width as usize;
        let rows: Vec<String> = buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect();
        assert!(
            rows.iter().any(|row| row.contains("todos · 1/2 done")),
            "{rows:?}"
        );
        assert!(
            rows.iter().any(|row| row.contains("✔ read the catalog")),
            "{rows:?}"
        );
        assert!(
            rows.iter()
                .any(|row| row.contains("▸ wire the live refresh")),
            "{rows:?}"
        );
    }

    #[test]
    #[cfg(feature = "pi-compat")]
    fn todo_updates_persist_into_the_session() {
        use rx4::TodoItem;

        let dir = tempfile::tempdir().unwrap();
        let mut app = App::new();
        app.session = Some((PiSession::new("/test", "gpt-5.5"), dir.path().to_path_buf()));
        app.handle_rx4_event(rx4::agent::Event::TodoUpdated {
            todos: TodoState {
                items: vec![TodoItem {
                    id: "one".to_string(),
                    content: "read the catalog".to_string(),
                    status: TodoStatus::Completed,
                    creation_confidence: 70,
                    completion_confidence: Some(75),
                    verification_attempts: 0,
                }],
            },
        });

        let session = &app.session.as_ref().unwrap().0;
        assert_eq!(session.todos().items.len(), 1);
        assert_eq!(session.todos().items[0].content, "read the catalog");
    }

    #[test]
    fn todo_report_lists_engine_items() {
        let mut state = TodoState::default();
        assert!(todo_report(&state).contains("No todos"));

        state.items.push(rx4::TodoItem {
            id: "one".to_string(),
            content: "run the tests".to_string(),
            status: TodoStatus::PendingVerification,
            creation_confidence: 40,
            completion_confidence: Some(90),
            verification_attempts: 1,
        });
        let report = todo_report(&state);
        assert!(report.contains("todos · 0/1 done"), "{report}");
        assert!(
            report.contains("? run the tests — needs verification"),
            "{report}"
        );
    }

    #[test]
    fn inline_height_shows_idle_header_without_hiding_prompt() {
        let mut app = App::new();
        app.show_header = true;
        let mut template = load_template(None).unwrap();
        for (available, visible) in [(24, true), (2, false)] {
            let height = app.inline_height(80, available);
            assert_eq!(height, available.min(3));
            app.prepare_frame(&mut template, 80, height);
            assert_eq!(template.context().get_bool("show_header"), visible);
        }
    }

    #[tokio::test]
    async fn inline_height_keeps_pending_subagent_visible_while_idle() {
        use crepuscularity_tui::ratatui::{backend::TestBackend, Terminal};
        use parking_lot::Mutex as ParkingMutex;
        use rx4::subagent::SubagentManager;

        let mut app = App::new();
        let mut manager = SubagentManager::new().with_provider(provider("test").client);
        let workspace = tempfile::tempdir().unwrap();
        manager
            .spawn_background(
                rx4::subagent::SubagentConfig {
                    name: "worker".into(),
                    ..Default::default()
                },
                "work",
                workspace.path(),
            )
            .unwrap();
        app.subagent_manager = Some(Arc::new(ParkingMutex::new(manager)));
        let height = app.inline_height(80, 24);
        assert_eq!(height, 3);
        let mut template = load_template(None).unwrap();
        app.prepare_frame(&mut template, 80, height);
        let mut terminal = Terminal::new(TestBackend::new(80, height)).unwrap();
        terminal
            .draw(|frame| template.draw(frame, frame.area()).unwrap())
            .unwrap();
        assert_eq!(
            terminal.backend().buffer().cell((0, 2)).unwrap().symbol(),
            "↳"
        );
    }

    #[test]
    fn inline_height_tracks_empty_live_and_completed_content_across_resize() {
        use crepuscularity_tui::ratatui::{backend::TestBackend, Terminal};
        let mut app = App::new();
        for (width, height) in [(120, 24), (40, 8), (80, 30)] {
            assert_eq!(app.inline_height(width, height), 2);
            let mut template = load_template(None).unwrap();
            app.prepare_frame(&mut template, width, 2);
            let mut terminal = Terminal::new(TestBackend::new(width, 2)).unwrap();
            terminal
                .draw(|frame| template.draw(frame, frame.area()).unwrap())
                .unwrap();
            assert_eq!(
                terminal.backend().buffer().cell((0, 0)).unwrap().symbol(),
                ">"
            );
        }
        app.messages.push(ChatMessage {
            role: "assistant".into(),
            content: "streamed line\n".repeat(20),
            is_tool: false,
            tool_name: String::new(),
            tool_call_id: String::new(),
            is_streaming: true,
        });
        assert_eq!(app.inline_height(80, 24), 12);
        assert_eq!(app.inline_height(40, 8), 8);
        app.messages[0].is_streaming = false;
        assert!(!app.take_scrollback(80).is_empty());
        assert_eq!(app.inline_height(80, 24), 2);
    }

    #[test]
    fn embedded_template_keeps_status_rows_adjacent_and_flush() {
        use crepuscularity_tui::ratatui::backend::TestBackend;
        use crepuscularity_tui::ratatui::Terminal;

        let mut template = load_template(None).unwrap();
        App::new().update_template(&mut template);
        let mut terminal = Terminal::new(TestBackend::new(200, 9)).unwrap();
        terminal
            .draw(|frame| template.draw(frame, frame.area()).unwrap())
            .unwrap();
        let buffer = terminal.backend().buffer();
        let width = buffer.area.width as usize;
        let rows = buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>();
        let cost_row = rows.iter().position(|row| row.contains("$0.000")).unwrap();
        let model_row = rows
            .iter()
            .position(|row| row.contains("no-model · high"))
            .unwrap();
        assert_eq!(cost_row + 1, model_row);
        assert!(rows[cost_row].starts_with("main est. $"));
    }
}
