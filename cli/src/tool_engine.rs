/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::{
    agents::AgentTools,
    config::Config,
    diff_view::DiffView,
    harness::Mode,
    skills::{Skill, SkillRepo},
    tools::{ArgName, ToolName},
};
use genai::chat::Tool;
use ignore::{
    Walk, WalkBuilder,
    overrides::{Override, OverrideBuilder},
};
use regex::Regex;
use serde_json::Value;
use std::{
    cmp::Reverse,
    collections::BinaryHeap,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};
use tokio::process::Command;
use url::Url;
use websearch::{SearchOptions, providers::DuckDuckGoProvider, web_search};

const FIND_LIMIT: usize = 100;
const FIND_TIMEOUT: Duration = Duration::from_secs(10);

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
    proj_dir: PathBuf,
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

    fn required_arg(arg: &str) -> ToolResult {
        ToolResult::Failure(format!("Missing required argument: {arg}"))
    }

    fn non_empty_arg<'a>(args: &'a Value, arg: &str) -> Option<&'a str> {
        args.get(arg)
            .and_then(|value| value.as_str())
            .filter(|value| !value.is_empty())
    }

    pub fn resolve_path(&self, path: &str) -> PathBuf {
        if (path == "~" || path.starts_with("~/"))
            && let Some(home) = dirs::home_dir()
        {
            return home.join(path.strip_prefix("~/").unwrap_or(""));
        }

        let path = Path::new(path);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.proj_dir.join(path)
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

    pub async fn execute(&self, name: &str, args: &Value) -> ToolResult {
        match ToolName::from_name(name) {
            Some(ToolName::Read) => self.read_tool(args),
            Some(ToolName::Write) => self.write_tool(args),
            Some(ToolName::Edit) => self.edit_tool(args),
            Some(ToolName::Bash) => self.bash_tool(args).await,
            Some(ToolName::Glob) => self.find_tool(args, true),
            Some(ToolName::Grep) => self.find_tool(args, false),
            Some(ToolName::Ask) => self.ask_tool(args),
            Some(ToolName::Plan) => self.plan_tool(args),
            Some(ToolName::Skill) => self.skill_tool(args),
            Some(ToolName::WebFetch) => Self::webfetch_tool(args).await,
            Some(ToolName::WebSearch) => Self::websearch_tool(args).await,
            None => ToolResult::Failure(format!("Unknown tool call: {} ({})", name, args)),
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

    fn read_tool(&self, args: &Value) -> ToolResult {
        let file_path_str = match args.get(ArgName::FilePath).and_then(|v| v.as_str()) {
            Some(p) => p,
            None => return Self::required_arg(ArgName::FilePath),
        };
        let start_line = match args.get(ArgName::StartLine) {
            Some(value) => match value.as_u64() {
                Some(line) if line >= 1 => line as usize,
                _ => {
                    return ToolResult::Failure(
                        "start_line must be an integer greater than or equal to 1".to_string(),
                    );
                }
            },
            None => 1,
        };
        let max_lines = match args.get(ArgName::MaxLines) {
            Some(value) => match value.as_u64() {
                Some(0) => None,
                Some(lines) => Some(lines as usize),
                _ => {
                    return ToolResult::Failure(
                        "max_lines must be a non-negative integer".to_string(),
                    );
                }
            },
            None => None,
        };
        let full_path = self.resolve_path(file_path_str);
        match std::fs::read_to_string(full_path) {
            Ok(content) => {
                if start_line == 1 && max_lines.is_none() {
                    return ToolResult::Text(content);
                }

                let lines = content.split_inclusive('\n').skip(start_line - 1);
                let result = match max_lines {
                    Some(max_lines) => lines.take(max_lines).collect(),
                    None => lines.collect(),
                };
                ToolResult::Text(result)
            }
            Err(e) => ToolResult::Error(format!("Error reading file: {}", e)),
        }
    }

    fn write_tool(&self, args: &Value) -> ToolResult {
        let file_path_str = match args.get(ArgName::FilePath).and_then(|v| v.as_str()) {
            Some(p) => p,
            None => return Self::required_arg(ArgName::FilePath),
        };
        let contents = match args.get(ArgName::Content).and_then(|v| v.as_str()) {
            Some(c) => c,
            None => return Self::required_arg(ArgName::Content),
        };
        let overwrite = match args.get(ArgName::Overwrite) {
            None => false,
            Some(value) => match value.as_bool() {
                Some(value) => value,
                None => return ToolResult::Failure("overwrite must be a boolean".to_string()),
            },
        };
        let full_path = self.resolve_path(file_path_str);
        let mut options = std::fs::OpenOptions::new();
        options.write(true);
        if overwrite {
            options.create(true).truncate(true);
        } else {
            options.create_new(true);
        }
        match options.open(full_path) {
            Ok(mut file) => match file.write_all(contents.as_bytes()) {
                Ok(()) => ToolResult::Text("File written successfully".to_string()),
                Err(e) => ToolResult::Error(format!("Error writing file: {}", e)),
            },
            Err(e) if e.kind() == ErrorKind::AlreadyExists => ToolResult::Error(
                "write tool cannot overwrite an existing file unless overwrite is true".to_string(),
            ),
            Err(e) => ToolResult::Error(format!("Error creating file: {}", e)),
        }
    }

    fn edit_tool(&self, args: &Value) -> ToolResult {
        let file_path_str = match args.get(ArgName::FilePath).and_then(|v| v.as_str()) {
            Some(p) => p,
            None => return Self::required_arg(ArgName::FilePath),
        };
        let find = match args.get(ArgName::OldString).and_then(|v| v.as_str()) {
            Some(f) => f,
            None => {
                return Self::required_arg(ArgName::OldString);
            }
        };
        let replace = match args.get(ArgName::NewString).and_then(|v| v.as_str()) {
            Some(r) => r,
            None => {
                return Self::required_arg(ArgName::NewString);
            }
        };
        let replace_all = match args.get(ArgName::ReplaceAll) {
            None => false,
            Some(value) => match value.as_bool() {
                Some(value) => value,
                None => return ToolResult::Failure("replace_all must be a boolean".to_string()),
            },
        };
        let full_path = self.resolve_path(file_path_str);
        let content = match std::fs::read_to_string(&full_path) {
            Ok(content) => content,
            Err(e) => return ToolResult::Error(format!("Error reading file: {}", e)),
        };
        let match_count = content.matches(find).count();
        if match_count == 0 {
            return ToolResult::Error(
                "old_string not found in file. Make sure the old_string parameter \
                exactly matches text in the file, including whitespace and indentation."
                    .to_string(),
            );
        }
        if !replace_all && match_count > 1 {
            return ToolResult::Error(format!(
                "old_string matched {} times. Set replace_all to true to replace every occurrence, or include more surrounding context to make the match unique.",
                match_count
            ));
        }

        let updated = content.replace(find, replace);
        let relative_path = full_path
            .strip_prefix(&self.proj_dir)
            .unwrap_or(&full_path)
            .to_string_lossy()
            .into_owned();
        let diff = DiffView::from_text(relative_path, &content, &updated);
        match std::fs::write(full_path, updated) {
            Ok(()) => ToolResult::FileEdit {
                message: format!("File edited successfully. Made {match_count} replacements"),
                diff,
            },
            Err(e) => ToolResult::Error(format!("Error writing file: {}", e)),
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
        match Command::new("bash")
            .arg("-c")
            .arg(command)
            .current_dir(&self.proj_dir)
            .output()
            .await
        {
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

    async fn websearch_tool(args: &Value) -> ToolResult {
        let query = match args.get(ArgName::Query).and_then(Value::as_str) {
            Some(q) => q,
            None => return Self::required_arg(ArgName::Query),
        };
        let max_results = match args.get(ArgName::MaxResults) {
            None => 5,
            Some(v) => match v.as_u64().filter(|&n| n > 0 && n <= u32::MAX as u64) {
                Some(n) => n as u32,
                None => {
                    return ToolResult::Failure(
                        "max_results must be a positive integer".to_string(),
                    );
                }
            },
        };
        let results = web_search(SearchOptions {
            query: query.to_string(),
            max_results: Some(max_results),
            provider: Box::new(DuckDuckGoProvider::new()),
            ..Default::default()
        })
        .await;

        match results {
            Ok(results) => ToolResult::Text(
                results
                    .iter()
                    .map(|r| {
                        format!(
                            "{}\n{}\n{}",
                            r.title,
                            r.url,
                            r.snippet.as_deref().unwrap_or("")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n"),
            ),
            Err(e) => ToolResult::Error(format!("Web search failed: {e}")),
        }
    }

    async fn webfetch_tool(args: &Value) -> ToolResult {
        let url_str = match args.get(ArgName::Url).and_then(|v| v.as_str()) {
            Some(u) => u,
            None => return Self::required_arg(ArgName::Url),
        };

        let parsed = match Url::parse(url_str) {
            Ok(u) => u,
            Err(e) => return ToolResult::Failure(format!("Invalid url: {e}")),
        };

        match parsed.scheme() {
            "http" | "https" => {}
            other => return ToolResult::Failure(format!("Unsupported url scheme: {other}")),
        }

        let client = match reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent("gaius-webfetch/0.1")
            .build()
        {
            Ok(c) => c,
            Err(e) => return ToolResult::Error(format!("Failed to build http client: {e}")),
        };

        let resp = match client.get(parsed).send().await {
            Ok(r) => r,
            Err(e) => return ToolResult::Error(format!("Request failed: {e}")),
        };

        let status = resp.status();
        if !status.is_success() {
            return ToolResult::Error(format!("Request returned non-success status: {status}"));
        }

        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();

        let bytes = match resp.bytes().await {
            Ok(b) => b,
            Err(e) => return ToolResult::Error(format!("Failed to read response body: {e}")),
        };

        let text = match String::from_utf8(bytes.to_vec()) {
            Ok(t) => t,
            Err(e) => return ToolResult::Error(format!("Response body is not valid UTF-8: {e}")),
        };

        const MAX_CHARS: usize = 50_000;
        let truncate = |s: String| -> String {
            if s.chars().count() > MAX_CHARS {
                let end = s
                    .char_indices()
                    .nth(MAX_CHARS)
                    .map(|(i, _)| i)
                    .unwrap_or(s.len());
                format!("[truncated to first {} chars]\n{}", MAX_CHARS, &s[..end])
            } else {
                s
            }
        };

        if content_type.to_ascii_lowercase().contains("text/html") {
            let cleaned = html2md::rewrite_html(&text, false);
            ToolResult::Text(truncate(cleaned))
        } else {
            // Non-HTML responses (JSON, plain text, XML, etc.) are returned as-is.
            ToolResult::Text(truncate(text))
        }
    }

    fn find_tool(&self, args: &Value, is_glob: bool) -> ToolResult {
        let path_str = Self::non_empty_arg(args, ArgName::Path).unwrap_or_default();
        let file_pattern = Self::non_empty_arg(args, ArgName::FilePattern);
        let text_pattern = Self::non_empty_arg(args, ArgName::TextPattern);

        if is_glob && file_pattern.is_none() {
            return Self::required_arg(ArgName::FilePattern);
        } else if file_pattern.is_none() && text_pattern.is_none() {
            return Self::required_arg(&format!(
                "{} or {}",
                ArgName::FilePattern,
                ArgName::TextPattern
            ));
        }

        let root = self.resolve_path(path_str);
        if !root.exists() {
            return ToolResult::Error(format!("path does not exist: {}", path_str));
        }
        if root.is_file() && file_pattern.is_some() {
            return ToolResult::Error(format!(
                "{} cannot be used when path is a file",
                ArgName::FilePattern
            ));
        }

        let regex = match text_pattern.map(Regex::new).transpose() {
            Ok(regex) => regex,
            Err(error) => return ToolResult::Error(format!("Error compiling regex: {error}")),
        };
        let (walker, overrides) = match Self::create_file_walker(&root, file_pattern) {
            Ok(result) => result,
            Err(error) => return error,
        };

        let cap = FIND_LIMIT + 1;
        let mut timed_out = false;
        let mut matches: BinaryHeap<Reverse<(SystemTime, PathBuf)>> = BinaryHeap::new();
        let mut matches_truncated = false;
        let mut text_results = Vec::new();
        let deadline = Instant::now() + FIND_TIMEOUT;

        for entry in walker {
            if Instant::now() >= deadline {
                timed_out = true;
                break;
            }
            let Ok(entry) = entry else { continue };
            let file_type = entry.file_type();
            let is_file = file_type.is_some_and(|kind| kind.is_file());
            let is_dir = file_type.is_some_and(|kind| kind.is_dir());
            if entry.path() == root.as_path() && is_dir {
                continue;
            }

            if let Some(regex) = &regex
                && is_file
            {
                let path = entry.into_path();
                self.grep_file(
                    &path,
                    regex,
                    &mut text_results,
                    cap,
                    deadline,
                    &mut timed_out,
                );
                if timed_out || text_results.len() >= cap {
                    break;
                }
            } else {
                let matches_pattern = match &overrides {
                    Some(overrides) => overrides.matched(entry.path(), is_dir).is_whitelist(),
                    None => true,
                };
                if !matches_pattern {
                    continue;
                }
                let modified = entry
                    .metadata()
                    .ok()
                    .and_then(|metadata| metadata.modified().ok())
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                if matches.len() >= FIND_LIMIT {
                    if matches
                        .peek()
                        .is_some_and(|Reverse((oldest, _))| modified.cmp(oldest).is_le())
                    {
                        matches_truncated = true;
                        continue;
                    }
                    matches.pop();
                    matches_truncated = true;
                }
                matches.push(Reverse((modified, entry.into_path())));
            }
        }

        let warning = |unit: &str| {
            format!(
                "[Warning: results were limited to {FIND_LIMIT} {unit} or 10 seconds. Please provide a more specific search pattern.]"
            )
        };

        if regex.is_some() {
            let truncated = timed_out || text_results.len() > FIND_LIMIT;
            text_results.truncate(FIND_LIMIT);
            if truncated {
                text_results.push(warning("matches"));
            }
            return ToolResult::Text(text_results.join("\n"));
        }

        let truncated = timed_out || matches_truncated;
        let mut newest = matches.into_vec();
        newest.sort_by_key(|item| Reverse(item.0.0));
        let mut results: Vec<String> = newest
            .into_iter()
            .map(|Reverse((_, path))| {
                path.strip_prefix(&self.proj_dir)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        if truncated {
            results.push(warning("entries"));
        }
        ToolResult::Text(results.join("\n"))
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

    fn grep_file(
        &self,
        path: &Path,
        regex: &Regex,
        results: &mut Vec<String>,
        cap: usize,
        deadline: Instant,
        timed_out: &mut bool,
    ) {
        let content = match std::fs::read_to_string(path) {
            Ok(c) => c,
            Err(_) => return,
        };
        for (line_num, line) in content.lines().enumerate() {
            if Instant::now() >= deadline {
                *timed_out = true;
                break;
            }
            if results.len() >= cap {
                break;
            }
            if regex.is_match(line) {
                let display_path = path.strip_prefix(&self.proj_dir).unwrap_or(path);
                results.push(format!(
                    "{}:{}: {}",
                    display_path.to_string_lossy(),
                    line_num + 1,
                    line.trim_start()
                ));
            }
        }
    }

    fn create_file_walker(
        path: &Path,
        pattern: Option<&str>,
    ) -> Result<(Walk, Option<Override>), ToolResult> {
        let overrides = if let Some(pattern) = pattern {
            let mut builder = OverrideBuilder::new(path);
            if let Err(e) = builder.add(pattern) {
                return Err(ToolResult::Error(format!("Error in glob pattern: {e}")));
            }
            match builder.build() {
                Ok(overrides) => Some(overrides),
                Err(e) => return Err(ToolResult::Error(format!("Error in glob pattern: {e}"))),
            }
        } else {
            None
        };

        let mut builder = WalkBuilder::new(path);
        if let Some(overrides) = &overrides {
            builder.overrides(overrides.clone());
        }
        Ok((
            builder
                .hidden(true)
                .git_ignore(true)
                .git_global(true)
                .git_exclude(true)
                .require_git(false)
                .follow_links(false)
                .build(),
            overrides,
        ))
    }
}
