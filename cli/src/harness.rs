/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

pub mod compact;
pub mod history_replay;
pub mod messages;
pub mod metrics;
pub mod prompt_queue;
pub mod tools;
pub mod turn;

use crate::{
    agents::AgentDefinition,
    cancel_handle::CancelHandle,
    client::LLMClient,
    config::Config,
    diff_view::DiffView,
    harness::{metrics::SessionMetrics, prompt_queue::PromptQueue},
    models::ModelDef,
    plan_hook::PlanHook,
    session::Session,
    skills::{Skill, SkillRepo},
    token_usage::{SessionInfo, UsageTotals},
    tools::engine::{ToolEngine, ToolStatus},
};
use genai::chat::{ChatRequest, ChatResponse, Usage};
use std::{
    error::Error,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
};

#[derive(Clone, Debug)]
pub enum UserRequest {
    Prompt { msg_id: u32, prompt: String },
    Skill { msg_id: u32, name: String },
}

impl UserRequest {
    fn id(&self) -> u32 {
        match self {
            UserRequest::Prompt { msg_id, .. } | UserRequest::Skill { msg_id, .. } => *msg_id,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Default,
    Plan,
}

impl Mode {
    pub fn is_plan(self) -> bool {
        matches!(self, Self::Plan)
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "plan" => Some(Mode::Plan),
            "default" => Some(Mode::Default),
            _ => None,
        }
    }

    pub fn key(&self) -> &'static str {
        match self {
            Mode::Default => "default",
            Mode::Plan => "plan",
        }
    }

    pub fn all_keys() -> Vec<String> {
        vec!["default".into(), "plan".into()]
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum HarnessMsg {
    UserPrompt {
        msg_id: u32,
        content: String,
    },
    PlanMessage {
        plan_id: String,
        content: String,
    },
    AgentMessage {
        msg_id: u32,
        content: String,
    },
    AgentChunk {
        msg_id: u32,
        content: String,
    },
    SystemMessage(String),
    Thinking {
        msg_id: u32,
        content: String,
    },
    ThinkingChunk {
        msg_id: u32,
        content: String,
    },
    CompactStart {
        msg_id: u32,
        start_time: u64,
    },
    CompactSummary {
        msg_id: u32,
        content: String,
    },
    ToolCall {
        call_id: String,
        name: String,
        arguments: String,
        start_time: u64,
    },
    ToolResult {
        call_id: String,
        name: String,
        result: String,
        status: ToolStatus,
    },
    DiffView(DiffView),
    TokenUsage {
        prompt: Option<i32>,
        response: Option<i32>,
        total: Option<i32>,
        size: Option<i32>,
        cost: Option<f64>,
    },
    AskUser {
        call_id: String,
        title: String,
        options: Vec<String>,
    },
    TurnStarted(u64),
    TurnDuration(u64),
    QueueChanged(usize),
    ModeChanged(Mode),
}

#[derive(Clone, Debug, Default)]
pub struct HarnessSnapshot {
    pub session_id: Option<String>,
    pub proj_dir: PathBuf,
    pub has_history: bool,
    pub model: ModelDef,
    pub agent_name: String,
    pub streaming: bool,
    pub mode: Mode,
    pub total_cost: Option<f64>,
    pub turn_started: Option<u64>,
    pub queued_prompts: usize,
}

pub struct Harness {
    history: ChatRequest,
    client: LLMClient,
    tool_engine: ToolEngine,
    session: Session,
    metrics: SessionMetrics,
    live_info: Arc<Mutex<SessionInfo>>,
    streaming: bool,
    cancel: CancelHandle,
    plan_hook: PlanHook,
    mode: Mode,
    turn_start: Option<u64>,
    prompt_queue: PromptQueue,
    msg_id_counter: Arc<AtomicU32>,
    config: Config,
}

impl Harness {
    /// Create a harness that persists turns to a session file.
    pub fn new(config: &Config, session_id: Option<String>) -> Result<Self, Box<dyn Error>> {
        Self::new_with_session(config, session_id, true)
    }

    /// Create a harness for one-shot prompts that should not be persisted.
    pub fn new_without_session(config: &Config) -> Result<Self, Box<dyn Error>> {
        Self::new_with_session(config, None, false)
    }

    fn new_with_session(
        config: &Config,
        session_id: Option<String>,
        create_session: bool,
    ) -> Result<Self, Box<dyn Error>> {
        let mut session = match session_id {
            Some(id) => Session::from_named(id)?,
            None if create_session => Session::default(),
            None => Session::new_temp(),
        };
        let session_file = session.load()?;
        let metrics = SessionMetrics::new(&session_file);
        let skill_repo = SkillRepo::load(&session_file.proj_dir, config).unwrap_or_else(|e| {
            eprintln!("Warning: Failed to load skills: {}", e);
            SkillRepo::default()
        });
        let tool_config = config.tools_config();
        let tool_engine = ToolEngine::new(
            skill_repo,
            session_file.proj_dir,
            tool_config.max_output,
            tool_config.max_output_split,
        );

        let live_info = Arc::new(Mutex::new(SessionInfo {
            id: session.id.clone(),
            usage: session_file.totals.clone(),
        }));

        let msg_id_counter = Arc::new(AtomicU32::new(0));
        let mut harness = Self {
            history: ChatRequest::new(session_file.messages),
            client: LLMClient::new()?,
            tool_engine,
            session,
            metrics,
            streaming: true,
            cancel: CancelHandle::new(),
            plan_hook: PlanHook::default(),
            mode: Mode::Default,
            live_info,
            turn_start: None,
            prompt_queue: PromptQueue::new(msg_id_counter.clone()),
            msg_id_counter,
            config: config.clone(),
        };

        harness.build_sys_prompt();

        Ok(harness)
    }

    pub fn next_msg_id(&self) -> u32 {
        self.msg_id_counter.fetch_add(1, Ordering::Relaxed)
    }

    pub fn session_id(&self) -> Option<String> {
        self.session.id.clone()
    }

    pub fn client(&self) -> &LLMClient {
        &self.client
    }

    pub fn streaming(&self) -> bool {
        self.streaming
    }

    pub fn set_streaming(&mut self, streaming: bool) {
        self.streaming = streaming;
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn plan_hook(&self) -> &PlanHook {
        &self.plan_hook
    }

    pub fn plan_hook_mut(&mut self) -> &mut PlanHook {
        &mut self.plan_hook
    }

    pub fn set_mode<F>(&mut self, mode: Mode, on_event: &mut F)
    where
        F: FnMut(HarnessMsg) -> Option<String>,
    {
        if self.mode != mode {
            self.mode = mode;
            self.build_sys_prompt();
        }
        on_event(HarnessMsg::ModeChanged(mode));
    }

    fn build_sys_prompt(&mut self) {
        let agent_tools = &self.client.agent().tools;
        let tool_filter = if agent_tools.has_filters() {
            Some(agent_tools)
        } else {
            None
        };
        self.history.tools = Some(self.tool_engine.build_tools(self.mode, tool_filter));
        self.history.system = self
            .client
            .sys_prompt(self.tool_engine.skills_repo(), self.mode.is_plan());
    }

    pub fn is_cancel(&self) -> bool {
        self.cancel.is_cancel()
    }

    pub fn set_cancel(&self, val: bool) {
        if val {
            self.cancel.cancel();
        } else {
            self.cancel.reset();
        }
    }

    pub fn cancel_handle(&self) -> CancelHandle {
        self.cancel.clone()
    }

    pub fn prompt_queue(&self) -> PromptQueue {
        self.prompt_queue.clone()
    }

    pub async fn set_model(&mut self, model: ModelDef) -> Result<(), Box<dyn Error>> {
        self.client.set_model(model).await?;
        Ok(())
    }

    pub fn set_agent(&mut self, agent: AgentDefinition) {
        self.client.set_agent(agent);
        self.build_sys_prompt();
    }

    pub fn reload_agent(&mut self, agent: AgentDefinition) {
        self.client.reload_agent(agent);
        self.build_sys_prompt();
    }

    pub fn new_session(&mut self, cwd: Option<PathBuf>) -> Result<(), Box<dyn Error>> {
        let session = cwd.map(Session::new).unwrap_or_default();
        self.load_session(session)
    }

    pub fn fork_session(&mut self) -> Result<(), Box<dyn Error>> {
        self.session.fork();
        self.save_history()
    }

    pub fn close_session(&mut self) -> Result<(), Box<dyn Error>> {
        self.set_cancel(true);
        self.session.id = None;
        self.reload_session()
    }

    pub fn load_session_by_id(&mut self, session_id: &str) -> Result<(), Box<dyn Error>> {
        self.load_session(Session::from_named(session_id.to_string())?)
    }

    pub fn load_session(&mut self, session: Session) -> Result<(), Box<dyn Error>> {
        self.session = session;
        self.reload_session()
    }

    pub fn reload_session(&mut self) -> Result<(), Box<dyn Error>> {
        self.msg_id_counter.store(0, Ordering::Relaxed);
        let session_file = self.session.load()?;
        self.metrics.reload(&session_file);
        self.tool_engine
            .set_proj(session_file.proj_dir, &self.config);
        self.history = ChatRequest::new(session_file.messages);
        self.plan_hook.clear_pending();
        self.update_session_info();
        self.build_sys_prompt();
        Ok(())
    }

    pub fn clear_context(&mut self) {
        self.history.messages.clear();
        self.metrics.clear();
        self.update_session_info();
    }

    pub fn session_info(&self) -> Arc<Mutex<SessionInfo>> {
        Arc::clone(&self.live_info)
    }

    pub fn update_session_info(&self) {
        *self.live_info.lock().unwrap() = SessionInfo {
            id: self.session.id.clone(),
            usage: self.metrics.totals.clone(),
        };
    }

    pub fn history(&self) -> &ChatRequest {
        &self.history
    }

    pub fn usage(&self) -> &UsageTotals {
        &self.metrics.totals
    }

    pub fn record_side_usage<F>(&mut self, usage: &Usage, on_event: &mut F)
    where
        F: FnMut(HarnessMsg) -> Option<String>,
    {
        let model = self.client.model().clone();
        self.metrics.record_side_usage(usage, &model, on_event);
        self.update_session_info();
    }

    pub fn list_skills(&self) -> Vec<Skill> {
        self.tool_engine.list_skills()
    }

    pub fn reload_skills(&mut self) -> Vec<Skill> {
        self.tool_engine.reload_skills(&self.config);
        self.build_sys_prompt();

        self.list_skills()
    }

    pub fn snapshot(&self) -> HarnessSnapshot {
        HarnessSnapshot {
            session_id: self.session_id(),
            proj_dir: self.session.proj.clone(),
            has_history: !self.history().messages.is_empty(),
            model: self.client.model().clone(),
            agent_name: self.client.agent().name.to_string(),
            streaming: self.streaming(),
            mode: self.mode,
            total_cost: self.metrics.totals.total_cost(),
            turn_started: self.turn_start,
            queued_prompts: self.prompt_queue.len(),
        }
    }

    pub async fn exec_chat_cancellable(
        &self,
        request: ChatRequest,
    ) -> Result<ChatResponse, Box<dyn Error>> {
        let response = self.client.chat(request);
        tokio::pin!(response);

        loop {
            tokio::select! {
                response = &mut response => return response,
                _ = self.cancel.notified() => {
                    // A permit can be left over from an earlier cancel that no
                    // waiter consumed; only a live cancel flag aborts.
                    if self.is_cancel() {
                        return Err("request cancelled".into());
                    }
                }
            }
        }
    }

    pub fn save_history(&mut self) -> Result<(), Box<dyn Error>> {
        self.metrics.save(&self.session, &self.history.messages)?;
        self.update_session_info();
        Ok(())
    }
}
