/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::{
    agents::AgentTools,
    cancel_handle::CancelHandle,
    config::Config,
    diff_view::DiffView,
    harness::Mode,
    skills::{Skill, SkillRepo},
    tools::spec::{ArgName, ToolName},
};
use genai::chat::Tool;
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::process::Command;

#[cfg(unix)]
struct ProcessGroupGuard(Option<u32>);

#[cfg(unix)]
impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            // SAFETY: kill is called with the process-group id established for this child.
            unsafe {
                libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ToolStatus {
    Valid = 0,
    Error = 1,
    Failure = 2,
}

impl ToolStatus {
    pub fn from_value(value: u64) -> Self {
        match value {
            1 => Self::Error,
            2 => Self::Failure,
            _ => Self::Valid,
        }
    }
}

#[derive(Debug)]
pub enum ToolResult {
    Error(String),
    Failure(String),
    Text(String),
    FileEdit { message: String, diff: DiffView },
    Question(String, Vec<String>),
}

impl ToolResult {
    pub fn status(&self) -> ToolStatus {
        match self {
            ToolResult::Error(..) => ToolStatus::Error,
            ToolResult::Failure(..) => ToolStatus::Failure,
            _ => ToolStatus::Valid,
        }
    }
}

pub struct ToolEngine {
    pub(super) proj_dir: PathBuf,
    skill_repo: SkillRepo,
    max_output: usize,
    max_output_split: usize,
}

impl ToolEngine {
    pub fn new(
        skill_repo: SkillRepo,
        proj_dir: PathBuf,
        max_output: usize,
        max_output_split: usize,
    ) -> Self {
        Self {
            proj_dir,
            skill_repo,
            max_output,
            max_output_split,
        }
    }

    pub fn truncate_output(&self, output: String) -> String {
        let max = self.max_output;
        let count = output.chars().count();
        if count <= max {
            return output;
        }
        let start_count = max.saturating_mul(self.max_output_split.min(100)) / 100;
        let end_count = max.saturating_sub(start_count);
        let start: String = output.chars().take(start_count).collect();
        let end: String = output.chars().skip(count - end_count).collect();
        format!(
            "[Warning: tool output truncated.]\\n{start}\\n[... {} characters truncated ...]\\n{end}",
            count - max
        )
    }

    pub(super) fn required_arg(arg: &str) -> ToolResult {
        ToolResult::Failure(format!("Missing required argument: {arg}"))
    }

    pub(super) fn non_empty_arg<'a>(args: &'a Value, arg: &str) -> Option<&'a str> {
        args.get(arg)
            .and_then(|value| value.as_str())
            .filter(|value| !value.is_empty())
    }

    pub fn resolve_path(&self, path: &str) -> PathBuf {
        Self::resolve_path_from(path, &self.proj_dir)
    }

    pub fn resolve_path_from(path: &str, proj: &Path) -> PathBuf {
        if (path == "~" || path.starts_with("~/"))
            && let Some(home) = dirs::home_dir()
        {
            return home.join(path.strip_prefix("~/").unwrap_or(""));
        }

        let path = Path::new(path);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            proj.join(path)
        }
    }

    pub fn build_tools(&self, mode: Mode, filters: Option<&AgentTools>) -> Vec<Tool> {
        let has_skills = !self.skill_repo.is_empty();
        ToolName::ALL
            .iter()
            .filter(|tool| {
                match **tool {
                    ToolName::Plan => return mode.is_plan(),
                    ToolName::Skill => return has_skills,
                    _ => {}
                };

                let Some(filters) = filters else {
                    return true;
                };
                let name = tool.as_str();
                (filters.include.is_empty() || filters.include.iter().any(|item| item == name))
                    && !filters.exclude.iter().any(|item| item == name)
            })
            .map(|tool| tool.genai_tool())
            .collect()
    }

    pub async fn execute(&self, name: &str, args: &Value, cancel: CancelHandle) -> ToolResult {
        if cancel.is_cancel() {
            return ToolResult::Failure("Tool cancelled".to_string());
        }

        let execution = async {
            match ToolName::from_name(name) {
                Some(ToolName::Read) => self.read_tool(args),
                Some(ToolName::Write) => self.write_tool(args),
                Some(ToolName::Edit) => self.edit_tool(args),
                Some(ToolName::Bash) => self.bash_tool(args).await,
                Some(ToolName::Glob) => self.find_tool(args, true, cancel.clone()).await,
                Some(ToolName::Grep) => self.find_tool(args, false, cancel.clone()).await,
                Some(ToolName::Ask) => self.ask_tool(args),
                Some(ToolName::Plan) => self.plan_tool(args),
                Some(ToolName::Skill) => self.skill_tool(args),
                Some(ToolName::WebFetch) => Self::webfetch_tool(args).await,
                Some(ToolName::WebSearch) => Self::websearch_tool(args).await,
                None => ToolResult::Failure(format!("Unknown tool call: {} ({})", name, args)),
            }
        };
        tokio::pin!(execution);
        loop {
            tokio::select! {
                biased;
                _ = cancel.notified() => {
                    if cancel.is_cancel() {
                        return ToolResult::Failure("Tool cancelled".to_string());
                    }
                }
                result = &mut execution => {
                    // Prefer cancellation when it lands at the same time as completion.
                    return if cancel.is_cancel() {
                        ToolResult::Failure("Tool cancelled".to_string())
                    } else {
                        result
                    };
                }
            }
        }
    }

    pub fn skills_repo(&self) -> &SkillRepo {
        &self.skill_repo
    }

    pub fn list_skills(&self) -> Vec<Skill> {
        self.skill_repo.list()
    }

    pub fn reload_skills(&mut self, config: &Config) {
        if let Ok(new_repo) = SkillRepo::load(&self.proj_dir, config) {
            self.skill_repo = new_repo;
        }
    }

    pub fn set_proj(&mut self, proj: PathBuf, config: &Config) {
        self.proj_dir = proj;
        self.reload_skills(config);
    }

    pub fn load_skill(&self, name: &str) -> ToolResult {
        match self.skill_repo.load_body(name) {
            Ok(body) => ToolResult::Text(body),
            Err(e) => ToolResult::Error(e.to_string()),
        }
    }

    fn skill_tool(&self, args: &Value) -> ToolResult {
        let name = match args.get(ArgName::Name).and_then(|v| v.as_str()) {
            Some(n) => n,
            None => return Self::required_arg(ArgName::Name),
        };

        match args.get(ArgName::ResourcePath) {
            Some(value) => match value.as_str() {
                Some(path) => match self.skill_repo.load_resource(name, path) {
                    Ok(content) => ToolResult::Text(content),
                    Err(e) => ToolResult::Error(e.to_string()),
                },
                None => ToolResult::Failure(format!("{} must be a string", ArgName::ResourcePath)),
            },
            None => self.load_skill(name),
        }
    }

    async fn bash_tool(&self, args: &Value) -> ToolResult {
        let command = match args.get(ArgName::Command).and_then(|v| v.as_str()) {
            Some(c) => {
                if c.is_empty() {
                    return Self::required_arg(ArgName::Command);
                }
                c
            }
            None => return Self::required_arg(ArgName::Command),
        };
        let mut process = Command::new("bash");
        process
            .arg("-c")
            .arg(command)
            .current_dir(&self.proj_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        process.process_group(0);

        match process.spawn() {
            Ok(child) => {
                #[cfg(unix)]
                let mut process_group_guard = ProcessGroupGuard(child.id());
                let output = child.wait_with_output().await;
                #[cfg(unix)]
                {
                    process_group_guard.0 = None;
                }
                match output {
                    Ok(output) => {
                        let stdout = String::from_utf8_lossy(&output.stdout);
                        let stderr = String::from_utf8_lossy(&output.stderr);
                        let result = format!(
                            "{}\nstdout:\n{}\nstderr:\n{}",
                            output.status, stdout, stderr
                        );

                        if output.status.success() {
                            ToolResult::Text(result)
                        } else {
                            ToolResult::Error(result)
                        }
                    }
                    Err(e) => ToolResult::Error(format!("Error executing command: {}", e)),
                }
            }
            Err(e) => ToolResult::Error(format!("Error executing command: {}", e)),
        }
    }

    fn ask_tool(&self, args: &Value) -> ToolResult {
        let title = match args.get(ArgName::Question).and_then(|v| v.as_str()) {
            Some(t) => t,
            None => return Self::required_arg(ArgName::Question),
        };
        let mut options: Vec<String> = args
            .get(ArgName::Options)
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        if !options.iter().any(|o| o.eq_ignore_ascii_case("other")) {
            options.push("Other:".to_string());
        }
        ToolResult::Question(title.to_string(), options)
    }

    fn plan_tool(&self, args: &Value) -> ToolResult {
        if args.get(ArgName::Plan).is_none() {
            return Self::required_arg(ArgName::Plan);
        }

        ToolResult::Text("Plan created".to_string())
    }
}
