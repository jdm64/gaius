/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use genai::chat::Tool;
use serde_json::{Value, json};

#[allow(non_upper_case_globals)]
pub struct ArgName;

#[allow(non_upper_case_globals)]
impl ArgName {
    pub const Command: &'static str = "command";
    pub const Content: &'static str = "content";
    pub const FilePath: &'static str = "file_path";
    pub const FilePattern: &'static str = "file_pattern";
    pub const TextPattern: &'static str = "text_pattern";
    pub const MaxLines: &'static str = "max_lines";
    pub const MaxResults: &'static str = "max_results";
    pub const Name: &'static str = "name";
    pub const NewString: &'static str = "new_string";
    pub const OldString: &'static str = "old_string";
    pub const Options: &'static str = "options";
    pub const Overwrite: &'static str = "overwrite";
    pub const Path: &'static str = "path";
    pub const Plan: &'static str = "plan";
    pub const Query: &'static str = "query";
    pub const ResourcePath: &'static str = "resource_path";
    pub const Question: &'static str = "question";
    pub const ReplaceAll: &'static str = "replace_all";
    pub const StartLine: &'static str = "start_line";
    pub const Url: &'static str = "url";
}

const FILE_PATH_DESC: &str = "Workspace relative or absolute file path";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolName {
    Read,
    Write,
    Edit,
    Bash,
    Glob,
    Grep,
    Ask,
    Plan,
    Skill,
    WebFetch,
    WebSearch,
}

impl ToolName {
    pub const ALL: [ToolName; 11] = [
        ToolName::Read,
        ToolName::Write,
        ToolName::Edit,
        ToolName::Bash,
        ToolName::Glob,
        ToolName::Grep,
        ToolName::Ask,
        ToolName::Plan,
        ToolName::Skill,
        ToolName::WebFetch,
        ToolName::WebSearch,
    ];

    pub fn name(self) -> String {
        self.as_str().to_string()
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ToolName::Read => "read",
            ToolName::Write => "write",
            ToolName::Edit => "edit",
            ToolName::Bash => "bash",
            ToolName::Glob => "glob",
            ToolName::Grep => "grep",
            ToolName::Ask => "ask",
            ToolName::Plan => "plan",
            ToolName::Skill => "skill",
            ToolName::WebFetch => "webfetch",
            ToolName::WebSearch => "websearch",
        }
    }

    pub fn from_name(name: &str) -> Option<ToolName> {
        ToolName::ALL
            .iter()
            .copied()
            .find(|tool| tool.as_str() == name)
    }

    pub fn display_fields(self) -> &'static [&'static str] {
        match self {
            ToolName::Read => &[ArgName::FilePath, ArgName::StartLine, ArgName::MaxLines],
            ToolName::Write => &[ArgName::FilePath, ArgName::Overwrite],
            ToolName::Edit => &[ArgName::FilePath],
            ToolName::Bash => &[ArgName::Command],
            ToolName::Glob => &[ArgName::Path, ArgName::FilePattern],
            ToolName::Grep => &[ArgName::Path, ArgName::FilePattern, ArgName::TextPattern],
            ToolName::Ask => &[ArgName::Question],
            ToolName::Plan => &[],
            ToolName::Skill => &[ArgName::Name, ArgName::ResourcePath],
            ToolName::WebFetch => &[ArgName::Url],
            ToolName::WebSearch => &[ArgName::Query],
        }
    }

    pub fn desc(name: Option<ToolName>, args: &Value) -> String {
        name.map_or_else(String::new, |tool| {
            Self::arguments_json_fields(args, tool.display_fields())
        })
    }

    fn arguments_json_fields(args: &Value, fields: &[&str]) -> String {
        fields
            .iter()
            .filter_map(|&f| {
                args.get(f).and_then(|v| {
                    if v.is_string() {
                        v.as_str().map(|s| s.to_string())
                    } else {
                        Some(v.to_string())
                    }
                })
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn genai_tool(self) -> Tool {
        match self {
            ToolName::Read => Tool::new(self.as_str())
                .with_description(format!("Read workspace file; Requires {}", ArgName::FilePath))
                .with_schema(json!({
                    "type": "object",
                    "properties": {
                        ArgName::FilePath: {
                            "type": "string",
                            "description": FILE_PATH_DESC
                        },
                        ArgName::StartLine: {
                            "type": "integer",
                            "description": "First 1-based line to read (default: 1)"
                        },
                        ArgName::MaxLines: {
                            "type": "integer",
                            "minimum": 0,
                            "description": "Maximum number of lines to read (default: 0, no limit)"
                        }
                    },
                    "required": [ArgName::FilePath]
                })),
            ToolName::Edit => Tool::new(self.as_str())
                .with_description("Replace exact text in a file")
                .with_schema(json!({
                    "type": "object",
                    "properties": {
                        ArgName::FilePath: {
                            "type": "string",
                            "description": FILE_PATH_DESC
                        },
                        ArgName::OldString: {
                            "type": "string",
                            "description": "Exact text to match including whitespace"
                        },
                        ArgName::NewString: {
                            "type": "string",
                            "description": "Replacement text"
                        },
                        ArgName::ReplaceAll: {
                            "type": "boolean",
                            "description": "Replace every occurrence instead of requiring a unique match (default: false)"
                        }
                    },
                    "required": [ArgName::FilePath, ArgName::OldString, ArgName::NewString]
                })),
            ToolName::Write => Tool::new(self.as_str())
                .with_description(format!("Create or replace file; Requires {}=true to replace existing file", ArgName::Overwrite))
                .with_schema(json!({
                    "type": "object",
                    "properties": {
                        ArgName::FilePath: {
                            "type": "string",
                            "description": FILE_PATH_DESC
                        },
                        ArgName::Content: {
                            "type": "string",
                            "description": "Contents to write to the file"
                        },
                        ArgName::Overwrite: {
                            "type": "boolean",
                            "description": "Overwrite if it exists (default: false)"
                        }
                    },
                    "required": [ArgName::FilePath, ArgName::Content]
                })),
            ToolName::Bash => Tool::new(self.as_str())
                .with_description("Execute shell command in current workspace")
                .with_schema(json!({
                    "type": "object",
                    "properties": {
                        ArgName::Command: {
                            "type": "string",
                            "description": "Shell command string to run"
                        }
                    },
                    "required": [ArgName::Command]
                })),
            ToolName::Glob => Tool::new(self.as_str())
                .with_description(format!("Find files matching glob; Requires {}", ArgName::FilePattern))
                .with_schema(json!({
                    "type": "object",
                    "properties": {
                        ArgName::Path: {
                            "type": "string",
                            "description": "Directory to search in (default: current workspace)"
                        },
                        ArgName::FilePattern: {
                            "type": "string",
                            "description": "Glob pattern for file or directory names (e.g. '**/*.rs')"
                        },
                    },
                    "required": [ArgName::FilePattern]
                })),
            ToolName::Grep => Tool::new(self.as_str())
                .with_description(format!("Search file contents with regular expression; Requires {}", ArgName::TextPattern))
                .with_schema(json!({
                    "type": "object",
                    "properties": {
                        ArgName::Path: {
                            "type": "string",
                            "description": "File or directory to search (default: current workspace)"
                        },
                        ArgName::FilePattern: {
                            "type": "string",
                            "description": "Glob pattern for file or directory names (e.g. '**/*.rs')"
                        },
                        ArgName::TextPattern: {
                            "type": "string",
                            "description": "Regular expression to search file contents"
                        }
                    },
                    "required": [ArgName::TextPattern]
                })),
            ToolName::Skill => Tool::new(self.as_str())
                .with_description("Load skill instructions")
                .with_schema(json!({
                    "type": "object",
                    "properties": {
                        ArgName::Name: {
                            "type": "string",
                            "description": "Name of skill to load"
                        },
                        ArgName::ResourcePath: {
                            "type": "string",
                            "description": "Optional path of a resource file within the skill directory; defaults to SKILL.md"
                        }
                    },
                    "required": [ArgName::Name],
                })),
            ToolName::Ask => Tool::new(self.as_str())
                .with_description("Ask user a question, optionally with choices")
                .with_schema(json!({
                    "type": "object",
                    "properties": {
                        ArgName::Question: {
                            "type": "string",
                            "description": "Question to ask"
                        },
                        ArgName::Options: {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "List of choices"
                        }
                    },
                    "required": [ArgName::Question]
                })),
            ToolName::Plan => Tool::new(self.as_str())
                .with_description("Create or update task plan")
                .with_schema(json!({
                    "type": "object",
                    "properties": {
                        ArgName::Plan: {
                            "type": "string",
                            "description": "Plan text"
                        }
                    },
                    "required": [ArgName::Plan],
                })),
            ToolName::WebFetch => Tool::new(self.as_str())
                .with_description("Fetch URL as Markdown")
                .with_schema(json!({
                    "type": "object",
                    "properties": {
                        ArgName::Url: {
                            "type": "string",
                            "description": "HTTP or HTTPS URL"
                        },
                    },
                    "required": [ArgName::Url]
                })),
            ToolName::WebSearch => Tool::new(self.as_str())
                .with_description("Search the web and return ranked results")
                .with_schema(json!({
                    "type": "object",
                    "properties": {
                        ArgName::Query: {
                            "type": "string",
                            "description": "Search terms or question"
                        },
                        ArgName::MaxResults: {
                            "type": "integer",
                            "description": "Result limit (default: 5)",
                            "minimum": 1
                        }
                    },
                    "required": [ArgName::Query]
                })),
        }
    }
}
