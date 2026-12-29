use std::io::IsTerminal;
use std::path::PathBuf;

#[cfg(feature = "acp")]
use crate::acp::{parse_acp_args, run_acp, AcpArgs};
use crate::exec::{parse_effort_level, run_exec, ExecArgs};
use crate::providers::run_login;
use crate::tui::run_tui;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Login {
        provider: Option<String>,
    },
    Help,
    Version,
    Exec(ExecArgs),
    Auto(ExecArgs),
    #[cfg(feature = "acp")]
    Acp(AcpArgs),
    #[cfg(feature = "acp")]
    AcpClient {
        prompt: String,
        program: String,
        args: Vec<String>,
    },
    Tui {
        continue_session: bool,
        approval_bypass: Option<bool>,
    },
    Headless(ExecArgs),
}

pub fn is_continue_arg(arg: &str) -> bool {
    arg == "-c" || arg == "--continue"
}

pub fn parse_exec_args(args: &[String]) -> Result<ExecArgs, String> {
    parse_run_args(args, false)
}

pub fn parse_implicit_args(args: &[String]) -> Result<ExecArgs, String> {
    parse_run_args(args, true)
}

fn parse_run_args(args: &[String], join_prompt: bool) -> Result<ExecArgs, String> {
    let mut parsed = ExecArgs::default();
    let mut prompt_words = Vec::new();
    let mut stdin_requested = false;
    let mut parse_flags = true;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        match arg {
            _ if !parse_flags => prompt_words.push(arg),
            "--" => parse_flags = false,
            "--help" | "-h" => parsed.help = true,
            "--json" => parsed.json = true,
            "--no-yolo" => parsed.no_yolo = true,
            "--mcp" => parsed.mcp = true,
            "--effort" | "--thinking" => {
                let flag = arg;
                index += 1;
                let level = args
                    .get(index)
                    .ok_or_else(|| format!("{flag} requires a level"))?;
                parsed.effort = Some(parse_effort_level(level)?);
            }
            "--model" => {
                index += 1;
                let model = args
                    .get(index)
                    .ok_or_else(|| "--model requires a name".to_string())?;
                if model.is_empty() {
                    return Err("--model requires a name".to_string());
                }
                parsed.model = Some(model.clone());
            }
            "--provider" => {
                index += 1;
                let provider = args
                    .get(index)
                    .ok_or_else(|| "--provider requires a name".to_string())?;
                if provider.is_empty() {
                    return Err("--provider requires a name".to_string());
                }
                parsed.provider = Some(provider.clone());
            }
            "--cwd" => {
                index += 1;
                let dir = args
                    .get(index)
                    .ok_or_else(|| "--cwd requires a directory".to_string())?;
                parsed.cwd = Some(PathBuf::from(dir));
            }
            "--prewalk" => parsed.prewalk = true,
            "--smol-model" => {
                index += 1;
                let model = args
                    .get(index)
                    .ok_or_else(|| "--smol-model requires a name".to_string())?;
                if model.is_empty() {
                    return Err("--smol-model requires a name".to_string());
                }
                parsed.smol_model = Some(model.clone());
            }
            "--investigate-model" => {
                index += 1;
                let model = args
                    .get(index)
                    .ok_or_else(|| "--investigate-model requires a name".to_string())?;
                if model.is_empty() {
                    return Err("--investigate-model requires a name".to_string());
                }
                parsed.investigate_model = Some(model.clone());
            }
            "-" => stdin_requested = true,
            _ if is_continue_arg(arg) => {
                return Err("Use tk -c in a terminal without a prompt to resume a session".into());
            }
            _ if arg.starts_with("--") => return Err(format!("Unknown option: {arg}")),
            _ => prompt_words.push(arg),
        }
        if !join_prompt && prompt_words.len() > 1 {
            return Err(format!("Unexpected extra argument: {arg}"));
        }
        index += 1;
    }
    if !prompt_words.is_empty() {
        if stdin_requested {
            return Err(
                "Use - alone for stdin, or -- before a prompt containing a literal -".into(),
            );
        }
        parsed.prompt = Some(prompt_words.join(" "));
    }
    Ok(parsed)
}

pub fn parse_command(args: &[String], interactive: bool) -> Result<Command, String> {
    let rest = if args.len() > 1 { &args[1..] } else { &[] };
    match rest.first().map(String::as_str) {
        Some("login") => Ok(Command::Login {
            provider: rest.get(1).cloned(),
        }),
        Some("exec") => Ok(Command::Exec(parse_exec_args(&rest[1..])?)),
        #[cfg(feature = "acp")]
        Some("acp-client") => match &rest[1..] {
            [help] if matches!(help.as_str(), "-h" | "--help") => Ok(Command::Help),
            [prompt, sep, program, args @ ..]
                if sep == "--" && !prompt.trim().is_empty() && !program.is_empty() =>
            {
                Ok(Command::AcpClient {
                    prompt: prompt.clone(),
                    program: program.clone(),
                    args: args.to_vec(),
                })
            }
            _ => Err("Usage: tk acp-client <prompt> -- <program> [args...]".into()),
        },
        #[cfg(feature = "acp")]
        Some("acp") => Ok(Command::Acp(parse_acp_args(&rest[1..])?)),
        #[cfg(not(feature = "acp"))]
        Some("acp" | "acp-client") => {
            Err("ACP requires a rebuild with --features acp (on by default)".to_string())
        }
        Some("--help") | Some("-h") => Ok(Command::Help),
        Some("--version" | "-v") => Ok(Command::Version),
        _ if interactive
            && rest.iter().all(|arg| {
                is_continue_arg(arg) || matches!(arg.as_str(), "--yolo" | "--no-yolo")
            }) =>
        {
            let mut approval_bypass = None;
            for arg in rest {
                let bypass = match arg.as_str() {
                    "--yolo" => true,
                    "--no-yolo" => false,
                    _ if is_continue_arg(arg) => continue,
                    _ => return Err(format!("Unknown interactive option: {arg}")),
                };
                if approval_bypass.is_some_and(|previous| previous != bypass) {
                    return Err("--yolo conflicts with --no-yolo".into());
                }
                approval_bypass = Some(bypass);
            }
            Ok(Command::Tui {
                continue_session: rest.iter().any(|arg| is_continue_arg(arg)),
                approval_bypass,
            })
        }
        _ => {
            let exec = parse_implicit_args(rest)?;
            if interactive && exec.prompt.is_some() {
                Ok(Command::Auto(exec))
            } else {
                Ok(Command::Headless(exec))
            }
        }
    }
}

pub fn print_help() {
    println!("telekinesis (tk) — AI coding agent TUI");
    println!();
    println!("USAGE:");
    println!("  tk              Start interactive TUI");
    println!("  tk <prompt...>  Automatically choose interactive or one-shot on a terminal");
    println!("                   Without a terminal, run headlessly; quotes are optional");
    println!("                   Accepts exec flags; use -- before prompts starting with --");
    println!("  tk -c           Continue newest session for this project");
    println!("  tk --yolo       Interactive bypass of Ask prompts (policy/scope still enforced)");
    println!("  tk --no-yolo    Interactive ask mode; overrides TK_TOOL_APPROVAL=bypass");
    println!("  tk exec \"<prompt>\"   Run one turn headlessly, final text on stdout");
    println!("                       (prompt from stdin with `-`; --json, --cwd <dir>, --provider <id>, --model <name>,");
    println!(
        "                       --effort|--thinking <none|low|medium|high|xhigh>, --mcp, --no-yolo,"
    );
    println!("                       --prewalk, --smol-model <name>, --investigate-model <name>)");
    println!("  tk acp           Agent Client Protocol JSON-RPC server on stdin/stdout");
    println!(
        "                       (--cwd <dir>, --provider <id>, --model <name>, --mcp, --no-yolo)"
    );
    println!("  tk acp-client <prompt> -- <program> [args...]  Stream one turn from a trusted ACP agent; deny permission requests");
    println!("  tk --no-yolo    Headless stdin run that denies Ask-class tools");
    println!(
        "  tk login <provider>  OAuth login (openai, claude, grok, gemini, copilot, kimi, openrouter; antigravity not supported yet)"
    );
    println!("  /login [provider]     OAuth login from the TUI");
    println!("  /providers             Search providers and API-key setup");
    println!("  /apikey <provider>     Show one provider's API-key setup");
    println!("  /config               Interactive config menu");
    println!("  /config show          Show runtime configuration and auth status");
    println!("  /sessions /resume <n> List and switch JSONL sessions");
    println!("  /usage                Local request/token totals (not invoices)");
    println!("  tk --help       Show this help");
    println!("  tk --version    Show version");
    println!();
    println!("ENVIRONMENT:");
    println!("  XAI_API_KEY         xAI Grok API key");
    println!("  OPENAI_API_KEY      OpenAI API key");
    println!("  OPENAI_BASE_URL     OpenAI-compatible base URL override");
    println!("  ZAI_API_KEY         Z.ai GLM Coding Plan API key (coding endpoint)");
    println!("  ANTHROPIC_API_KEY   Anthropic API key");
    println!("  GOOGLE_API_KEY      Google Gemini API key (or GEMINI_API_KEY)");
    println!("  OPENCODE_API_KEY    OpenCode Zen / OpenCode Go API key");
    println!("  OPENCODE_GO_API_KEY OpenCode Go API key (preferred for opencode-go)");
    println!("  OPENROUTER_API_KEY  OpenRouter API key");
    println!("  CLINE_API_KEY       Cline-pass API key (or reuse OpenCode auth.json)");
    println!("  TK_PROVIDER         Default exec/TUI provider id (e.g. clinepass)");
    println!(
        "  TK_EFFORT           exec reasoning effort if --effort/--thinking omitted (default low)"
    );
    println!("  TK_TOOL_APPROVAL    ask = TUI y/n prompts; bypass = automatic approval (default)");
    println!("  TK_PLAN_APPROVAL    ask to gate whole-turn plans (default: bypass)");
    println!("  TK_TOOL_PROFILE     minimal, coding, or full tool registry");
    println!("  TK_MAX_TURNS        cap tool-loop iterations (default 50, max 1000)");
    println!("  TK_MAX_DURATION_SECS  optional exec wall-clock cap in seconds (0/unset = off)");
    println!("  TK_OS_SANDBOX       1 = require bwrap/seatbelt (fail-closed bash);");
    println!("                      0 = userspace only; unset = kernel sandbox if present");
    println!("  RX4_PREWALK         1/true to enable investigate-then-apply");
    println!("  RX4_SMOL_MODEL      apply model id after the first write");
    println!("  RX4_INVESTIGATE_MODEL  optional plan/investigate model id");
    println!("                      (cu_* needs --features computer-use or full)");
    println!("                      (MCP needs --features mcp or full)");
    println!("                      (web_search needs --features search or full)");
    println!();
    println!("KEYS:");
    println!("  Enter        Submit prompt");
    println!("  Shift+Enter  New line");
    println!("  Esc/Ctrl+C   Interrupt; Ctrl+C clears draft, again exits");
    println!("  Ctrl+L       Clear screen");
    println!("  Ctrl+B       Toggle header");
    println!("  F1           Show help");
    println!("  ←/→          Move cursor · Ctrl/Alt+←/→ word · Home/End line");
    println!("  Ctrl+A/E/K/U/W  Line editing (start/end, delete to end/start, delete word)");
    println!("  Tab          Complete command or file");
    println!("  Shift+` (~)  At empty idle prompt, toggle Ask");
    println!("  Shift+Tab    Cycle reasoning effort");
    println!("  Alt+Shift+←/→ Cycle agent scope");
    println!("  Up/Down      Input history");
    println!("  PgUp/PgDn    Scroll chat view");
    println!("  Home/End     Jump to top/bottom of chat");
}

// A usage error can occur before the parser reaches --json.
fn requests_exec_json(args: &[String]) -> bool {
    if args.first().is_some_and(|arg| arg == "acp") {
        return false;
    }
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--" => break,
            "--json" => return true,
            "--effort"
            | "--thinking"
            | "--model"
            | "--provider"
            | "--cwd"
            | "--smol-model"
            | "--investigate-model" => {
                args.next();
            }
            _ => {}
        }
    }
    false
}

fn needs_interactive_host(
    exec: &ExecArgs,
    cloud_configured: bool,
    tool: Result<String, std::env::VarError>,
    plan: Result<String, std::env::VarError>,
) -> bool {
    // Help and explicit JSON output aren't presentation choices for the model.
    !exec.help
        && !exec.json
        && (cloud_configured
            || exec.no_yolo
            || !crate::channel_approver::bypass_from_env(tool)
            || !matches!(
                plan.as_deref(),
                Err(std::env::VarError::NotPresent) | Ok("off" | "disabled" | "bypass")
            ))
}

pub fn run() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    match parse_command(&args, interactive) {
        Ok(Command::Login { provider }) => run_login(provider.as_deref()),
        Ok(Command::Help) => {
            print_help();
            Ok(())
        }
        Ok(Command::Version) => {
            println!("tk {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Ok(Command::Exec(exec) | Command::Headless(exec)) => run_exec(exec),
        Ok(Command::Auto(mut exec))
            if needs_interactive_host(
                &exec,
                crate::exec::cloud_target().is_some(),
                std::env::var("TK_TOOL_APPROVAL"),
                std::env::var("TK_PLAN_APPROVAL"),
            ) =>
        {
            exec.provider = crate::exec::requested_provider(exec.provider.as_deref());
            crate::tui::run_tui_prompt(exec)
        }
        Ok(Command::Auto(exec)) => crate::models::EXEC_LISTING
            .sync_scope(Default::default(), || crate::auto::run_auto(exec)),
        #[cfg(feature = "acp")]
        Ok(Command::Acp(acp)) => run_acp(acp),
        #[cfg(feature = "acp")]
        Ok(Command::AcpClient {
            prompt,
            program,
            args,
        }) => crate::acp_client::run(&program, &args, &prompt),
        Ok(Command::Tui {
            continue_session,
            approval_bypass,
        }) => run_tui(continue_session, approval_bypass),
        Err(message) => {
            eprintln!("error: {message}");
            if requests_exec_json(&args[1..]) {
                crate::exec::print_json_failure(&message, None);
            } else {
                print_help();
            }
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        std::iter::once("tk".to_string())
            .chain(values.iter().map(|value| value.to_string()))
            .collect()
    }

    #[test]
    fn exec_reads_prompt_from_argument_or_stdin() {
        let parsed = parse_exec_args(&["say hi".to_string()]).unwrap();
        assert_eq!(parsed.prompt.as_deref(), Some("say hi"));
        assert!(!parsed.no_yolo);
        assert_eq!(parse_exec_args(&["-".to_string()]).unwrap().prompt, None);
        assert_eq!(parse_exec_args(&[]).unwrap().prompt, None);
    }

    #[test]
    fn exec_parses_json_cwd_no_yolo_and_rejects_junk() {
        let parsed = parse_exec_args(&[
            "--json".into(),
            "--cwd".into(),
            "/tmp".into(),
            "task".into(),
        ])
        .unwrap();
        assert!(parsed.json);
        assert_eq!(parsed.cwd, Some(PathBuf::from("/tmp")));
        assert_eq!(parsed.prompt.as_deref(), Some("task"));
        assert!(!parsed.no_yolo);
        assert_eq!(parsed.model, None);
        assert_eq!(parsed.provider, None);
        let no_yolo = parse_exec_args(&["--no-yolo".into(), "task".into()]).unwrap();
        assert!(no_yolo.no_yolo);
        assert!(parse_exec_args(&["--cwd".to_string()]).is_err());
        assert!(parse_exec_args(&["--nope".to_string()]).is_err());
        assert!(parse_exec_args(&["a".to_string(), "b".to_string()]).is_err());
    }

    #[test]
    fn exec_parses_effort_thinking_alias_and_mcp() {
        let parsed = parse_exec_args(&[
            "--effort".into(),
            "low".into(),
            "--mcp".into(),
            "task".into(),
        ])
        .unwrap();
        assert_eq!(parsed.effort.as_deref(), Some("low"));
        assert!(parsed.mcp);
        assert_eq!(parsed.prompt.as_deref(), Some("task"));
        let alias = parse_exec_args(&["--thinking".into(), "xhigh".into(), "go".into()]).unwrap();
        assert_eq!(alias.effort.as_deref(), Some("xhigh"));
        assert!(!alias.mcp);
        assert!(parse_exec_args(&["--effort".into()]).is_err());
        assert!(parse_exec_args(&["--thinking".into(), "turbo".into()]).is_err());
        let defaults = parse_exec_args(&["task".into()]).unwrap();
        assert_eq!(defaults.effort, None);
        assert!(!defaults.mcp);
    }

    #[test]
    fn exec_parses_model_for_avo_driver_and_supervisor() {
        let parsed =
            parse_exec_args(&["--model".into(), "grok-4.5".into(), "task".into()]).unwrap();
        assert_eq!(parsed.model.as_deref(), Some("grok-4.5"));
        assert_eq!(parsed.prompt.as_deref(), Some("task"));
        assert!(parse_exec_args(&["--model".into()]).is_err());
        assert!(parse_exec_args(&["--model".into(), "".into(), "task".into()]).is_err());
    }

    #[test]
    fn exec_parses_provider_and_clinepass_model() {
        let parsed = parse_exec_args(&[
            "--provider".into(),
            "clinepass".into(),
            "--model".into(),
            "cline-pass/deepseek-v4-flash".into(),
            "task".into(),
        ])
        .unwrap();
        assert_eq!(parsed.provider.as_deref(), Some("clinepass"));
        assert_eq!(
            parsed.model.as_deref(),
            Some("cline-pass/deepseek-v4-flash")
        );
        assert!(parse_exec_args(&["--provider".into()]).is_err());
        assert!(parse_exec_args(&["--provider".into(), "".into(), "task".into()]).is_err());
    }

    #[test]
    fn exec_parses_prewalk_flags() {
        let parsed = parse_exec_args(&[
            "--prewalk".into(),
            "--smol-model".into(),
            "smol".into(),
            "--investigate-model".into(),
            "big".into(),
            "task".into(),
        ])
        .unwrap();
        assert!(parsed.prewalk);
        assert_eq!(parsed.smol_model.as_deref(), Some("smol"));
        assert_eq!(parsed.investigate_model.as_deref(), Some("big"));
        assert_eq!(parsed.prompt.as_deref(), Some("task"));
        assert!(parse_exec_args(&["--smol-model".into()]).is_err());
    }

    #[test]
    fn implicit_headless_reads_flags_without_requiring_a_prompt() {
        let parsed = parse_implicit_args(&[
            "--json".into(),
            "--cwd".into(),
            "/tmp".into(),
            "--no-yolo".into(),
        ])
        .unwrap();
        assert!(parsed.json);
        assert!(parsed.no_yolo);
        assert_eq!(parsed.cwd, Some(PathBuf::from("/tmp")));
        assert_eq!(parsed.prompt, None);
        assert_eq!(
            parse_implicit_args(&["hello".into()])
                .unwrap()
                .prompt
                .as_deref(),
            Some("hello")
        );
    }

    #[test]
    fn never_discard_prompt_words_or_resume_intent() {
        for tty in [true, false] {
            for input in [
                vec!["do", "not", "-", "delete", "files"],
                vec!["exec", "-", "delete files"],
                vec!["-c", "finish", "it"],
                vec!["exec", "--continue", "finish"],
            ] {
                assert!(parse_command(&args(&input), tty).is_err());
            }
        }
        assert!(parse_command(&args(&["-c"]), false).is_err());
    }

    #[test]
    fn parse_command_routes_tty_and_headless() {
        assert_eq!(
            parse_command(&args(&["login", "grok"]), true).unwrap(),
            Command::Login {
                provider: Some("grok".into())
            }
        );
        assert!(matches!(
            parse_command(&args(&["-c"]), true).unwrap(),
            Command::Tui {
                continue_session: true,
                approval_bypass: None,
            }
        ));
        assert!(matches!(
            parse_command(&args(&["--json"]), false).unwrap(),
            Command::Headless(exec) if exec.json && exec.prompt.is_none()
        ));
        assert!(matches!(
            parse_command(&args(&["exec", "--no-yolo", "go"]), false).unwrap(),
            Command::Exec(exec) if exec.no_yolo && exec.prompt.as_deref() == Some("go")
        ));
        #[cfg(feature = "acp")]
        assert!(matches!(
            parse_command(&args(&["acp", "--no-yolo", "--cwd", "/tmp"]), true).unwrap(),
            Command::Acp(acp) if acp.no_yolo && acp.cwd == Some(PathBuf::from("/tmp"))
        ));
    }

    #[test]
    fn interactive_approval_flags_are_explicit_and_conflicts_fail() {
        for (flags, expected) in [
            (vec![], None),
            (vec!["--yolo"], Some(true)),
            (vec!["--no-yolo"], Some(false)),
            (vec!["-c", "--yolo"], Some(true)),
            (vec!["--yolo", "--yolo"], Some(true)),
        ] {
            assert!(matches!(parse_command(&args(&flags), true).unwrap(),
                Command::Tui { approval_bypass, .. } if approval_bypass == expected));
        }
        for flags in [
            vec!["--yolo", "--no-yolo"],
            vec!["--no-yolo", "--yolo"],
            vec!["--typo"],
        ] {
            assert!(parse_command(&args(&flags), true).is_err());
        }
    }

    #[test]
    fn cloud_configuration_prevents_automatic_presentation_but_not_explicit_exec() {
        use std::env::VarError::NotPresent;
        let exec = parse_implicit_args(&["hello".into()]).unwrap();
        assert!(needs_interactive_host(
            &exec,
            true,
            Err(NotPresent),
            Err(NotPresent)
        ));
        assert!(matches!(
            parse_command(&args(&["exec", "hello"]), true),
            Ok(Command::Exec(_))
        ));
    }

    #[test]
    fn approval_gates_precede_automatic_presentation() {
        use std::env::VarError::{NotPresent, NotUnicode};
        let mut exec = parse_implicit_args(&["hello".into()]).unwrap();
        assert!(!needs_interactive_host(
            &exec,
            false,
            Err(NotPresent),
            Err(NotPresent)
        ));
        for plan in ["off", "disabled", "bypass"] {
            assert!(!needs_interactive_host(
                &exec,
                false,
                Ok(" BYPASS ".into()),
                Ok(plan.into())
            ));
        }
        for value in [
            Ok("ask".into()),
            Ok("on".into()),
            Ok("".into()),
            Ok("invalid".into()),
            Err(NotUnicode(Default::default())),
        ] {
            assert!(needs_interactive_host(
                &exec,
                false,
                value.clone(),
                Err(NotPresent)
            ));
            assert!(needs_interactive_host(&exec, false, Err(NotPresent), value));
        }
        exec.no_yolo = true;
        assert!(needs_interactive_host(
            &exec,
            false,
            Ok("bypass".into()),
            Err(NotPresent)
        ));
    }

    #[test]
    fn implicit_prompts_route_by_terminal_and_join_only_positional_words() {
        for words in [vec!["say hi"], vec!["say", "hi"]] {
            assert!(matches!(parse_command(&args(&words), true).unwrap(),
                Command::Auto(exec) if exec.prompt.as_deref() == Some("say hi")));
            assert!(matches!(parse_command(&args(&words), false).unwrap(),
                Command::Headless(exec) if exec.prompt.as_deref() == Some("say hi")));
        }
        assert!(matches!(
            parse_command(&args(&["--cwd", "/tmp", "say", "--model", "grok", "hi", "--no-yolo"]), true).unwrap(),
            Command::Auto(exec) if exec.prompt.as_deref() == Some("say hi")
                && exec.cwd == Some(PathBuf::from("/tmp"))
                && exec.model.as_deref() == Some("grok") && exec.no_yolo
        ));
        for words in [
            vec!["say", "--unknown"],
            vec!["say", "--model"],
            vec!["say", "--effort"],
        ] {
            assert!(parse_command(&args(&words), true).is_err());
        }
    }

    #[test]
    fn end_of_options_preserves_flag_like_prompt_words() {
        for interactive in [true, false] {
            let command = parse_command(
                &args(&["--", "--version", "--help", "-c", "-"]),
                interactive,
            )
            .unwrap();
            let exec = match command {
                Command::Auto(exec) | Command::Headless(exec) => exec,
                other => panic!("Unexpected command: {other:?}"),
            };
            assert_eq!(exec.prompt.as_deref(), Some("--version --help -c -"));
            assert!(!exec.help);
        }
        assert_eq!(
            parse_exec_args(&["--".into(), "--help".into()])
                .unwrap()
                .prompt
                .as_deref(),
            Some("--help")
        );
        assert!(parse_exec_args(&["--".into(), "a".into(), "b".into()]).is_err());
    }

    #[test]
    fn explicit_exec_and_stdin_only_runs_do_not_choose_auto() {
        for interactive in [true, false] {
            assert!(
                matches!(parse_command(&args(&["exec", "say hi"]), interactive).unwrap(),
                Command::Exec(exec) if exec.prompt.as_deref() == Some("say hi"))
            );
            assert!(parse_command(&args(&["exec", "say", "hi"]), interactive).is_err());
            for words in [
                vec!["--json"],
                vec!["--cwd", "/tmp"],
                vec!["-", "--no-yolo"],
            ] {
                assert!(matches!(parse_command(&args(&words), interactive).unwrap(),
                    Command::Headless(exec) if exec.prompt.is_none()));
            }
        }
        assert!(
            matches!(parse_command(&args(&[]), false).unwrap(), Command::Headless(exec) if exec.prompt.is_none())
        );
    }

    #[test]
    fn continue_accepts_short_and_long_flags() {
        assert!(is_continue_arg("-c"));
        assert!(is_continue_arg("--continue"));
        assert!(!is_continue_arg("-C"));
    }
}
