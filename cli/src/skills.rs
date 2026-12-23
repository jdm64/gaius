/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::{config::Config, dirs::Dirs, input::picklist::PickListFilter};
use regex::Regex;
use std::{
    collections::HashMap,
    error::Error,
    path::{Path, PathBuf},
};

pub const SKILL_NAME_PATTERN: &str = r"^[a-z0-9]+(-[a-z0-9]+)*$";
const SKILL_NAME_MAX_LEN: usize = 64;
const DESCRIPTION_MAX_LEN: usize = 1024;

#[derive(Debug, Clone)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub ui_only: bool,
    pub path: PathBuf,
}

impl PickListFilter for Skill {
    fn matches_query(&self, query: &str) -> bool {
        query.is_empty()
            || self.name.to_lowercase().contains(query)
            || self.description.to_lowercase().contains(query)
    }
}

#[derive(Debug, Clone, Default)]
pub struct SkillRepo {
    skills: HashMap<String, Skill>,
    workspace: Option<PathBuf>,
}

impl SkillRepo {
    pub fn load(workspace: &Path, config: &Config) -> Result<Self, Box<dyn Error>> {
        let mut dirs = Dirs::skills_dir()?;
        for dir in &config.skills_config().global_dirs {
            match resolve_global_dir(dir) {
                Ok(path) => dirs.push(path),
                Err(err) => eprintln!(
                    "Warning: Invalid global skills directory '{}': {}",
                    dir, err
                ),
            }
        }
        dirs.push(workspace.join(".agents/skills"));
        for dir in &config.skills_config().project_dirs {
            let path = Path::new(dir);
            if path.is_absolute() {
                eprintln!(
                    "Warning: Invalid project skills directory '{}': path must be relative to the workspace",
                    dir
                );
                continue;
            }
            dirs.push(workspace.join(path));
        }

        let mut repo = Self {
            workspace: Some(workspace.to_path_buf()),
            ..Self::default()
        };
        let name_regex = Regex::new(SKILL_NAME_PATTERN)?;
        for skills_dir in dirs {
            Self::load_dir(&mut repo, &skills_dir, &name_regex);
        }
        Ok(repo)
    }

    pub fn needs_reload(&self, workspace: &Path) -> bool {
        self.workspace.as_deref() != Some(workspace)
    }

    pub fn has(&self, name: &str) -> bool {
        self.skills.contains_key(name)
    }

    pub fn get(&self, name: &str) -> Option<&Skill> {
        self.skills.get(name)
    }

    fn load_dir(repo: &mut Self, skills_dir: &Path, name_regex: &Regex) {
        let entries = match std::fs::read_dir(skills_dir) {
            Ok(entries) => entries,
            Err(_) => return,
        };

        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let dir_name = match path.file_name().and_then(|n| n.to_str()) {
                Some(name) => name.to_string(),
                None => continue,
            };
            let skill_file = path.join("SKILL.md");
            if !skill_file.exists() {
                eprintln!(
                    "Warning: Directory '{}' in skills/ does not contain SKILL.md, skipping",
                    dir_name
                );
                continue;
            }
            match Self::parse_skill_file(&skill_file, name_regex) {
                Ok(skill) => {
                    if skill.name != dir_name {
                        eprintln!(
                            "Warning: Skill name '{}' does not match directory name '{}', skipping",
                            skill.name, dir_name
                        );
                        continue;
                    }
                    repo.skills.insert(skill.name.clone(), skill);
                }
                Err(e) => eprintln!(
                    "Warning: Failed to parse skill in '{}': {}",
                    path.display(),
                    e
                ),
            }
        }
    }

    /// Load the body only when a skill is requested by the tool engine.
    pub fn load_body(&self, name: &str) -> Result<String, Box<dyn Error>> {
        let skill = self
            .skills
            .get(name)
            .ok_or_else(|| format!("Skill '{}' not found", name))?;
        let content = std::fs::read_to_string(skill.path.join("SKILL.md"))?;
        let trimmed = content.trim();
        let rest = trimmed
            .strip_prefix("---")
            .ok_or("Missing YAML frontmatter (file must start with ---)")?;
        let end_idx = rest.find("\n---").ok_or("Unclosed YAML frontmatter")?;
        Ok(rest[end_idx + 4..].trim().to_string())
    }

    /// Load a text resource from within a skill directory.
    pub fn load_resource(&self, name: &str, resource_path: &str) -> Result<String, Box<dyn Error>> {
        let skill = self
            .skills
            .get(name)
            .ok_or_else(|| format!("Skill '{}' not found", name))?;
        let resource_path = Path::new(resource_path);
        if resource_path.as_os_str().is_empty()
            || resource_path.is_absolute()
            || resource_path
                .components()
                .any(|component| !matches!(component, std::path::Component::Normal(_)))
        {
            return Err("Resource path must be a relative path within the skill directory".into());
        }

        let skill_dir = skill.path.canonicalize()?;
        let path = skill.path.join(resource_path).canonicalize()?;
        if !path.starts_with(&skill_dir) {
            return Err("Resource path must stay within the skill directory".into());
        }
        Ok(std::fs::read_to_string(path)?)
    }

    pub fn sys_prompt(&self) -> Option<String> {
        let mut sorted_skills: Vec<&Skill> = self
            .skills
            .values()
            .filter(|skill| !skill.ui_only)
            .collect();
        if sorted_skills.is_empty() {
            return None;
        }
        let mut lines = vec!["## Skills".to_string()];
        sorted_skills.sort_by_key(|s| &s.name);
        for skill in sorted_skills {
            lines.push(format!("- {}: {}", skill.name, skill.description));
        }
        Some(lines.join("\n"))
    }

    /// Parse and validate only the frontmatter; the body is not retained.
    pub fn parse_skill_file(path: &Path, name_regex: &Regex) -> Result<Skill, Box<dyn Error>> {
        let content = std::fs::read_to_string(path)?;
        let trimmed = content.trim();
        if !trimmed.starts_with("---") {
            return Err("Missing YAML frontmatter (file must start with ---)".into());
        }
        let rest = &trimmed[3..];
        let end_idx = rest.find("\n---").ok_or("Unclosed YAML frontmatter")?;
        let frontmatter = rest[..end_idx].trim();
        let mut name = None;
        let mut description = None;
        let mut ui_only = false;
        for line in frontmatter.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let (key, value) = match line.split_once(':') {
                Some((k, v)) => (k.trim(), v.trim()),
                None => continue,
            };
            match key {
                "name" => name = Some(value.to_string()),
                "description" => description = Some(value.to_string()),
                "ui-only" => {
                    ui_only = value.parse::<bool>().map_err(|_| {
                        format!(
                            "Invalid 'ui-only' value '{}': expected true or false",
                            value
                        )
                    })?;
                }
                _ => {}
            }
        }
        let name = name.ok_or("Missing 'name' field in frontmatter")?;
        let description = description.ok_or("Missing 'description' field in frontmatter")?;
        if name.is_empty() || name.len() > SKILL_NAME_MAX_LEN {
            return Err(format!(
                "Skill name must be 1-{} characters, got '{}' (len={})",
                SKILL_NAME_MAX_LEN,
                name,
                name.len()
            )
            .into());
        }
        if !name_regex.is_match(&name) {
            return Err(format!("Invalid skill name '{}': must be lowercase alphanumeric with single hyphen separators", name).into());
        }
        if description.is_empty() || description.len() > DESCRIPTION_MAX_LEN {
            return Err(format!(
                "Description must be 1-{} characters, got '{}' (len={})",
                DESCRIPTION_MAX_LEN,
                description,
                description.len()
            )
            .into());
        }
        Ok(Skill {
            name,
            description,
            ui_only,
            path: path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf(),
        })
    }

    pub fn is_empty(&self) -> bool {
        self.skills.is_empty()
    }

    pub fn len(&self) -> usize {
        self.skills.len()
    }

    pub fn insert(&mut self, skill: Skill) {
        self.skills.insert(skill.name.clone(), skill);
    }

    pub fn replace(&mut self, skills: Vec<Skill>) {
        self.skills = skills
            .into_iter()
            .map(|skill| (skill.name.clone(), skill))
            .collect();
    }

    pub fn list(&self) -> Vec<Skill> {
        let mut skills: Vec<Skill> = self.skills.values().cloned().collect();
        skills.sort_by(|a, b| a.name.cmp(&b.name));
        skills
    }

    pub fn list_descriptions(&self) -> Vec<(&String, &String)> {
        let mut list: Vec<_> = self
            .skills
            .iter()
            .map(|(name, skill)| (name, &skill.description))
            .collect();
        list.sort_by_key(|(name, _)| *name);
        list
    }
}

fn resolve_global_dir(dir: &str) -> Result<PathBuf, Box<dyn Error>> {
    if let Some(rest) = dir.strip_prefix('~') {
        let home = dirs::home_dir().ok_or("unable to find home directory")?;
        return Ok(home.join(rest.strip_prefix('/').unwrap_or(rest)));
    }
    let path = PathBuf::from(dir);
    if !path.is_absolute() {
        return Err("path must be absolute or start with '~'".into());
    }
    Ok(path)
}
