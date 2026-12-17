/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::{
    agents::Agents,
    auth::{handle::OAuthHandle, spec::OAuthKind},
    cli_prompt::CliPrompt,
    dirs::Dirs,
    providers::ProviderDef,
};
use genai::adapter::AdapterKind;
use serde::{Deserialize, Serialize};
use std::error::Error;
use url::Url;

const fn default_tool_max_output() -> usize {
    30_000
}
const fn default_tool_max_output_split() -> usize {
    60
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    provider: Vec<ProviderConfig>,
    #[serde(default)]
    model: Vec<ModelConfig>,
    #[serde(skip)]
    agents: Agents,
    #[serde(default)]
    tools: ToolsConfig,
    #[serde(default)]
    skills: SkillsConfig,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub name: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelConfig {
    pub name: String,
    pub provider: String,
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolsConfig {
    #[serde(default = "default_tool_max_output")]
    pub max_output: usize,
    #[serde(default = "default_tool_max_output_split")]
    pub max_output_split: usize,
}

impl Default for ToolsConfig {
    fn default() -> Self {
        Self {
            max_output: default_tool_max_output(),
            max_output_split: default_tool_max_output_split(),
        }
    }
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
pub struct SkillsConfig {
    #[serde(default)]
    pub global_dirs: Vec<String>,
    #[serde(default)]
    pub project_dirs: Vec<String>,
}

pub struct ConfiguredModel {
    pub provider: ProviderConfig,
    pub model: ModelConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self::new()
    }
}

impl Config {
    pub fn new() -> Config {
        Self {
            provider: vec![],
            model: vec![],
            agents: Agents::default(),
            tools: ToolsConfig::default(),
            skills: SkillsConfig::default(),
        }
    }

    pub async fn load(&mut self, run_setup: bool) -> Result<(), Box<dyn Error>> {
        let path = Dirs::config_file()?;
        if path.exists() {
            let contents = std::fs::read_to_string(&path)?;
            *self = toml::from_str(&contents)?;
            self.agents = Agents::load(&Dirs::config_dir()?)?;
            return Ok(());
        }

        if run_setup {
            let path = Dirs::config_file()?;
            println!("Config file missing: {}\nStarting setup...", path.display());
            self.setup().await?;
        }
        Ok(())
    }

    pub async fn setup(&mut self) -> Result<(), Box<dyn Error>> {
        println!("\n\nWelcome to Gaius config file setup.\nAn LLM provider needs to be added.\n");

        loop {
            let mut kind = CliPrompt::get_input(
                "Provider Kind (blank = OpenAI compatible; codex or grok = Codex/Grok subscriptions):\n> ",
            )?;
            kind = if kind.is_empty() {
                "openai".to_string()
            } else {
                kind
            };

            let sub = OAuthKind::from_lower_str(&kind);
            if sub.is_none() && AdapterKind::from_lower_str(&kind).is_none() {
                eprintln!("Invalid provider kind: {}", kind);
                continue;
            }

            let (name, url, key) = if let Some(sub) = sub {
                let spec = sub.spec();
                match OAuthHandle::get(sub).map(|auth| auth.is_logged_in()) {
                    Ok(true) => {}
                    Ok(false) => eprintln!(
                        "Not logged in to {} yet. Run 'gaius login {}' first.",
                        spec.display, spec.id
                    ),
                    Err(err) => eprintln!(
                        "Could not read the saved {} login ({err}). \
                         Run 'gaius login {}' to sign in again.",
                        spec.display, spec.id
                    ),
                }

                (spec.display.to_string(), String::new(), String::new())
            } else {
                let url = CliPrompt::get_input("\nProvider URL:\n> ")?;
                let key = CliPrompt::get_input("\nProvider API Key:\n> ")?;
                let name =
                    match Url::parse(&url).map(|u| u.host_str().unwrap_or("default").to_string()) {
                        Ok(name) => name,
                        Err(_) => "default".to_string(),
                    };

                (name, url, key)
            };

            let provider_config = ProviderConfig {
                name,
                kind,
                url,
                key,
            };
            if let Err(err) = ProviderDef::new(&provider_config) {
                eprintln!("Error: {}", err);
                continue;
            }

            let config = Config {
                provider: vec![provider_config],
                agents: Agents::load(&Dirs::config_dir()?)?,
                ..Default::default()
            };
            let path = Dirs::config_file()?;
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&path, toml::to_string_pretty(&config)?)?;
            *self = config;

            println!("\nConfig file written to: {}", path.display());
            return Ok(());
        }
    }

    pub fn configured_models(&self) -> Vec<ConfiguredModel> {
        self.model
            .iter()
            .filter_map(|model| {
                let provider = match self
                    .provider
                    .iter()
                    .find(|provider| provider.name == model.provider)
                {
                    Some(provider) => provider,
                    None => {
                        eprintln!(
                            "Model '{}' references missing provider '{}'.",
                            model.name, model.provider
                        );
                        return None;
                    }
                };

                Some(ConfiguredModel {
                    provider: provider.clone(),
                    model: model.clone(),
                })
            })
            .collect()
    }

    pub fn configured_model(&self, name: &str) -> Option<ConfiguredModel> {
        self.configured_models()
            .into_iter()
            .find(|configured| configured.model.name == name)
    }

    pub fn providers(&self) -> &[ProviderConfig] {
        &self.provider
    }

    pub fn add_provider(&mut self, provider: ProviderConfig) -> Result<(), Box<dyn Error>> {
        provider.validate(self)?;
        self.provider.push(provider);
        self.save()
    }

    pub fn ensure_oauth_provider(&mut self, kind: OAuthKind) -> Result<(), Box<dyn Error>> {
        if self
            .provider
            .iter()
            .any(|provider| OAuthKind::from_lower_str(&provider.kind) == Some(kind))
        {
            return Ok(());
        }

        let spec = kind.spec();
        let mut name = spec.display.to_string();
        let mut suffix = 2;
        while self.provider.iter().any(|provider| provider.name == name) {
            name = format!("{} {}", spec.display, suffix);
            suffix += 1;
        }

        self.add_provider(ProviderConfig {
            name,
            kind: kind.id().to_string(),
            url: String::new(),
            key: String::new(),
        })
    }

    fn save(&self) -> Result<(), Box<dyn Error>> {
        let path = Dirs::config_file()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, toml::to_string_pretty(self)?)?;
        Ok(())
    }

    pub fn agents(&self) -> &Agents {
        &self.agents
    }

    pub fn tools_config(&self) -> &ToolsConfig {
        &self.tools
    }

    pub fn skills_config(&self) -> &SkillsConfig {
        &self.skills
    }
}

impl ProviderConfig {
    pub fn validate(&self, config: &Config) -> Result<(), Box<dyn Error>> {
        if self.name.trim().is_empty() {
            return Err("Provider name cannot be empty".into());
        }
        if config.provider.iter().any(|p| p.name == self.name) {
            return Err(format!("Provider '{}' already exists", self.name).into());
        }
        if OAuthKind::from_lower_str(&self.kind).is_some() {
            return Ok(());
        }

        let Some(kind) = AdapterKind::from_lower_str(&self.kind.to_lowercase()) else {
            return Err(format!("Invalid provider kind: {}", self.kind).into());
        };

        Url::parse(&self.url)?;
        match kind {
            AdapterKind::Ollama => {}
            _ => {
                if self.key.trim().is_empty() {
                    return Err("Provider key cannot be empty".into());
                }
            }
        }

        Ok(())
    }
}
