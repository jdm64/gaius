/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use std::fmt::{self, Display, Formatter};

use crate::{
    actor::HarnessActorClient,
    agents::Agents,
    dirs::Dirs,
    harness::Mode,
    input::{
        InputMode,
        picklist::{PickList, PickListFilter},
        session::ToPickList,
    },
    models::ReasoningEffort,
    session::Session,
    skills::Skill,
    theme::ColorTheme,
    tui::TuiApp,
};

macro_rules! define_commands {
    ($($variant:ident => $name:literal, $description:literal;)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Command {
            $($variant),*
        }

        impl std::fmt::Display for Command {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.name())
            }
        }

        impl Command {
            pub const ALL: &'static [Command] = &[$(Command::$variant),*];

            pub fn name(self) -> &'static str {
                match self {
                    $(Command::$variant => $name),*
                }
            }

            pub fn description(self) -> &'static str {
                match self {
                    $(Command::$variant => $description),*
                }
            }

            pub fn from_name(name: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|cmd| cmd.name() == name)
            }
        }
    };
}

define_commands! {
    /* Common */
    New => "new", "Clear history and create a new session";
    Sessions => "sessions", "Load and delete sessions";
    /* Prompt */
    Agents => "agents", "List and select agents";
    Skills => "skills", "List available skills";
    Plan => "plan", "Toggle plan mode on/off";
    /* Model */
    Models => "models", "List and select models";
    Reasoning => "reasoning", "Set reasoning effort level";
    /* Session */
    Compact => "compact", "Compact conversation history into summary";
    Fork => "fork", "Copy the current session with a new id";
    Info => "info", "Show session info";
    /* Display */
    Theme => "theme", "Select the color theme";
    ShowThinking => "show-thinking", "Toggle rendering of thinking messages";
    ShowTokens => "show-tokens", "Toggle rendering of token info messages";
    ShowDiff => "show-diff", "Toggle rendering of diff messages";
    /* Misc */
    Rebuild => "rebuild", "Reload agents, skills, and AGENTS.md";
    Streaming => "streaming", "Toggle streaming mode";
}

#[derive(Clone, Debug)]
pub enum CommandItem {
    Builtin(Command),
    Skill(Skill),
}

impl Display for CommandItem {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Builtin(command) => write!(f, "{command}"),
            Self::Skill(skill) => write!(f, "sk:{}", skill.name),
        }
    }
}

impl CommandItem {
    pub fn description(&self) -> &str {
        match self {
            Self::Builtin(command) => command.description(),
            Self::Skill(skill) => &skill.description,
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Builtin(command) => command.name(),
            Self::Skill(skill) => &skill.name,
        }
    }
}

impl PickListFilter for CommandItem {
    fn normalize_query(input: &str) -> String {
        input
            .strip_prefix('/')
            .unwrap_or(input)
            .trim()
            .to_lowercase()
    }

    fn matches_query(&self, query: &str) -> bool {
        self.name().to_lowercase().contains(query)
    }
}

impl Command {
    pub fn list(skills: &[Skill]) -> Vec<CommandItem> {
        Self::ALL
            .iter()
            .copied()
            .map(CommandItem::Builtin)
            .chain(skills.iter().cloned().map(CommandItem::Skill))
            .collect()
    }

    pub async fn execute(
        app: &mut TuiApp,
        actor: &HarnessActorClient,
        command: Command,
    ) -> InputMode {
        app.editor.clear_input();

        match command {
            Self::New => {
                if let Err(err) = actor.new_session(None).await {
                    app.editor.set_status(err);
                }
            }
            Self::Fork => {
                if let Err(err) = actor.fork_session().await {
                    app.editor.set_status(err);
                }
            }
            Self::Sessions => {
                return InputMode::Session {
                    picker: Session::list(None).to_rows(""),
                };
            }
            Self::Models => {
                app.editor.status_clear_input("Loading models...");
                return app.editor.build_models(&app.config).await;
            }
            Self::Agents => {
                let agents = app.config.agents().all().to_vec();
                app.editor
                    .status_clear_input(format!("Loaded {} agents", agents.len()));
                let mut picker = PickList::all(agents);
                picker.selected = picker
                    .filtered
                    .iter()
                    .position(|&index| picker.rows[index].name == app.snapshot.agent_name)
                    .unwrap_or(0);
                return InputMode::Agents { picker };
            }
            Self::Skills => {
                app.editor.status_clear_input("Loading skills...");
                if let Err(err) = actor.get_skills().await {
                    app.editor
                        .set_status(format!("Error loading skills: {}", err));
                }
            }
            Self::Rebuild => {
                // Reload agents from disk
                let agents = match Dirs::config_dir() {
                    Ok(config_dir) => match Agents::load(&config_dir) {
                        Ok(agents) => {
                            app.agents = agents;
                            app.agents.all().to_vec()
                        }
                        Err(e) => {
                            app.editor
                                .status_clear_input(format!("Error reloading agents: {}", e));
                            return InputMode::PromptInput;
                        }
                    },
                    Err(e) => {
                        app.editor
                            .status_clear_input(format!("Error getting config dir: {}", e));
                        return InputMode::PromptInput;
                    }
                };

                // Find the current agent by name
                let current_agent_name = &app.snapshot.agent_name;
                let agent = agents
                    .iter()
                    .find(|a| a.name == *current_agent_name)
                    .cloned()
                    .unwrap_or_else(|| app.agents.default_agent().clone());

                if let Err(err) = actor.rebuild_agent(agent).await {
                    app.editor.set_status(err);
                }
            }
            Self::Compact => {
                app.editor.set_status("Compacting conversation...");
                app.history.scroll_bottom();
                if let Err(err) = actor.compact().await {
                    app.editor.set_status(err);
                }
            }
            Self::Info => {
                if let Err(err) = actor.info().await {
                    app.editor
                        .status_clear_input(format!("Error getting session info: {}", err));
                }
            }
            Self::Streaming => {
                if let Err(err) = actor.toggle_streaming().await {
                    app.editor.set_status(err);
                }
            }
            Self::ShowThinking => {
                app.toggle_thinking();
            }
            Self::Theme => {
                let names: Vec<String> = ColorTheme::names()
                    .iter()
                    .map(|name| name.to_string())
                    .collect();
                let current = app.display_prefs.theme.name().to_string();
                let mut picker = PickList::all(names);
                picker.selected = picker
                    .filtered
                    .iter()
                    .position(|&index| picker.rows[index] == current)
                    .unwrap_or(0);
                return InputMode::Theme { picker, current };
            }
            Self::Reasoning => {
                let mut picker = PickList::all(ReasoningEffort::all().to_vec());
                let current = app
                    .snapshot
                    .model
                    .reasoning
                    .clone()
                    .unwrap_or(ReasoningEffort::Default);
                picker.selected = picker
                    .filtered
                    .iter()
                    .position(|&index| picker.rows[index] == current)
                    .unwrap_or(0);
                return InputMode::Reasoning { picker };
            }
            Self::ShowTokens => {
                app.toggle_token_info();
            }
            Self::ShowDiff => {
                app.toggle_diff_view();
            }
            Self::Plan => {
                let new_mode = if app.snapshot.mode.is_plan() {
                    Mode::Default
                } else {
                    Mode::Plan
                };
                if let Err(err) = actor.set_mode(new_mode).await {
                    app.editor.set_status(err);
                }
            }
        }

        InputMode::PromptInput
    }
}
