/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use gaius::{
    acp::run_acp,
    agents::Agents,
    auth::{handle::OAuthHandle, spec::OAuthKind},
    cli_prompt::CliPrompt,
    config::Config,
    dirs::Dirs,
    harness::UserRequest,
    harness::{Harness, HarnessSnapshot},
    models::{ModelDef, Models},
    session::Session,
    tui::TuiApp,
    upgrade::Upgrader,
};
use pico_args::Arguments;
use std::{
    convert::Infallible,
    error::Error,
    io::{Write, stdin, stdout},
    path::PathBuf,
    process,
};

struct Args {
    command: Option<Command>,
    cli_mode: bool,
    request: Option<UserRequest>,
    session_id: Option<String>,
    sess_dir: Option<PathBuf>,
    agent: Option<String>,
    model: Option<String>,
}

enum Command {
    Setup,
    Upgrade,
    Login(Option<String>),
    TokenRefresh(String),
    AcpMode,
}

fn parse_args() -> Result<Args, Box<dyn Error>> {
    let mut pargs = Arguments::from_env();
    let sess_dir = pargs.opt_value_from_os_str("--sess-dir", |path| {
        Ok::<PathBuf, Infallible>(PathBuf::from(path))
    })?;

    // Commands are standalone; do not interpret prompt text as a command.
    if let Some(name) = pargs.subcommand()? {
        let command = match name.as_str() {
            "setup" => Command::Setup,
            "upgrade" => Command::Upgrade,
            "login" => Command::Login(pargs.free_from_str().ok()),
            "token-refresh" => {
                let provider = match pargs.free_from_str() {
                    Ok(p) => p,
                    Err(_) => {
                        return Err("Missing provider".into());
                    }
                };
                Command::TokenRefresh(provider)
            }
            "acp" => {
                let acp_command: Result<String, _> = pargs.free_from_str();
                match acp_command {
                    // some clients add instead of replace the arguments for terminal auth
                    Ok(command) if command == "setup" => Command::Setup,
                    Ok(command) if command == "login" => Command::Login(pargs.free_from_str().ok()),
                    Ok(command) => return Err(format!("Unknown acp command: {command}").into()),
                    Err(_) => Command::AcpMode,
                }
            }
            _ => return Err(format!("Unknown command: {name}").into()),
        };
        let remaining = pargs.finish();
        if !remaining.is_empty() {
            return Err(format!("Unexpected arguments: {:?}", remaining).into());
        }
        return Ok(Args {
            command: Some(command),
            cli_mode: false,
            request: None,
            session_id: None,
            sess_dir,
            agent: None,
            model: None,
        });
    }

    if pargs.contains(["-h", "--help"]) {
        print_help();
        process::exit(0);
    }

    if pargs.contains(["-V", "--version"]) {
        println!("gaius {}", env!("GIT_VERSION"));
        process::exit(0);
    }

    let cli_mode = pargs.contains("--cli");
    let prompt_mode = pargs.contains("--prompt");
    let skill_mode = pargs.contains("--skill");
    let prompt_file = pargs.opt_value_from_os_str("--prompt-file", |path| {
        Ok::<PathBuf, Infallible>(PathBuf::from(path))
    })?;
    let session_id = pargs.opt_value_from_str("--session")?;
    let agent = pargs.opt_value_from_str("--agent")?;
    let model = pargs.opt_value_from_str("--model")?;

    let specified_modes: Vec<&str> = [
        ("--cli", cli_mode),
        ("--prompt", prompt_mode),
        ("--skill", skill_mode),
        ("--prompt-file", prompt_file.is_some()),
    ]
    .into_iter()
    .filter_map(|(flag, specified)| specified.then_some(flag))
    .collect();

    if specified_modes.len() > 1 {
        return Err(format!("{} are mutually exclusive", specified_modes.join(", ")).into());
    }

    if (agent.is_some() || model.is_some())
        && !(cli_mode || prompt_mode || skill_mode || prompt_file.is_some())
    {
        return Err(
            "--agent and --model require --cli, --prompt, --skill, or --prompt-file".into(),
        );
    }

    let request = if prompt_mode {
        Some(UserRequest::Prompt {
            msg_id: 0,
            prompt: pargs.free_from_str()?,
        })
    } else if skill_mode {
        Some(UserRequest::Skill {
            msg_id: 0,
            name: pargs.free_from_str()?,
        })
    } else if let Some(path) = prompt_file {
        Some(UserRequest::Prompt {
            msg_id: 0,
            prompt: std::fs::read_to_string(path)?,
        })
    } else {
        None
    };

    let remaining = pargs.finish();
    if !remaining.is_empty() {
        return Err(format!("Unexpected arguments: {:?}", remaining).into());
    }

    Ok(Args {
        command: None,
        cli_mode,
        request,
        session_id,
        sess_dir,
        agent,
        model,
    })
}

fn print_help() {
    println!("gaius - LLM agent harness");
    println!();
    println!("USAGE:");
    println!("  gaius [OPTIONS | CLI_OPTIONS | COMMANDS | INFO]");
    println!();
    println!("OPTIONS:");
    println!("  --session  <ID>   Load and continue a saved session");
    println!("  --sess-dir <DIR>  Load and save sessions in this directory");
    println!();
    println!("CLI_OPTIONS:");
    println!("  --cli                 Enter simple interactive mode");
    println!("  --prompt \"<PROMPT>\"   Run one prompt from quoted argument and exit");
    println!("  --prompt-file <PATH>  Run one prompt read from file and exit");
    println!("  --skill <NAME>        Run one skill and exit");
    println!();
    println!("  --agent <NAME>        Agent to use (default: basic)");
    println!(
        "  --model <NAME>        Model to use from config.toml (default: first configured model)"
    );
    println!();
    println!("COMMANDS:");
    println!("  setup                     Run config file setup and exit");
    println!("  upgrade                   Upgrade to the latest release and exit");
    println!("  acp                       Run in ACP mode (agent client protocol)");
    println!("  login [PROVIDER]          Log in to a provider and exit (prompts if omitted)");
    println!("  token-refresh <PROVIDER>  Force refresh the saved token and exit");
    println!(
        "                            (supported: {})",
        OAuthKind::names()
    );
    println!();
    println!("INFO:");
    println!("  -V, --version  Print version information");
    println!("  -h, --help     Show this help message");
}

fn provider_kind(what: &str, provider: &str) -> Result<OAuthKind, Box<dyn Error>> {
    OAuthKind::from_lower_str(provider).ok_or_else(|| {
        format!(
            "Unknown provider '{}' to {what}. Supported: {}",
            provider,
            OAuthKind::names()
        )
        .into()
    })
}

async fn login(provider: Option<&str>) -> Result<(), Box<dyn Error>> {
    let kind = match provider {
        Some(provider) => provider_kind("log in to", provider)?,
        None => select_oauth_kind()?,
    };
    OAuthHandle::login(kind).await
}

fn select_oauth_kind() -> Result<OAuthKind, Box<dyn Error>> {
    println!();
    println!("Select an OAuth provider:");
    for (index, kind) in OAuthKind::ALL.iter().enumerate() {
        println!("  {}. {}", index + 1, kind.spec().display);
    }
    print!("Choice [1-{}]: ", OAuthKind::ALL.len());
    stdout().flush()?;

    let mut choice = String::new();
    stdin().read_line(&mut choice)?;
    let index = choice.trim().parse::<usize>()?;
    OAuthKind::ALL
        .get(
            index
                .checked_sub(1)
                .ok_or("Invalid OAuth provider selection")?,
        )
        .copied()
        .ok_or_else(|| "Invalid OAuth provider selection".into())
}

async fn token_refresh(provider: &str) -> Result<(), Box<dyn Error>> {
    let kind = provider_kind("refresh", provider)?;
    OAuthHandle::get(kind)?.refresh_now().await?;
    println!("Refreshed the {} token.", kind.spec().display);
    Ok(())
}

async fn cli_mode(
    mut harness: Harness,
    config: Config,
    models_cache: Vec<ModelDef>,
    args: Args,
) -> Result<HarnessSnapshot, Box<dyn Error>> {
    let agent = match args.agent.as_deref() {
        Some(name) => config
            .agents()
            .find(name)
            .ok_or_else(|| format!("Unknown agent '{name}'"))?
            .clone(),
        _ => config.agents().default_agent().clone(),
    };
    harness.set_agent(agent);

    let model = match args.model.as_deref() {
        Some(name) => Models::from_config_name(&config, &models_cache, name)?,
        None => Models::first_from_config(&config, &models_cache)?,
    };
    harness.set_model(model).await?;

    CliPrompt::new(args.request.clone(), harness).run().await
}

async fn tui_mode(
    mut harness: Harness,
    config: Config,
    models_cache: Vec<ModelDef>,
) -> Result<HarnessSnapshot, Box<dyn Error>> {
    if let Some(last_agent) = Agents::load_last(config.agents()) {
        harness.set_agent(last_agent);
    }

    if let Some(recent_model) = Models::first_from_recent(&models_cache) {
        harness.set_model(recent_model).await?;
    } else if let Ok(config_model) = Models::first_from_config(&config, &models_cache) {
        harness.set_model(config_model).await?;
    }

    TuiApp::new(config).run(harness).await
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let args = parse_args()?;
    Dirs::set_sessions_dir(args.sess_dir.clone());

    if let Some(command) = args.command {
        return match command {
            Command::Setup => Config::new().setup().await,
            Command::Upgrade => Upgrader::new()?.run().await,
            Command::Login(provider) => login(provider.as_deref()).await,
            Command::TokenRefresh(provider) => token_refresh(&provider).await,
            Command::AcpMode => run_acp().await,
        };
    }

    let mut config = Config::new();
    config.load(true).await?;

    let harness = if args.request.is_some() && args.session_id.is_none() {
        Harness::new_without_session(&config)?
    } else {
        Harness::new(&config, args.session_id.clone())?
    };

    let models_cache = Models::list(&config).await?;
    let cli_path = args.cli_mode || args.request.is_some();
    let snapshot = if cli_path {
        cli_mode(harness, config, models_cache, args).await?
    } else {
        tui_mode(harness, config, models_cache).await?
    };

    if snapshot.has_history
        && let Some(session_id) = snapshot.session_id
        && Session::exists(&session_id)
    {
        println!("To continue pass --session {}", session_id);
    }

    Ok(())
}
