/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use std::path::Path;

use crate::{
    actor::{CommandReply, HarnessCommand, OperationResult},
    agents::Agents,
    harness::{HarnessMsg, HarnessSnapshot, Mode},
    input::{InputMode, picklist::PickList},
    models::{ModelDef, RecentModelDef},
    skills::{Skill, SkillRepo},
    token_usage::SessionInfo,
    tui::{TuiApp, TuiMessage},
};

impl TuiApp {
    pub fn handle_command_reply(&mut self, reply: CommandReply) -> Option<HarnessCommand> {
        match reply {
            CommandReply::ModelSet(result) => self.handle_model_set(result),
            CommandReply::AgentSet(result) => self.handle_agent_set(result),
            CommandReply::AgentRebuilt(result) => self.handle_agent_rebuilt(result),
            CommandReply::SessionCreated(result) => self.handle_session_created(result),
            CommandReply::SessionForked(result) => self.handle_session_forked(result),
            CommandReply::SessionLoaded(result) => return self.handle_session_loaded(result),
            CommandReply::SessionClosed(result) => self.handle_session_closed(result),
            CommandReply::HistoryReplayed(msgs) => self.handle_history_replayed(msgs),
            CommandReply::StreamingToggled(result) => self.handle_streaming_toggled(result),
            CommandReply::ModeSet(result) => self.handle_mode_set(result),
            CommandReply::SkillsListed(result) => self.handle_skills_listed(result),
            CommandReply::SkillsReloaded(result) => self.handle_skills_reloaded(result),
            CommandReply::SessionInfo(result) => self.handle_session_info(result),
            CommandReply::PromptQueued { size, .. } => self.snapshot.queued_prompts = size,
            CommandReply::Busy(err) => self.editor.set_status(err),
        }
        None
    }

    pub fn handle_model_set(&mut self, result: OperationResult<ModelDef>) {
        match result {
            Ok(model) => {
                self.snapshot.model = model.clone();
                let _ = RecentModelDef::add(&model);
                if self.waiting_for_answer() {
                    return;
                }
                self.editor
                    .status_clear_input(format!("Selected model: {}", model.label()));
                self.set_mode(InputMode::PromptInput);
            }
            Err(err) => self.editor.set_status(err),
        }
    }

    pub fn handle_agent_set(&mut self, result: OperationResult<String>) {
        match result {
            Ok(name) => {
                self.snapshot.agent_name = name.clone();
                if let Err(err) = Agents::save_last_name(&name) {
                    self.editor
                        .set_status(format!("Failed to save last agent: {}", err));
                }
                if self.waiting_for_answer() {
                    return;
                }
                let status = format!("Selected agent: {}", name);
                self.editor.set_status(status);
                self.set_mode(InputMode::PromptInput);
            }
            Err(err) => self.editor.set_status(err),
        }
    }

    pub fn handle_agent_rebuilt(&mut self, result: OperationResult<String>) {
        match result {
            Ok(name) => {
                self.snapshot.agent_name = name;
                self.editor.set_status("Rebuilt agent and system prompt");
            }
            Err(err) => self.editor.set_status(err),
        }
    }

    pub fn handle_session_created(&mut self, result: OperationResult<HarnessSnapshot>) {
        match result {
            Ok(snapshot) => {
                self.reload_skills(&snapshot.proj_dir);
                self.save_snapshot(&snapshot);
                self.clear_messages();
                self.history.scroll_bottom();
                self.editor.set_status("New session created");
                self.context_tokens = None;
            }
            Err(err) => self.editor.set_status(err),
        }
    }

    pub fn handle_session_forked(&mut self, result: OperationResult<HarnessSnapshot>) {
        match result {
            Ok(snapshot) => {
                self.save_snapshot(&snapshot);
                self.push_message(TuiMessage::SystemMessage(format!(
                    "Session forked: {}",
                    snapshot
                        .session_id
                        .clone()
                        .unwrap_or("<unknown>".to_string()),
                )));
                self.editor.set_status("Forked session");
                self.history.scroll_bottom();
            }
            Err(err) => self.editor.set_status(err),
        }
    }

    pub fn handle_session_loaded(
        &mut self,
        result: OperationResult<HarnessSnapshot>,
    ) -> Option<HarnessCommand> {
        match result {
            Ok(snapshot) => {
                self.reload_skills(&snapshot.proj_dir);
                self.save_snapshot(&snapshot);
                self.clear_messages();
                self.history.scroll_bottom();
                let name = snapshot
                    .session_id
                    .clone()
                    .unwrap_or_else(|| "<unknown>".to_string());
                self.editor.set_status(format!("Loaded session: {}", name));
                self.set_mode(InputMode::PromptInput);
                self.context_tokens = None;
                Some(HarnessCommand::ReplayHistory)
            }
            Err(err) => {
                self.editor
                    .set_status(format!("Error loading session: {}", err));
                None
            }
        }
    }

    pub fn reload_skills(&mut self, workspace: &Path) {
        if !self.editor.skill_repo.needs_reload(workspace) {
            return;
        }
        match SkillRepo::load(workspace, &self.config) {
            Ok(repo) => {
                self.editor.skill_repo = repo;
            }
            Err(err) => self
                .editor
                .set_status(format!("Error loading skills: {err}")),
        }
    }

    pub fn handle_session_closed(&mut self, result: OperationResult<HarnessSnapshot>) {
        if let Ok(snapshot) = result {
            self.save_snapshot(&snapshot);
            self.clear_messages();
            self.history.scroll_bottom();
            self.context_tokens = None;
        }
    }

    pub fn handle_history_replayed(&mut self, msgs: Vec<HarnessMsg>) {
        self.clear_messages();
        for msg in msgs {
            self.apply_harness_msg(msg);
        }
    }

    pub fn handle_streaming_toggled(&mut self, result: OperationResult<bool>) {
        match result {
            Ok(streaming) => {
                self.snapshot.streaming = streaming;
                self.editor.set_status(format!("Streaming = {}", streaming));
            }
            Err(err) => self.editor.set_status(err),
        }
    }

    pub fn handle_mode_set(&mut self, result: OperationResult<Mode>) {
        match result {
            Ok(mode) => {
                self.snapshot.mode = mode;
                self.editor
                    .set_status(format!("Plan mode = {}", mode.is_plan()));
            }
            Err(err) => self.editor.set_status(err),
        }
    }

    pub fn handle_skills_listed(&mut self, result: OperationResult<Vec<Skill>>) {
        match result {
            Ok(skills) => {
                if self.waiting_for_answer() {
                    return;
                }
                self.editor.clear_input();
                self.editor.set_status("");
                self.editor.mode = InputMode::Skills {
                    picker: PickList::all(skills),
                };
            }
            Err(err) => self
                .editor
                .set_status(format!("Error loading skills: {}", err)),
        }
    }

    pub fn handle_skills_reloaded(&mut self, result: OperationResult<Vec<Skill>>) {
        match result {
            Ok(skills) => {
                let count = skills.len();
                self.editor.skill_repo.replace(skills);
                if let InputMode::Skills { picker } = &mut self.editor.mode {
                    picker.replace_rows(self.editor.skill_repo.list());
                    picker.filter(&self.editor.input);
                }
                self.editor.set_status(format!("Reloaded {} skills", count));
            }
            Err(err) => self
                .editor
                .set_status(format!("Error reloading skills: {}", err)),
        }
    }

    pub fn handle_session_info(&mut self, result: OperationResult<SessionInfo>) {
        match result {
            Ok(info) => {
                if self.waiting_for_answer() {
                    return;
                }
                self.editor.clear_input();
                self.editor.mode = InputMode::SessionInfo { info };
            }
            Err(err) => self
                .editor
                .set_status(format!("Error getting session info: {}", err)),
        }
    }
}
