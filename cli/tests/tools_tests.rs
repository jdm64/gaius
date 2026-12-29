use gaius::{
    agents::AgentTools,
    cancel_handle::CancelHandle,
    harness::Mode,
    skills::{Skill, SkillRepo},
    tools::{
        engine::{ToolEngine, ToolResult},
        spec::ToolName,
    },
};
use serde_json::json;
use std::{
    fs,
    path::PathBuf,
    sync::OnceLock,
    time::{Duration, SystemTime},
};
use tokio::sync::Mutex;

#[tokio::test]
async fn cancelling_bash_stops_the_child_process() {
    let marker = std::env::temp_dir().join(format!("gaius-cancel-{}.txt", std::process::id()));
    let _ = fs::remove_file(&marker);
    let engine = std::sync::Arc::new(ToolEngine::new(
        SkillRepo::default(),
        std::env::temp_dir(),
        30000,
        60,
    ));
    let cancel = CancelHandle::new();
    let task_engine = engine.clone();
    let task_cancel = cancel.clone();
    let command = format!("sleep 1; echo done > '{}'", marker.display());
    let task = tokio::spawn(async move {
        task_engine
            .execute("bash", &json!({ "command": command }), task_cancel)
            .await
    });

    tokio::time::sleep(Duration::from_millis(100)).await;
    cancel.cancel();
    let result = task.await.unwrap();
    assert!(matches!(result, ToolResult::Failure(text) if text == "Tool cancelled"));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(!marker.exists(), "cancelled Bash command kept running");
    let _ = fs::remove_file(marker);
}

#[test]
fn resolve_path_expands_home_and_preserves_relative_paths() {
    let proj_dir = PathBuf::from("/tmp/gaius-test-project");
    let engine = ToolEngine::new(SkillRepo::default(), proj_dir.clone(), 30000, 60);

    assert_eq!(
        engine.resolve_path("relative/file.txt"),
        proj_dir.join("relative/file.txt")
    );
    assert_eq!(
        engine.resolve_path("/absolute/file.txt"),
        PathBuf::from("/absolute/file.txt")
    );

    let home = dirs::home_dir().expect("home directory should be available");
    assert_eq!(engine.resolve_path("~"), home);
    assert_eq!(
        engine.resolve_path("~/documents/file.txt"),
        home.join("documents/file.txt")
    );
}

#[test]
fn tool_names_are_single_source_of_truth() {
    for tool in ToolName::ALL {
        assert_eq!(ToolName::from_name(tool.as_str()), Some(tool));
    }
    assert_eq!(ToolName::from_name("unknown"), None);

    let mut names = ToolName::ALL
        .iter()
        .map(|tool| tool.as_str())
        .collect::<Vec<_>>();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), ToolName::ALL.len());
}

#[tokio::test]
async fn plan_tool_returns_plan_text() {
    let result = ToolEngine::new(
        SkillRepo::default(),
        std::env::current_dir().unwrap(),
        30000,
        60,
    )
    .execute(
        "plan",
        &json!({
            "plan": "# Implement feature\n\nBackground information"
        }),
        CancelHandle::new(),
    )
    .await;

    match result {
        ToolResult::Text(text) => {
            assert_eq!("Plan created", text);
        }
        _ => panic!("Expected ToolResult::Text"),
    }
}

#[tokio::test]
async fn plan_tool_renders_arbitrary_fields() {
    let result = ToolEngine::new(
        SkillRepo::default(),
        std::env::current_dir().unwrap(),
        30000,
        60,
    )
    .execute(
        "plan",
        &json!({
            "plan": "# Refactor auth\n\nRisks and considerations"
        }),
        CancelHandle::new(),
    )
    .await;

    match result {
        ToolResult::Text(text) => {
            assert_eq!("Plan created", text);
        }
        _ => panic!("Expected ToolResult::Text"),
    }
}

#[tokio::test]
async fn plan_tool_requires_content() {
    let result = ToolEngine::new(
        SkillRepo::default(),
        std::env::current_dir().unwrap(),
        30000,
        60,
    )
    .execute(
        "plan",
        &json!({ "goal": "Refactor auth" }),
        CancelHandle::new(),
    )
    .await;

    match result {
        ToolResult::Failure(text) => {
            assert_eq!(text, "Missing required argument: plan");
        }
        other => panic!("Expected ToolResult::Error, got: {:?}", other),
    }
}

#[tokio::test]
async fn edit_file_returns_compact_diff_view() {
    let _guard = cwd_lock().lock().await;
    let original_dir = std::env::current_dir().unwrap();
    let dir = std::env::temp_dir().join(format!("gaius-edit-file-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_current_dir(&dir).unwrap();
    std::fs::write("sample.txt", "one\ntwo\nthree\nfour\nfive\n").unwrap();

    let result = ToolEngine::new(
        SkillRepo::default(),
        std::env::current_dir().unwrap(),
        30000,
        60,
    )
    .execute(
        &ToolName::Edit.name(),
        &json!({
            "file_path": "sample.txt",
            "old_string": "three\n",
            "new_string": "THREE\n"
        }),
        CancelHandle::new(),
    )
    .await;

    std::env::set_current_dir(original_dir).unwrap();
    let updated = std::fs::read_to_string(dir.join("sample.txt")).unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(updated, "one\ntwo\nTHREE\nfour\nfive\n");
    match result {
        ToolResult::FileEdit { message, diff } => {
            assert_eq!(message, "File edited successfully. Made 1 replacements");
            assert_eq!(diff.file_path, "sample.txt");
            assert_eq!(diff.hunks.len(), 1);
            let hunk = &diff.hunks[0];
            assert_eq!(hunk.old_start, 1);
            assert_eq!(hunk.new_start, 1);
            assert!(hunk.lines.iter().any(|line| line.text == "three"));
            assert!(hunk.lines.iter().any(|line| line.text == "THREE"));
            assert!(!format!("{diff:?}").contains("one\\ntwo\\nthree\\nfour\\nfive"));
        }
        other => panic!("Expected ToolResult::FileEdit, got: {:?}", other),
    }
}

#[tokio::test]
async fn glob_returns_relative_paths() {
    let _guard = cwd_lock().lock().await;
    let original_dir = std::env::current_dir().unwrap();
    let dir = std::env::temp_dir().join(format!("gaius-glob-path-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("nested")).unwrap();
    std::fs::write(dir.join("nested/sample.txt"), "content").unwrap();
    std::env::set_current_dir(&dir).unwrap();

    let result = ToolEngine::new(
        SkillRepo::default(),
        std::env::current_dir().unwrap(),
        30000,
        60,
    )
    .execute(
        "glob",
        &json!({ "file_pattern": "*.txt", "path": "nested" }),
        CancelHandle::new(),
    )
    .await;

    std::env::set_current_dir(original_dir).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    match result {
        ToolResult::Text(text) => assert_eq!(text, "nested/sample.txt"),
        other => panic!("Expected relative glob result, got: {other:?}"),
    }
}

#[tokio::test]
async fn grep_returns_relative_paths() {
    let _guard = cwd_lock().lock().await;
    let original_dir = std::env::current_dir().unwrap();
    let dir = std::env::temp_dir().join(format!("gaius-grep-path-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("nested")).unwrap();
    std::fs::write(dir.join("nested/sample.txt"), "match this\n").unwrap();
    std::env::set_current_dir(&dir).unwrap();

    let result = ToolEngine::new(
        SkillRepo::default(),
        std::env::current_dir().unwrap(),
        30000,
        60,
    )
    .execute(
        "grep",
        &json!({ "text_pattern": "match", "path": "nested/sample.txt" }),
        CancelHandle::new(),
    )
    .await;

    std::env::set_current_dir(original_dir).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    match result {
        ToolResult::Text(text) => assert_eq!(text, "nested/sample.txt:1: match this"),
        other => panic!("Expected relative find/grep result, got: {other:?}"),
    }
}

#[tokio::test]
async fn grep_requires_a_search_pattern() {
    let engine = ToolEngine::new(
        SkillRepo::default(),
        std::env::current_dir().unwrap(),
        30000,
        60,
    );
    let result = engine
        .execute("grep", &json!({ "path": "." }), CancelHandle::new())
        .await;

    assert!(matches!(
        result,
        ToolResult::Failure(message) if message.contains("file_pattern or text_pattern")
    ));
}

#[tokio::test]
async fn glob_defaults_to_workspace_when_path_is_omitted() {
    let dir = std::env::temp_dir().join(format!("gaius-find-default-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("sample.rs"), "content").unwrap();

    let engine = ToolEngine::new(SkillRepo::default(), dir.clone(), 30000, 60);
    let result = engine
        .execute(
            "glob",
            &json!({ "file_pattern": "*.rs" }),
            CancelHandle::new(),
        )
        .await;
    let _ = std::fs::remove_dir_all(&dir);

    match result {
        ToolResult::Text(text) => assert_eq!(text, "sample.rs"),
        other => panic!("Expected workspace-relative result, got: {other:?}"),
    }
}

#[tokio::test]
async fn glob_rejects_file_pattern_for_file_path() {
    let dir = std::env::temp_dir().join(format!("gaius-find-file-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("sample.txt"), "content").unwrap();

    let engine = ToolEngine::new(SkillRepo::default(), dir.clone(), 30000, 60);
    let result = engine
        .execute(
            "glob",
            &json!({ "path": "sample.txt", "file_pattern": "*.txt" }),
            CancelHandle::new(),
        )
        .await;
    let _ = std::fs::remove_dir_all(&dir);

    assert!(matches!(
        result,
        ToolResult::Error(message) if message.contains("path is a file")
    ));
}

#[tokio::test]
async fn glob_file_pattern_filters_directories() {
    let dir = std::env::temp_dir().join(format!("gaius-find-dirs-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("nested/inner")).unwrap();
    std::fs::create_dir_all(dir.join("nested/other")).unwrap();
    std::fs::write(dir.join("nested/a.rs"), "alpha").unwrap();
    std::fs::write(dir.join("nested/b.txt"), "beta").unwrap();
    std::fs::write(dir.join("nested/inner/c.rs"), "gamma").unwrap();

    let engine = ToolEngine::new(SkillRepo::default(), dir.clone(), 30000, 60);
    let result = engine
        .execute(
            "glob",
            &json!({ "path": "nested", "file_pattern": "*.rs" }),
            CancelHandle::new(),
        )
        .await;
    let _ = std::fs::remove_dir_all(&dir);

    match result {
        ToolResult::Text(text) => {
            let lines: Vec<&str> = text.lines().collect();
            assert_eq!(lines.len(), 2);
            assert!(lines.contains(&"nested/a.rs"));
            assert!(lines.contains(&"nested/inner/c.rs"));
        }
        other => panic!("Expected filtered find results, got: {other:?}"),
    }
}

#[tokio::test]
async fn glob_file_pattern_matches_directory_names() {
    let dir = std::env::temp_dir().join(format!("gaius-find-dir-name-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("nested/inner")).unwrap();
    std::fs::write(dir.join("nested/inner/c.rs"), "gamma").unwrap();

    let engine = ToolEngine::new(SkillRepo::default(), dir.clone(), 30000, 60);
    let result = engine
        .execute(
            "glob",
            &json!({ "path": "nested", "file_pattern": "inner" }),
            CancelHandle::new(),
        )
        .await;
    let _ = std::fs::remove_dir_all(&dir);

    match result {
        ToolResult::Text(text) => assert_eq!(text, "nested/inner"),
        other => panic!("Expected matching directory, got: {other:?}"),
    }
}

#[tokio::test]
async fn grep_limits_text_results() {
    let dir = std::env::temp_dir().join(format!("gaius-find-limit-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("sample.txt"), "hit\n".repeat(150)).unwrap();

    let engine = ToolEngine::new(SkillRepo::default(), dir.clone(), 30000, 60);
    let result = engine
        .execute(
            "grep",
            &json!({ "path": "sample.txt", "text_pattern": "hit" }),
            CancelHandle::new(),
        )
        .await;
    let _ = std::fs::remove_dir_all(&dir);

    match result {
        ToolResult::Text(text) => {
            let lines: Vec<&str> = text.lines().collect();
            assert_eq!(lines.len(), 101);
            assert_eq!(lines[0], "sample.txt:1: hit");
            assert!(lines[100].contains("[Warning: results were limited to 100 matches"));
        }
        other => panic!("Expected limited find results, got: {other:?}"),
    }
}

#[tokio::test]
async fn grep_treats_empty_patterns_as_absent() {
    let dir = std::env::temp_dir().join(format!("gaius-find-empty-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("sample.txt"), "needle\n").unwrap();

    let engine = ToolEngine::new(SkillRepo::default(), dir.clone(), 30000, 60);
    let none = engine
        .execute(
            "grep",
            &json!({ "file_pattern": "", "text_pattern": "" }),
            CancelHandle::new(),
        )
        .await;
    let glob = engine
        .execute(
            "grep",
            &json!({ "file_pattern": "*.txt", "text_pattern": "" }),
            CancelHandle::new(),
        )
        .await;
    let text = engine
        .execute(
            "grep",
            &json!({ "file_pattern": "", "text_pattern": "needle" }),
            CancelHandle::new(),
        )
        .await;
    let _ = std::fs::remove_dir_all(&dir);

    assert!(matches!(
        none,
        ToolResult::Failure(message) if message.contains("file_pattern or text_pattern")
    ));
    assert!(matches!(glob, ToolResult::Text(value) if value == "sample.txt"));
    assert!(matches!(text, ToolResult::Text(value) if value == "sample.txt:1: needle"));
}

#[tokio::test]
async fn grep_combines_file_and_text_patterns() {
    let dir = std::env::temp_dir().join(format!("gaius-find-combined-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src/nested")).unwrap();
    std::fs::write(dir.join("src/a.rs"), "needle\n").unwrap();
    std::fs::write(dir.join("src/b.txt"), "needle\n").unwrap();
    std::fs::write(dir.join("src/nested/c.rs"), "needle\n").unwrap();

    let engine = ToolEngine::new(SkillRepo::default(), dir.clone(), 30000, 60);
    let result = engine
        .execute(
            "grep",
            &json!({ "file_pattern": "*.rs", "text_pattern": "needle" }),
            CancelHandle::new(),
        )
        .await;
    let _ = std::fs::remove_dir_all(&dir);

    match result {
        ToolResult::Text(text) => {
            let lines: Vec<&str> = text.lines().collect();
            assert_eq!(lines.len(), 2);
            assert!(lines.contains(&"src/a.rs:1: needle"));
            assert!(lines.contains(&"src/nested/c.rs:1: needle"));
        }
        other => panic!("Expected filtered find results, got: {other:?}"),
    }
}

#[tokio::test]
async fn find_rejects_invalid_patterns() {
    let dir = std::env::temp_dir().join(format!("gaius-find-invalid-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let engine = ToolEngine::new(SkillRepo::default(), dir.clone(), 30000, 60);
    let glob = engine
        .execute("glob", &json!({ "file_pattern": "[" }), CancelHandle::new())
        .await;
    let text = engine
        .execute("grep", &json!({ "text_pattern": "[" }), CancelHandle::new())
        .await;
    let _ = std::fs::remove_dir_all(&dir);

    assert!(matches!(
        glob,
        ToolResult::Error(message) if message.contains("Error in glob pattern")
    ));
    assert!(matches!(
        text,
        ToolResult::Error(message) if message.contains("Error compiling regex")
    ));
}

#[tokio::test]
async fn glob_limits_results() {
    let dir = std::env::temp_dir().join(format!("gaius-find-limit-files-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..150 {
        std::fs::write(dir.join(format!("file_{i:03}.txt")), "").unwrap();
    }

    let engine = ToolEngine::new(SkillRepo::default(), dir.clone(), 30000, 60);
    let result = engine
        .execute(
            "glob",
            &json!({ "file_pattern": "*.txt" }),
            CancelHandle::new(),
        )
        .await;
    let _ = std::fs::remove_dir_all(&dir);

    match result {
        ToolResult::Text(text) => {
            let lines: Vec<&str> = text.lines().collect();
            assert_eq!(lines.len(), 101);
            assert!(lines[100].contains("[Warning: results were limited to 100 entries"));
        }
        other => panic!("Expected limited find results, got: {other:?}"),
    }
}

#[tokio::test]
async fn glob_keeps_newest_entries_when_limited() {
    let dir = std::env::temp_dir().join(format!("gaius-find-newest-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..105 {
        let file = std::fs::File::create(dir.join(format!("file_{i:03}.txt"))).unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(i))
            .unwrap();
    }

    let engine = ToolEngine::new(SkillRepo::default(), dir.clone(), 30000, 60);
    let result = engine
        .execute(
            "glob",
            &json!({ "file_pattern": "*.txt" }),
            CancelHandle::new(),
        )
        .await;
    let _ = std::fs::remove_dir_all(&dir);

    match result {
        ToolResult::Text(text) => {
            let lines: Vec<&str> = text.lines().collect();
            assert_eq!(lines.len(), 101);
            assert_eq!(lines[0], "file_104.txt");
            assert_eq!(lines[99], "file_005.txt");
            assert!(!lines.contains(&"file_004.txt"));
        }
        other => panic!("Expected limited find results, got: {other:?}"),
    }
}

#[tokio::test]
async fn glob_rejects_missing_path() {
    let dir = std::env::temp_dir().join(format!("gaius-find-missing-path-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let engine = ToolEngine::new(SkillRepo::default(), dir.clone(), 30000, 60);
    let result = engine
        .execute(
            "glob",
            &json!({ "path": "missing", "file_pattern": "*.rs" }),
            CancelHandle::new(),
        )
        .await;
    let _ = std::fs::remove_dir_all(&dir);

    assert!(matches!(
        result,
        ToolResult::Error(message) if message.contains("path does not exist")
    ));
}

fn cwd_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

#[tokio::test]
async fn skill_tool_returns_body_for_existing_skill() {
    use gaius::skills::Skill;

    let skill_dir = std::env::temp_dir().join(format!("gaius-tool-skill-{}", std::process::id()));
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: test-skill\ndescription: A test skill\n---\n\nSkill instructions here",
    )
    .unwrap();
    let mut repo = SkillRepo::default();
    repo.insert(Skill {
        name: "test-skill".to_string(),
        description: "A test skill".to_string(),
        ui_only: false,
        path: skill_dir.clone(),
    });

    let result = ToolEngine::new(repo, std::env::current_dir().unwrap(), 30000, 60)
        .execute(
            "skill",
            &json!({
                "name": "test-skill"
            }),
            CancelHandle::new(),
        )
        .await;

    match result {
        ToolResult::Text(text) => {
            assert_eq!(text, "Skill instructions here");
        }
        other => panic!("Expected ToolResult::Text, got: {:?}", other),
    }
}

#[tokio::test]
async fn skill_tool_returns_error_for_missing_skill() {
    let result = ToolEngine::new(
        SkillRepo::default(),
        std::env::current_dir().unwrap(),
        30000,
        60,
    )
    .execute(
        "skill",
        &json!({
            "name": "nonexistent"
        }),
        CancelHandle::new(),
    )
    .await;

    match result {
        ToolResult::Error(text) => {
            assert!(text.contains("not found"), "Error: {}", text);
        }
        other => panic!("Expected ToolResult::Error, got: {:?}", other),
    }
}

#[tokio::test]
async fn skill_tool_requires_name() {
    let result = ToolEngine::new(
        SkillRepo::default(),
        std::env::current_dir().unwrap(),
        30000,
        60,
    )
    .execute("skill", &json!({}), CancelHandle::new())
    .await;

    match result {
        ToolResult::Failure(text) => {
            assert_eq!(text, "Missing required argument: name");
        }
        other => panic!("Expected ToolResult::Error, got: {:?}", other),
    }
}

/// Spawn a minimal HTTP server that responds once with the given status line,
/// content type, and body. Returns the URL the `webfetch` tool should fetch.
fn spawn_test_server(
    status_line: &'static str,
    content_type: &'static str,
    body: &'static str,
) -> String {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 4096];
            let mut received = Vec::new();
            // Read until we have received the full request headers.
            loop {
                match stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        received.extend_from_slice(&buf[..n]);
                        if received.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let response = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    format!("http://{addr}/")
}

#[tokio::test]
async fn webfetch_returns_cleaned_html_text() {
    let url = spawn_test_server(
        "200 OK",
        "text/html; charset=utf-8",
        "<html><head><title>ignored</title></head>\
         <body><h1>Hello</h1><p>World &amp; friends</p>\
         <script>alert('leak')</script>\
         <style>.x{display:none}</style></body></html>",
    );
    let result = ToolEngine::new(
        SkillRepo::default(),
        std::env::current_dir().unwrap(),
        30000,
        60,
    )
    .execute("webfetch", &json!({ "url": url }), CancelHandle::new())
    .await;

    match result {
        ToolResult::Text(text) => {
            assert!(text.contains("Hello"), "missing heading: {text}");
            assert!(
                text.contains("World & friends"),
                "entity not decoded / missing text: {text}"
            );
            assert!(!text.contains('<'), "tags not stripped: {text}");
            assert!(!text.contains("alert"), "script content leaked: {text}");
            assert!(
                !text.contains("display:none"),
                "style content leaked: {text}"
            );
        }
        other => panic!("Expected ToolResult::Text, got: {other:?}"),
    }
}

#[tokio::test]
async fn webfetch_returns_raw_text_for_non_html() {
    let url = spawn_test_server("200 OK", "application/json", "{\"hello\":\"world\"}");
    let result = ToolEngine::new(
        SkillRepo::default(),
        std::env::current_dir().unwrap(),
        30000,
        60,
    )
    .execute("webfetch", &json!({ "url": url }), CancelHandle::new())
    .await;

    match result {
        ToolResult::Text(text) => {
            assert_eq!(text, "{\"hello\":\"world\"}");
        }
        other => panic!("Expected ToolResult::Text, got: {other:?}"),
    }
}

#[tokio::test]
async fn webfetch_returns_error_on_non_success() {
    let url = spawn_test_server("404 Not Found", "text/plain", "not found");
    let result = ToolEngine::new(
        SkillRepo::default(),
        std::env::current_dir().unwrap(),
        30000,
        60,
    )
    .execute("webfetch", &json!({ "url": url }), CancelHandle::new())
    .await;

    match result {
        ToolResult::Error(text) => {
            assert!(text.contains("404"), "expected status in error: {text}");
        }
        other => panic!("Expected ToolResult::Error, got: {other:?}"),
    }
}

#[tokio::test]
async fn webfetch_requires_url() {
    let result = ToolEngine::new(
        SkillRepo::default(),
        std::env::current_dir().unwrap(),
        30000,
        60,
    )
    .execute("webfetch", &json!({}), CancelHandle::new())
    .await;

    match result {
        ToolResult::Failure(text) => {
            assert_eq!(text, "Missing required argument: url");
        }
        other => panic!("Expected ToolResult::Error, got: {other:?}"),
    }
}

#[tokio::test]
async fn webfetch_rejects_unsupported_scheme() {
    let result = ToolEngine::new(
        SkillRepo::default(),
        std::env::current_dir().unwrap(),
        30000,
        60,
    )
    .execute(
        "webfetch",
        &json!({ "url": "file:///etc/passwd" }),
        CancelHandle::new(),
    )
    .await;

    match result {
        ToolResult::Failure(text) => {
            assert!(text.contains("scheme"), "expected scheme error: {text}");
        }
        other => panic!("Expected ToolResult::Error, got: {other:?}"),
    }
}

#[test]
fn build_tools_applies_agent_include_and_exclude_filters() {
    let engine = ToolEngine::new(
        SkillRepo::default(),
        std::env::current_dir().unwrap(),
        30000,
        60,
    );
    let filters = AgentTools {
        include: vec!["read".into(), "bash".into(), "grep".into()],
        exclude: vec!["bash".into()],
    };

    let tools = engine.build_tools(Mode::Plan, Some(&filters));
    let tool_names: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();

    assert_eq!(tool_names, ["read", "grep", "plan"]);
}

#[test]
fn test_build_tools_without_plan() {
    let engine = ToolEngine::new(
        SkillRepo::default(),
        std::env::current_dir().unwrap(),
        30000,
        60,
    );
    let tools = engine.build_tools(Mode::Default, None);

    let tool_names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    for tool_name in &ToolName::ALL {
        if *tool_name == ToolName::Plan || *tool_name == ToolName::Skill {
            assert!(
                !tool_names.contains(&tool_name.as_str()),
                "Tool {} should be absent",
                tool_name.as_str()
            );
        } else {
            assert!(
                tool_names.contains(&tool_name.as_str()),
                "Tool {} should be present",
                tool_name.as_str()
            );
        }
    }

    let mut skill_repo = SkillRepo::default();
    skill_repo.insert(Skill {
        name: "test-skill".into(),
        description: "description".into(),
        ui_only: false,
        path: Default::default(),
    });
    let engine = ToolEngine::new(skill_repo, std::env::current_dir().unwrap(), 30000, 60);
    let tools = engine.build_tools(Mode::Plan, None);
    assert_eq!(tools.len(), ToolName::ALL.len());
}
