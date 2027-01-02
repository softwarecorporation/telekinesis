use std::path::PathBuf;
use std::sync::Arc;

use parking_lot::Mutex as ParkingMutex;
use rx4::agent::Agent;
use rx4::mode::{self, Scope};
use rx4::provider::Provider;
use rx4::subagent::SubagentManager;
use rx4::ModelRegistry;

use crate::harness::{apply_prewalk_model, install_host_hooks, session_prewalk};
use crate::models::host_model_info;
use crate::product_policy;
use crate::tools::{self, McpToolSpec};

const MAX_HISTORY: usize = 100;

pub(crate) fn progress_surface(
    event: &rx4::agent::Event,
) -> Option<crate::host_events::HostSurface> {
    use rx4::agent::{Event, RecoveryKind};
    // Only the nudge and final GuardrailStop need transcript rows.
    match event {
        Event::RetryReason { layer, .. } if layer == "tool" => None,
        Event::Recovery {
            action: RecoveryKind::Retry | RecoveryKind::Halt,
            ..
        } => None,
        _ => crate::host_events::surface_from_event(event),
    }
}

pub(crate) fn stop_message(tool: &str, reason: &str) -> String {
    if reason.starts_with("stuck tool repeated") {
        format!("Stopped: {tool} kept repeating the same call.")
    } else {
        format!("Stopped on {tool}: {reason}")
    }
}

pub fn config_home() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".telekinesis"))
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Prefs {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub scope: Option<String>,
    /// Provider that owns `model`. Without it a restart cannot tell which
    /// configured provider a bare model id belongs to.
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub plugins: crate::model_mode::Plugins,
}

pub fn history_path() -> Option<PathBuf> {
    config_home().map(|home| home.join("input_history.json"))
}

pub fn prefs_path() -> Option<PathBuf> {
    config_home().map(|home| home.join("prefs.json"))
}

pub fn load_history() -> Vec<String> {
    let Some(path) = history_path() else {
        return Vec::new();
    };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|contents| serde_json::from_str(&contents).ok())
        .unwrap_or_default()
}

pub fn save_history(history: &[String]) {
    let Some(path) = history_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let trimmed: Vec<&String> = history.iter().take(MAX_HISTORY).collect();
    let _ = std::fs::write(path, serde_json::to_string(&trimmed).unwrap_or_default());
}

pub fn load_prefs() -> Prefs {
    let Some(path) = prefs_path() else {
        return Prefs::default();
    };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|contents| serde_json::from_str(&contents).ok())
        .unwrap_or_default()
}

pub fn save_prefs(prefs: &Prefs) {
    let Some(path) = prefs_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(
        path,
        serde_json::to_string_pretty(prefs).unwrap_or_default(),
    );
}

pub fn parse_host_scope(name: &str) -> Result<Scope, String> {
    let Some(scope) = Scope::parse_scope(name) else {
        return Err(scope_usage());
    };
    if scope == Scope::ComputerUse && !cfg!(feature = "computer-use") {
        return Err(
            "computer_use scope requires a rebuild with --features full (or computer-use)"
                .to_string(),
        );
    }
    Ok(scope)
}

pub fn scope_usage() -> String {
    if cfg!(feature = "computer-use") {
        "Usage: /scope <coding|research|plan|ask|computer_use>".to_string()
    } else {
        "Usage: /scope <coding|research|plan|ask>".to_string()
    }
}

pub fn cycle_scopes() -> &'static [&'static str] {
    if cfg!(feature = "computer-use") {
        &["coding", "research", "plan", "ask", "computer_use"]
    } else {
        &["coding", "research", "plan", "ask"]
    }
}

pub fn apply_scope(agent: &mut Agent, scope: Scope) {
    agent.scope = scope;
    let profile = mode::profile(scope);
    agent.policy.apply_scope(&profile.policy);
    agent.set_policy(agent.policy.clone());
    let mut base =
        crate::memory::inject_pager(include_str!("../SYSTEM_PROMPT.md"), &agent.workspace_root);
    if scope == Scope::Coding && std::thread::available_parallelism().is_ok_and(|n| n.get() == 1) {
        base.push_str(
            "\n\nOnly one CPU is available. When choosing test commands, prefer serial execution \
             (for example, Jest --runInBand). Keep user and project commands unchanged.",
        );
    }
    agent.set_system_prompt(mode::compose_prompt(Some(&base), &profile));
    let prewalk = session_prewalk(&agent.model);
    apply_prewalk_model(agent, &prewalk.lock());
    install_host_hooks(agent, scope, prewalk);
    product_policy::apply_os_sandbox(agent);
}

pub fn host_tool_allowed(scope: Scope, tool_name: &str) -> bool {
    let profile = mode::profile(scope);
    if mode::tool_allowed(&profile, tool_name) {
        return true;
    }
    tool_name.starts_with("mcp__") && matches!(scope, Scope::Coding | Scope::Research)
}

pub(crate) fn build_agent(
    provider: Option<Arc<dyn Provider>>,
    model: &str,
    effort: &str,
    workspace: PathBuf,
    model_registry: ModelRegistry,
    mcp: &[McpToolSpec],
) -> (Agent, Arc<ParkingMutex<SubagentManager>>) {
    let (mut agent, manager) =
        build_session(provider, model, effort, workspace, model_registry, mcp);
    load_skills(&mut agent);
    (agent, manager)
}

pub(crate) fn build_session(
    provider: Option<Arc<dyn Provider>>,
    model: &str,
    effort: &str,
    workspace: PathBuf,
    model_registry: ModelRegistry,
    mcp: &[McpToolSpec],
) -> (Agent, Arc<ParkingMutex<SubagentManager>>) {
    let mut agent = Agent::new();
    let mut model_registry = model_registry;
    if let Some(provider) = &provider {
        model_registry.register(host_model_info(provider.id(), model));
    }
    agent.set_model_registry(model_registry);
    let mut subagent = SubagentManager::new().with_model(model.to_string());
    if let Some(provider) = &provider {
        subagent = subagent.with_provider(provider.clone());
    }
    let subagent_manager = Arc::new(ParkingMutex::new(subagent));
    let tools = tools::build_tool_registry(&subagent_manager, mcp);
    agent.set_tools(tools);
    let feedback = std::env::var_os("TK_FEEDBACK").as_deref() != Some(std::ffi::OsStr::new("0"));
    agent.set_feedback_enabled(feedback);
    agent.set_read_tracking_enabled(feedback);
    // rx4 nudges on the second identical call and halts after three repeats.
    // rx4 counts failures by tool across successful calls and different arguments.
    // Leave those cumulative warnings and stops off.
    agent.set_guardrails(rx4::guardrails::GuardrailConfig {
        warnings_enabled: false,
        same_tool_failure_halt_after: 3,
        ..Default::default()
    });
    agent.fold_tool_results = true;
    agent.set_progressive_mcp(cfg!(feature = "mcp"));
    subagent_manager.lock().set_tools(agent.tools.clone());
    agent.set_workspace_root(workspace);
    agent.load_project_context();
    // Engine-owned todo state: the model's task list is the engine's, not the
    // legacy per-workspace side store, so `/todo` and the status block show it
    // and a completion has to survive the confidence gate.
    agent.set_todo_config(rx4::TodoConfig::default());
    agent.set_model(model);
    agent.set_reasoning_effort(Some(effort.to_string()));
    if let Some(provider) = provider {
        agent.set_provider(provider);
    }
    agent.set_policy(product_policy::tele_coding_policy());
    apply_scope(&mut agent, Scope::Coding);
    isolate_agent(&mut agent);
    (agent, subagent_manager)
}

pub(crate) fn load_skills(agent: &mut Agent) {
    let _ = &agent;
    #[cfg(feature = "skills")]
    if agent.skill_engine.is_some() {
        return;
    }
    #[cfg(feature = "skills")]
    if let Some(home) = dirs::home_dir() {
        let mut engine = rx4::SkillEngine::new(home.join(".agents").join("skills"));
        engine.add_extra_dir(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../skills"));
        engine.add_extra_dir(agent.workspace_root.join(".telekinesis").join("skills"));
        if engine.load().is_ok() {
            let mut reg = rx4::SkillRegistry::new();
            for skill in engine.list() {
                reg.register(skill.clone());
            }
            agent.set_skill_registry(reg);
            agent.set_skill_engine(engine);
        }
    }
}

/// Default ON: empty conversation + private memory for this TUI process.
pub fn isolate_agent(agent: &mut Agent) {
    agent.messages.write().clear();
    #[cfg(feature = "graph-memory")]
    {
        agent.set_graph_memory(rx4::GraphMemory::new());
        agent.enable_auto_dream(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefs_and_mcp_require_a_home_dir() {
        assert_eq!(
            config_home().is_some(),
            dirs::home_dir().is_some(),
            "config paths must not fall back to ./.telekinesis"
        );
        assert!(prefs_path().is_none() || prefs_path().is_some_and(|path| path.is_absolute()));
        assert!(history_path().is_none() || history_path().is_some_and(|path| path.is_absolute()));
        if dirs::home_dir().is_none() {
            assert!(prefs_path().is_none());
            assert!(history_path().is_none());
        }
    }

    #[test]
    fn scope_changes_keep_the_host_authorizer() {
        let (approver, _pending) = crate::channel_approver::ChannelApprover::pair();
        let mut agent = Agent::new();
        agent.set_authorizer(approver.authorizer());
        apply_scope(&mut agent, Scope::Research);
        apply_scope(&mut agent, Scope::Coding);
        assert!(agent.authorizer.is_some());
    }

    #[test]
    fn serial_test_guidance_is_limited_to_single_cpu_coding_sessions() {
        let mut agent = Agent::new();
        let single_cpu = std::thread::available_parallelism().is_ok_and(|n| n.get() == 1);
        for scope in [Scope::Coding, Scope::Research, Scope::Coding] {
            apply_scope(&mut agent, scope);
            let prompt = agent.system_prompt.as_deref().unwrap();
            assert_eq!(
                prompt.matches("--runInBand").count(),
                usize::from(single_cpu && scope == Scope::Coding)
            );
        }
    }

    #[test]
    fn isolate_agent_leaves_fresh_agent_empty() {
        let mut agent = Agent::new();
        isolate_agent(&mut agent);
        assert!(agent.messages.read().is_empty());
    }

    #[test]
    fn computer_use_scope_is_feature_gated() {
        assert!(parse_host_scope("coding").is_ok());
        let parsed = parse_host_scope("computer_use");
        if cfg!(feature = "computer-use") {
            assert_eq!(parsed.unwrap(), Scope::ComputerUse);
        } else {
            assert!(parsed.unwrap_err().contains("--features full"));
        }
    }

    #[test]
    fn coding_allows_mcp_prefix() {
        assert!(host_tool_allowed(Scope::Coding, "bash"));
        assert!(host_tool_allowed(Scope::Coding, "mcp__fs__read_file"));
        assert!(!host_tool_allowed(Scope::Plan, "mcp__fs__read_file"));
        assert!(!host_tool_allowed(Scope::Ask, "bash"));
    }

    #[test]
    fn separate_read_failures_do_not_trigger_a_loop_warning() {
        use rx4::guardrails::{GuardrailDecision, ToolGuardrails};

        let dir = tempfile::tempdir().unwrap();
        let (agent, _) = build_session(
            None,
            "test-model",
            "high",
            dir.path().to_path_buf(),
            ModelRegistry::new(),
            &[],
        );
        let mut rails = ToolGuardrails::new(agent.guardrails.unwrap());
        for (path, failed) in [("missing", true), ("present", false), ("other", true)] {
            let args = serde_json::json!({"path": path}).to_string();
            assert_eq!(
                rails.observe("read", &args, failed),
                GuardrailDecision::Proceed
            );
        }
    }

    #[test]
    fn build_agent_injects_memory_one_pager() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("MEMORY.md"), "Prefers short plans.").unwrap();
        let (agent, _) = build_agent(
            None,
            "test-model",
            "high",
            dir.path().to_path_buf(),
            ModelRegistry::new(),
            &[],
        );
        let prompt = agent.system_prompt.as_deref().unwrap_or("");
        assert!(prompt.contains("<memory_one_pager>"));
        assert!(prompt.contains("Prefers short plans."));
        assert!(prompt.contains("Generated at"));
    }
}
