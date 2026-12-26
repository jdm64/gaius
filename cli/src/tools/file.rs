/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::{
    diff_view::DiffView,
    tools::{
        engine::{ToolEngine, ToolResult},
        spec::ArgName,
    },
};
use serde_json::Value;
use std::io::{ErrorKind, Write};

impl ToolEngine {
    pub(super) fn read_tool(&self, args: &Value) -> ToolResult {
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

    pub(super) fn write_tool(&self, args: &Value) -> ToolResult {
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

    pub(super) fn edit_tool(&self, args: &Value) -> ToolResult {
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
}
