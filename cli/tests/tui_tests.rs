use gaius::{
    config::Config,
    diff_view::DiffView,
    harness::{HarnessMsg, Mode},
    tools::engine::ToolStatus,
    tui::{TuiApp, TuiMessage},
};

#[test]
fn build_tui_app_messages_with_all_variants() {
    let mut app = TuiApp::new(Config::new());
    app.push_message(TuiMessage::SystemMessage("system: be useful".to_string()));
    app.push_message(TuiMessage::UserPrompt("hello".to_string()));
    app.push_message(TuiMessage::AgentMessage("hi".to_string()));
    app.push_message(TuiMessage::ToolCall {
        name: "weather".to_string(),
        arguments: serde_json::json!({"city":"Atlanta"}).to_string(),
        start_time: 0,
    });
    app.push_message(TuiMessage::ToolResult {
        name: "weather".to_string(),
        result: String::new(),
        status: ToolStatus::Valid,
    });
    app.push_message(TuiMessage::ToolCall {
        name: "123".to_string(),
        arguments: String::new(),
        start_time: 0,
    });
    app.push_message(TuiMessage::ToolResult {
        name: "123".to_string(),
        result: "sunny".to_string(),
        status: ToolStatus::Valid,
    });
    app.push_message(TuiMessage::DiffView(DiffView {
        file_path: "src/main.rs".to_string(),
        hunks: vec![],
    }));

    assert_eq!(app.messages.len(), 8);
    match &app.messages[0] {
        TuiMessage::SystemMessage(t) => assert_eq!(t, "system: be useful"),
        _ => panic!("expected SystemMessage"),
    }
    match &app.messages[1] {
        TuiMessage::UserPrompt(t) => assert_eq!(t, "hello"),
        _ => panic!("expected UserPrompt"),
    }
    match &app.messages[2] {
        TuiMessage::AgentMessage(t) => assert_eq!(t, "hi"),
        _ => panic!("expected AgentMessage"),
    }
    match &app.messages[3] {
        TuiMessage::ToolCall {
            name, arguments, ..
        } => {
            assert_eq!(name, "weather");
            assert_eq!(arguments, r#"{"city":"Atlanta"}"#);
        }
        _ => panic!("expected ToolCall"),
    }
    match &app.messages[4] {
        TuiMessage::ToolResult {
            name,
            result,
            status,
        } => {
            assert_eq!(name, "weather");
            assert!(result.is_empty());
            assert_eq!(*status, ToolStatus::Valid);
        }
        _ => panic!("expected ToolResult"),
    }
    match &app.messages[5] {
        TuiMessage::ToolCall {
            name, arguments, ..
        } => {
            assert_eq!(name, "123");
            assert!(arguments.is_empty());
        }
        _ => panic!("expected ToolCall"),
    }
    match &app.messages[6] {
        TuiMessage::ToolResult {
            name,
            result,
            status,
        } => {
            assert_eq!(name, "123");
            assert_eq!(result, "sunny");
            assert_eq!(*status, ToolStatus::Valid);
        }
        _ => panic!("expected ToolResult"),
    }
    match &app.messages[7] {
        TuiMessage::DiffView(diff) => {
            assert_eq!(diff.file_path, "src/main.rs");
        }
        _ => panic!("expected DiffView"),
    }
}

#[test]
fn mode_changed_event_updates_the_snapshot() {
    let mut app = TuiApp::default();
    app.snapshot.mode = Mode::Plan;

    app.apply_harness_msg(HarnessMsg::ModeChanged(Mode::Default));

    assert_eq!(app.snapshot.mode, Mode::Default);
}
