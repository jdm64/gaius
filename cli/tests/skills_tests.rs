use gaius::{
    config::Config,
    dirs::Dirs,
    skills::{SKILL_NAME_PATTERN, Skill, SkillRepo},
};
use regex::Regex;
use std::{
    env,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicUsize, Ordering},
    },
};

fn test_skills_dir() -> PathBuf {
    let tid = std::thread::current().id();
    let dir = std::env::temp_dir().join(format!(
        "gaius-skills-test-{}-{:?}",
        std::process::id(),
        tid
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("skills")).unwrap();
    dir
}

fn cleanup_test_dir(dir: &Path) {
    let _ = fs::remove_dir_all(dir);
}

static ENV_LOCK: Mutex<()> = Mutex::new(());
static TEMP_DIR_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Isolate the directories `Dirs` derives from the environment so default
/// global skill locations can be exercised without touching the real home.
struct TempHome {
    path: PathBuf,
    previous: Vec<(&'static str, Option<OsString>)>,
    _lock: MutexGuard<'static, ()>,
}

impl TempHome {
    fn new() -> Self {
        let lock = ENV_LOCK.lock().unwrap_or_else(|err| err.into_inner());
        let path = fresh_temp_dir("home");

        // XDG variables take precedence over HOME, so clear them too.
        const VARS: [&str; 4] = ["HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME"];
        let previous: Vec<_> = VARS.iter().map(|var| (*var, env::var_os(var))).collect();
        unsafe {
            env::set_var("HOME", &path);
            for var in &VARS[1..] {
                env::remove_var(var);
            }
        }

        Self {
            path,
            previous,
            _lock: lock,
        }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        for (var, value) in self.previous.drain(..) {
            unsafe {
                match value {
                    Some(value) => env::set_var(var, value),
                    None => env::remove_var(var),
                }
            }
        }
        cleanup_test_dir(&self.path);
    }
}

fn fresh_temp_dir(label: &str) -> PathBuf {
    let dir = env::temp_dir().join(format!(
        "gaius-skills-{}-{}-{}",
        label,
        std::process::id(),
        TEMP_DIR_COUNT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_skill_with_body(dir: &Path, name: &str, description: &str, body: &str) {
    let skill_dir = dir.join(name);
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {description}\n---\n\n{body}"),
    )
    .unwrap();
}

fn write_skill(dir: &Path, name: &str, description: &str) {
    write_skill_with_body(dir, name, description, &format!("Body of {name}."));
}

fn config_with_skill_dirs(global_dirs: &[&str], project_dirs: &[&str]) -> Config {
    let toml_array = |values: &[&str]| {
        values
            .iter()
            .map(|value| {
                let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
                format!("\"{escaped}\"")
            })
            .collect::<Vec<_>>()
            .join(", ")
    };

    toml::from_str(&format!(
        "[skills]\nglobal_dirs = [{}]\nproject_dirs = [{}]\n",
        toml_array(global_dirs),
        toml_array(project_dirs)
    ))
    .unwrap()
}

#[test]
fn test_parse_valid_skill() {
    let dir = test_skills_dir();
    let skill_dir = dir.join("skills").join("my-skill");
    fs::create_dir_all(&skill_dir).unwrap();

    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: my-skill\ndescription: A test skill\n---\n\nSkill body content here.",
    )
    .unwrap();

    let name_regex = Regex::new(SKILL_NAME_PATTERN).unwrap();
    let skill = SkillRepo::parse_skill_file(&skill_dir.join("SKILL.md"), &name_regex).unwrap();

    assert_eq!(skill.name, "my-skill");
    assert_eq!(skill.description, "A test skill");
    assert!(!skill.ui_only);
    assert_eq!(skill.path, skill_dir);

    cleanup_test_dir(&dir);
}

#[test]
fn test_parse_skill_invalid_name() {
    let dir = test_skills_dir();
    let skill_dir = dir.join("skills").join("bad-name");
    fs::create_dir_all(&skill_dir).unwrap();

    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: Bad-Name\ndescription: A test skill\n---\n\nBody.",
    )
    .unwrap();

    let name_regex = Regex::new(SKILL_NAME_PATTERN).unwrap();
    let result = SkillRepo::parse_skill_file(&skill_dir.join("SKILL.md"), &name_regex);

    match &result {
        Ok(skill) => panic!(
            "Expected error but got skill name='{}', description='{}'",
            skill.name, skill.description
        ),
        Err(e) => {
            let msg = e.to_string();
            assert!(
                msg.contains("Invalid skill name"),
                "Error message doesn't contain 'Invalid skill name': {}",
                msg
            );
        }
    }

    cleanup_test_dir(&dir);
}

#[test]
fn test_parse_skill_missing_fields() {
    let dir = test_skills_dir();
    let skill_dir = dir.join("skills").join("incomplete");
    fs::create_dir_all(&skill_dir).unwrap();

    // Missing description
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: incomplete\n---\n\nBody.",
    )
    .unwrap();

    let name_regex = Regex::new(SKILL_NAME_PATTERN).unwrap();
    let result = SkillRepo::parse_skill_file(&skill_dir.join("SKILL.md"), &name_regex);

    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("Missing 'description'")
    );

    cleanup_test_dir(&dir);
}

#[test]
fn test_skill_repo_find_loads_body_on_demand() {
    let dir = test_skills_dir();
    let skill_dir = dir.join("test");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: test\ndescription: A test skill\n---\n\nTest body",
    )
    .unwrap();
    let mut repo = SkillRepo::default();
    repo.insert(Skill {
        name: "test".to_string(),
        description: "A test skill".to_string(),
        ui_only: false,
        path: skill_dir,
    });
    assert_eq!(repo.load_body("test").unwrap(), "Test body");
    assert!(repo.load_body("nonexistent").is_err());
    cleanup_test_dir(&dir);
}

#[test]
fn test_skill_repo_load_resource() {
    let dir = test_skills_dir();
    let skill_dir = dir.join("test");
    fs::create_dir_all(skill_dir.join("script")).unwrap();
    fs::write(skill_dir.join("script/run.sh"), "#!/bin/sh\\necho hello\\n").unwrap();
    let mut repo = SkillRepo::default();
    repo.insert(Skill {
        name: "test".to_string(),
        description: "A test skill".to_string(),
        ui_only: false,
        path: skill_dir,
    });

    assert_eq!(
        repo.load_resource("test", "script/run.sh").unwrap(),
        "#!/bin/sh\\necho hello\\n"
    );
    assert!(repo.load_resource("test", "../outside").is_err());
    assert!(repo.load_resource("missing", "script/run.sh").is_err());
    cleanup_test_dir(&dir);
}

#[test]
fn test_skill_repo_sys_prompt() {
    let mut repo = SkillRepo::default();
    repo.insert(Skill {
        name: "alpha".to_string(),
        description: "Alpha skill".to_string(),
        ui_only: false,
        path: Default::default(),
    });
    repo.insert(Skill {
        name: "beta".to_string(),
        description: "Beta skill".to_string(),
        ui_only: false,
        path: Default::default(),
    });

    let prompt = repo.sys_prompt().unwrap();
    assert!(prompt.contains("## Skills"));
    assert!(prompt.contains("- alpha: Alpha skill"));
    assert!(prompt.contains("- beta: Beta skill"));

    // Verify sorted order
    let alpha_pos = prompt.find("alpha").unwrap();
    let beta_pos = prompt.find("beta").unwrap();
    assert!(alpha_pos < beta_pos);
}

#[test]
fn test_ui_only_skills_are_excluded_from_system_prompt() {
    let dir = fresh_temp_dir("ui-only");
    let skill_dir = dir.join("ui-helper");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: ui-helper\ndescription: UI-only helper\nui-only: true\n---\n\nBody.",
    )
    .unwrap();

    let name_regex = Regex::new(SKILL_NAME_PATTERN).unwrap();
    let skill = SkillRepo::parse_skill_file(&skill_dir.join("SKILL.md"), &name_regex).unwrap();
    assert!(skill.ui_only);

    let mut repo = SkillRepo::default();
    repo.insert(skill);
    assert!(repo.sys_prompt().is_none());

    repo.insert(Skill {
        name: "agent-skill".into(),
        description: "skill for the agent".into(),
        ui_only: false,
        path: PathBuf::new(),
    });
    assert_eq!(
        "## Skills\n- agent-skill: skill for the agent",
        repo.sys_prompt().unwrap()
    );

    cleanup_test_dir(&dir);
}

#[test]
fn test_skill_repo_empty() {
    let repo = SkillRepo::default();
    assert!(repo.is_empty());
    assert_eq!(repo.len(), 0);
    assert!(repo.sys_prompt().is_none());
}

#[test]
fn test_name_validation_patterns() {
    let name_regex = Regex::new(SKILL_NAME_PATTERN).unwrap();

    // Valid names
    assert!(name_regex.is_match("a"));
    assert!(name_regex.is_match("hello"));
    assert!(name_regex.is_match("my-skill"));
    assert!(name_regex.is_match("my-cool-skill"));
    assert!(name_regex.is_match("skill123"));
    assert!(name_regex.is_match("a1b2c3"));
    assert!(name_regex.is_match("123"));
    assert!(name_regex.is_match("a-b"));

    // Invalid names
    assert!(!name_regex.is_match("")); // empty
    assert!(!name_regex.is_match("Hello")); // uppercase
    assert!(!name_regex.is_match("-skill")); // leading hyphen
    assert!(!name_regex.is_match("skill-")); // trailing hyphen
    assert!(!name_regex.is_match("my--skill")); // consecutive hyphens
    assert!(!name_regex.is_match("my_skill")); // underscore
    assert!(!name_regex.is_match("my skill")); // space
    assert!(!name_regex.is_match("my.skill")); // period
}

#[test]
fn test_load_skills_from_default_locations() {
    let home = TempHome::new();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();

    let gaius_dir = Dirs::config_dir().unwrap().join("skills");
    let agent_home_dir = home.path().join(".agents/skills");
    let agent_project_dir = workspace.join(".agents/skills");

    assert_eq!(
        Dirs::skills_dir().unwrap(),
        vec![gaius_dir.clone(), agent_home_dir.clone()]
    );

    write_skill(&gaius_dir, "gaius-global", "from gaius config dir");
    write_skill(&agent_home_dir, "agent-global", "from home agents dir");
    write_skill(
        &agent_project_dir,
        "agent-project",
        "from workspace agents dir",
    );

    let repo = SkillRepo::load(&workspace, &Config::new()).unwrap();

    assert_eq!(repo.len(), 3);
    assert_eq!(
        repo.load_body("gaius-global").unwrap(),
        "Body of gaius-global."
    );
    assert_eq!(
        repo.load_body("agent-global").unwrap(),
        "Body of agent-global."
    );
    assert_eq!(
        repo.load_body("agent-project").unwrap(),
        "Body of agent-project."
    );
}

#[test]
fn test_load_skills_from_configured_global_dirs() {
    let home = TempHome::new();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();

    let absolute_dir = home.path().join("custom/skills");
    let tilde_dir = home.path().join(".claude/skills");
    let relative_dir = workspace.join("relative/skills");
    write_skill(&absolute_dir, "absolute-global", "from absolute global dir");
    write_skill(&tilde_dir, "tilde-global", "from tilde global dir");
    write_skill(
        &relative_dir,
        "relative-global",
        "relative global dirs are invalid",
    );

    let absolute = absolute_dir.to_string_lossy().into_owned();
    let config = config_with_skill_dirs(&[&absolute, "~/.claude/skills", "relative/skills"], &[]);

    let repo = SkillRepo::load(&workspace, &config).unwrap();

    assert_eq!(repo.len(), 2);
    assert_eq!(
        repo.load_body("absolute-global").unwrap(),
        "Body of absolute-global."
    );
    assert_eq!(
        repo.load_body("tilde-global").unwrap(),
        "Body of tilde-global."
    );
    assert!(repo.load_body("relative-global").is_err());
}

#[test]
fn test_load_skills_from_configured_project_dirs() {
    let workspace = fresh_temp_dir("project-dirs");
    let claude_dir = workspace.join(".claude/skills");
    let absolute_dir = workspace.join("absolute/skills");

    write_skill(
        &workspace.join(".agents/skills"),
        "agents-project",
        "from default project dir",
    );
    write_skill(&claude_dir, "claude-project", "from configured project dir");
    write_skill(
        &absolute_dir,
        "absolute-project",
        "absolute project dirs are invalid",
    );

    let absolute = absolute_dir.to_string_lossy().into_owned();
    let config = config_with_skill_dirs(&[], &[".claude/skills", &absolute]);
    let repo = SkillRepo::load(&workspace, &config).unwrap();

    assert_eq!(
        repo.load_body("agents-project").unwrap(),
        "Body of agents-project."
    );
    assert_eq!(
        repo.load_body("claude-project").unwrap(),
        "Body of claude-project."
    );
    assert!(repo.load_body("absolute-project").is_err());

    cleanup_test_dir(&workspace);
}

#[test]
fn test_project_skills_override_global_skills() {
    let home = TempHome::new();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();

    let global_dir = home.path().join("custom/skills");
    write_skill_with_body(
        &global_dir,
        "shared-skill",
        "global description",
        "global body",
    );
    write_skill_with_body(
        &workspace.join(".agents/skills"),
        "shared-skill",
        "project description",
        "project body",
    );

    let global = global_dir.to_string_lossy().into_owned();
    let config = config_with_skill_dirs(&[&global], &[]);
    let repo = SkillRepo::load(&workspace, &config).unwrap();

    assert_eq!(repo.len(), 1);
    assert_eq!(repo.load_body("shared-skill").unwrap(), "project body");
    assert_eq!(
        repo.get("shared-skill")
            .map_or("invalid", |s| &s.description),
        "project description"
    );
}

#[test]
fn test_skill_repo_tracks_loaded_workspace() {
    let first = fresh_temp_dir("index-first");
    let second = fresh_temp_dir("index-second");
    write_skill(&first.join(".agents/skills"), "index-alpha", "Alpha skill");
    write_skill(&second.join(".agents/skills"), "index-beta", "Beta skill");

    let config = Config::new();
    let index = SkillRepo::load(&first, &config).unwrap();
    assert!(index.has("index-alpha"));
    assert!(!index.has("index-beta"));
    assert!(!index.needs_reload(&first));
    assert!(index.needs_reload(&second));
    let listed: Vec<String> = index
        .list_descriptions()
        .into_iter()
        .map(|(name, _)| name.clone())
        .collect();
    assert!(listed.contains(&"index-alpha".to_string()));
    assert!(!listed.contains(&"index-beta".to_string()));
    assert!(listed.windows(2).all(|pair| pair[0] <= pair[1]));

    let reloaded = SkillRepo::load(&second, &config).unwrap();
    assert!(reloaded.has("index-beta"));
    assert!(!reloaded.has("index-alpha"));
    assert!(!reloaded.needs_reload(&second));
    assert!(SkillRepo::default().needs_reload(&first));

    cleanup_test_dir(&first);
    cleanup_test_dir(&second);
}
