/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::{
    cancel_handle::CancelHandle,
    tools::{
        engine::{ToolEngine, ToolResult},
        spec::ArgName,
    },
};
use ignore::{
    Walk, WalkBuilder,
    overrides::{Override, OverrideBuilder},
};
use regex::Regex;
use serde_json::Value;
use std::{
    cmp::Reverse,
    collections::BinaryHeap,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

const FIND_LIMIT: usize = 100;
const FIND_TIMEOUT: Duration = Duration::from_secs(10);

impl ToolEngine {
    pub(super) async fn find_tool(
        &self,
        args: &Value,
        is_glob: bool,
        cancel: CancelHandle,
    ) -> ToolResult {
        let args = args.clone();
        let proj_dir = self.proj_dir.clone();
        tokio::task::spawn_blocking(move || {
            Self::find_tool_blocking(&proj_dir, &args, is_glob, &cancel)
        })
        .await
        .unwrap_or_else(|error| ToolResult::Error(format!("Find tool failed: {error}")))
    }

    fn find_tool_blocking(
        proj_dir: &Path,
        args: &Value,
        is_glob: bool,
        cancel: &CancelHandle,
    ) -> ToolResult {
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

        let root = Self::resolve_path_from(path_str, proj_dir);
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
            if cancel.is_cancel() {
                return ToolResult::Failure("Tool cancelled".to_string());
            }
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
                Self::grep_file(
                    proj_dir,
                    &path,
                    regex,
                    &mut text_results,
                    deadline,
                    cancel,
                    &mut timed_out,
                );
                if cancel.is_cancel() {
                    return ToolResult::Failure("Tool cancelled".to_string());
                }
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
                path.strip_prefix(proj_dir)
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

    fn grep_file(
        proj_dir: &Path,
        path: &Path,
        regex: &Regex,
        results: &mut Vec<String>,
        deadline: Instant,
        cancel: &CancelHandle,
        timed_out: &mut bool,
    ) {
        let content = match std::fs::read_to_string(path) {
            Ok(c) => c,
            Err(_) => return,
        };
        for (line_num, line) in content.lines().enumerate() {
            if cancel.is_cancel() {
                break;
            }
            if Instant::now() >= deadline {
                *timed_out = true;
                break;
            }
            if results.len() > FIND_LIMIT {
                break;
            }
            if regex.is_match(line) {
                let display_path = path.strip_prefix(proj_dir).unwrap_or(path);
                results.push(format!(
                    "{}:{}: {}",
                    display_path.to_string_lossy(),
                    line_num + 1,
                    line.trim_start()
                ));
            }
        }
    }

    pub(super) fn create_file_walker(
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
