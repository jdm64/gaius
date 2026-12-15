use gaius::{
    actor::CommandReply,
    config::Config,
    diff_view::{DiffHunk, DiffLine, DiffLineKind, DiffView},
    harness::{
        Harness, HarnessMsg, UserRequest,
        compact::{Compact, estimate_tokens},
        history_replay::{self, MessageExt, MessageExtType},
        metrics::SessionMetrics,
        prompt_queue::PromptQueue,
    },
    models::{ModelDef, TokenPrice},
    plan_hook::{KEEP_OPTION, PlanHook},
    rate_limit::{is_rate_limit_error, is_webc_rate_limit},
    session::SessionFile,
    token_usage::UsageTotals,
    tool_engine::ToolStatus,
    tools::ToolName,
};
use genai::{
    Error as GenaiError, ModelIden,
    adapter::AdapterKind,
    chat::{ChatMessage, ContentPart, CustomPart, MessageContent, ToolCall, ToolResponse, Usage},
    webc::Error as WebcError,
};
use reqwest::{StatusCode, header::HeaderMap};
use serde_json::json;
use std::sync::{Arc, atomic::AtomicU32};

fn replay_events_with_usage(
    messages: &[ChatMessage],
    response_usages: Vec<Option<Usage>>,
    totals: UsageTotals,
    model: &ModelDef,
) -> Vec<HarnessMsg> {
    let mut events = Vec::new();
    let session_file = SessionFile {
        usages: response_usages,
        totals,
        ..SessionFile::default()
    };
    let metrics = SessionMetrics::new(&session_file);
    history_replay::replay_messages(messages, &metrics, model, |event| events.push(event));
    events
}

fn replay_events(messages: Vec<ChatMessage>) -> Vec<HarnessMsg> {
    replay_events_with_usage(
        &messages,
        Vec::new(),
        UsageTotals::default(),
        &ModelDef::default(),
    )
}

#[test]
fn interactive_harness_starts_with_session_id() {
    let harness = Harness::new(&Config::default(), None).unwrap();

    assert!(harness.session_id().is_some());
}

#[test]
fn harness_without_session_starts_without_session_id() {
    let harness = Harness::new_without_session(&Config::default()).unwrap();

    assert!(harness.session_id().is_none());
}

#[test]
fn replay_reasoning_content_before_assistant_text() {
    let events = replay_events(vec![
        ChatMessage::assistant("visible").with_reasoning_content(Some("thinking".to_string())),
    ]);

    assert_eq!(
        events,
        vec![
            HarnessMsg::Thinking {
                msg_id: 0,
                content: "thinking".to_string()
            },
            HarnessMsg::AgentMessage {
                msg_id: 1,
                content: "visible".to_string()
            },
        ]
    );
}

#[test]
fn dont_replay_thought_signatures() {
    let events = replay_events(vec![ChatMessage::assistant(vec![
        ContentPart::ThoughtSignature("signed thought".to_string()),
        ContentPart::ReasoningContent("reasoning content".to_string()),
        ContentPart::Text("visible".to_string()),
    ])]);

    assert_eq!(
        events,
        vec![
            HarnessMsg::Thinking {
                msg_id: 0,
                content: "reasoning content".to_string()
            },
            HarnessMsg::AgentMessage {
                msg_id: 1,
                content: "visible".to_string()
            },
        ]
    );
}

#[test]
fn replay_assistant_text_unchanged() {
    let events = replay_events(vec![ChatMessage::assistant("visible")]);

    assert_eq!(
        events,
        vec![HarnessMsg::AgentMessage {
            msg_id: 0,
            content: "visible".to_string()
        }]
    );
}

#[test]
fn plan_message_stores_its_id_in_the_custom_marker() {
    let message = ChatMessage::create_plan("plan-123", "the plan");

    assert_eq!(
        message.content.custom_parts()[0].data,
        json!({"kind": "plan", "plan_id": "plan-123"})
    );
    assert_eq!(
        message.msg_type(),
        MessageExtType::Plan("plan-123".to_string())
    );

    let events = replay_events(vec![message, ChatMessage::user("next")]);
    assert_eq!(
        events,
        vec![
            HarnessMsg::PlanMessage {
                plan_id: "plan-123".to_string(),
                content: "the plan".to_string(),
            },
            HarnessMsg::UserPrompt {
                msg_id: 0,
                content: "next".to_string(),
            },
        ]
    );
}

#[test]
fn compact_summary_message_uses_a_kind_marker() {
    let message = ChatMessage::create_compact_summary("summary");

    assert_eq!(message.msg_type(), MessageExtType::Compact);

    let events = replay_events(vec![message]);
    assert_eq!(
        events,
        vec![
            HarnessMsg::CompactStart {
                msg_id: 0,
                start_time: 0,
            },
            HarnessMsg::CompactSummary {
                msg_id: 0,
                content: "summary".to_string(),
            },
        ]
    );
}

#[test]
fn legacy_string_markers_are_still_recognized() {
    let legacy = |kind: serde_json::Value, text: &str| {
        ChatMessage::user(MessageContent::from_parts(vec![
            ContentPart::Custom(CustomPart {
                model_iden: None,
                data: kind,
            }),
            ContentPart::Text(text.to_string()),
        ]))
    };

    let plan = legacy(json!("plan"), "the plan");
    assert_eq!(plan.msg_type(), MessageExtType::Plan(String::new()));
    let events = replay_events(vec![plan]);
    let [HarnessMsg::PlanMessage { plan_id, content }] = events.as_slice() else {
        panic!("expected one replayed plan message, got {events:?}");
    };
    assert!(!plan_id.is_empty());
    assert_eq!(content, "the plan");

    let compact = legacy(json!("compact_summary"), "summary");
    assert_eq!(compact.msg_type(), MessageExtType::Compact);
}

#[test]
fn unrelated_custom_parts_are_default_messages() {
    let message = ChatMessage::user(MessageContent::from_parts(vec![
        ContentPart::Custom(CustomPart {
            model_iden: None,
            data: json!({"tool_error": true}),
        }),
        ContentPart::Text("text".to_string()),
    ]));

    assert_eq!(message.msg_type(), MessageExtType::Default);
}

#[tokio::test]
async fn plan_message_is_presented_before_the_hook_question() {
    let mut harness = Harness::new_without_session(&Config::default()).unwrap();
    let tc = ToolCall {
        call_id: "plan-call".to_string(),
        fn_name: ToolName::Plan.as_str().to_string(),
        fn_arguments: json!({ "plan": "# Plan" }),
        thought_signatures: None,
    };
    let mut events = Vec::new();

    harness
        .call_tools(&[tc], &mut |event| {
            events.push(event);
            None
        })
        .await;

    let plan_count = events
        .iter()
        .filter(|event| matches!(event, HarnessMsg::PlanMessage { .. }))
        .count();
    assert_eq!(plan_count, 1);
    let plan_pos = events
        .iter()
        .position(|event| matches!(event, HarnessMsg::PlanMessage { .. }))
        .unwrap();

    PlanHook::run(&mut harness, |event| {
        events.push(event);
        Some(KEEP_OPTION.to_string())
    });

    let ask_pos = events
        .iter()
        .position(|event| matches!(event, HarnessMsg::AskUser { .. }))
        .unwrap();
    assert!(plan_pos < ask_pos);

    let stored_plans = harness
        .history()
        .messages
        .iter()
        .filter(|message| matches!(message.msg_type(), MessageExtType::Plan(_)))
        .count();
    assert_eq!(stored_plans, 1);
}

#[test]
fn replay_diff_marker_after_tool_call() {
    let diff = sample_diff();
    let messages = vec![
        ChatMessage::from(vec![ToolCall {
            call_id: "call-1".to_string(),
            fn_name: ToolName::Edit.name(),
            fn_arguments: json!({"file_path":"src/lib.rs"}),
            thought_signatures: None,
        }]),
        ChatMessage::tool(MessageContent::from_parts(vec![
            ContentPart::ToolResponse(ToolResponse::new("call-1", "File edited successfully")),
            ContentPart::Custom(CustomPart {
                model_iden: None,
                data: json!({
                    "kind": "diff_view",
                    "version": 1,
                    "file_path": diff.file_path,
                    "hunks": diff.hunks,
                }),
            }),
        ])),
    ];

    let events = replay_events(messages);

    assert_eq!(
        events,
        vec![
            HarnessMsg::ToolCall {
                call_id: "call-1".to_string(),
                name: ToolName::Edit.name(),
                arguments: json!({"file_path":"src/lib.rs"}).to_string(),
                start_time: 0,
            },
            HarnessMsg::ToolResult {
                call_id: "call-1".to_string(),
                name: ToolName::Edit.name(),
                result: "File edited successfully".to_string(),
                status: ToolStatus::Valid,
            },
            HarnessMsg::DiffView(sample_diff()),
        ]
    );
}

#[test]
fn replay_tool_error_marker_sets_error_flag() {
    let messages = vec![
        ChatMessage::from(vec![ToolCall {
            call_id: "call-1".to_string(),
            fn_name: "search".to_string(),
            fn_arguments: json!({"query": "rust"}),
            thought_signatures: None,
        }]),
        ChatMessage::tool(MessageContent::from_parts(vec![
            ContentPart::ToolResponse(ToolResponse::new("call-1", "something failed")),
            ContentPart::Custom(CustomPart {
                model_iden: None,
                data: json!({ "tool_error": true }),
            }),
        ])),
    ];

    let events = replay_events(messages);

    assert_eq!(
        events,
        vec![
            HarnessMsg::ToolCall {
                call_id: "call-1".to_string(),
                name: "search".to_string(),
                arguments: json!({"query":"rust"}).to_string(),
                start_time: 0,
            },
            HarnessMsg::ToolResult {
                call_id: "call-1".to_string(),
                name: "search".to_string(),
                result: "something failed".to_string(),
                status: ToolStatus::Error,
            },
        ]
    );
}

#[test]
fn replay_tool_error_marker_absent_defaults_false() {
    let messages = vec![
        ChatMessage::from(vec![ToolCall {
            call_id: "call-1".to_string(),
            fn_name: "search".to_string(),
            fn_arguments: json!({"query": "rust"}),
            thought_signatures: None,
        }]),
        ChatMessage::tool(MessageContent::from_parts(vec![ContentPart::ToolResponse(
            ToolResponse::new("call-1", "ok"),
        )])),
    ];

    let events = replay_events(messages);

    assert_eq!(
        events,
        vec![
            HarnessMsg::ToolCall {
                call_id: "call-1".to_string(),
                name: "search".to_string(),
                arguments: json!({"query":"rust"}).to_string(),
                start_time: 0,
            },
            HarnessMsg::ToolResult {
                call_id: "call-1".to_string(),
                name: "search".to_string(),
                result: "ok".to_string(),
                status: ToolStatus::Valid,
            },
        ]
    );
}

#[test]
fn usage_info_accumulates_running_totals() {
    let mut usage = UsageTotals::default();
    usage.add(
        &Usage {
            prompt_tokens: Some(100),
            completion_tokens: Some(25),
            total_tokens: Some(125),
            ..Usage::default()
        },
        None,
    );
    usage.add(
        &Usage {
            prompt_tokens: Some(210),
            completion_tokens: Some(50),
            ..Usage::default()
        },
        None,
    );

    // context reflects the most recent request; session totals accumulate
    assert_eq!(usage.context_tokens, Some(260));
    assert_eq!(usage.context_turns, Some(2));
    assert_eq!(usage.session_input, Some(310));
    assert_eq!(usage.session_output, Some(75));
    assert_eq!(usage.session_turns, Some(2));
    assert_eq!(usage.total_tokens(), Some(260));
}

#[test]
fn usage_info_clear_resets_context_but_keeps_session_totals() {
    let mut usage = UsageTotals::default();
    usage.add(
        &Usage {
            prompt_tokens: Some(100),
            completion_tokens: Some(25),
            ..Usage::default()
        },
        None,
    );

    usage.clear();

    assert_eq!(usage.context_tokens, None);
    assert_eq!(usage.context_turns, None);
    assert_eq!(usage.session_input, Some(100));
    assert_eq!(usage.session_output, Some(25));
    assert_eq!(usage.session_turns, Some(1));
}

fn sample_diff() -> DiffView {
    DiffView {
        file_path: "src/lib.rs".to_string(),
        hunks: vec![DiffHunk {
            old_start: 1,
            old_lines: 1,
            new_start: 1,
            new_lines: 1,
            lines: vec![
                DiffLine {
                    kind: DiffLineKind::Delete,
                    old_line: Some(1),
                    new_line: None,
                    text: "old".to_string(),
                    missing_newline: false,
                },
                DiffLine {
                    kind: DiffLineKind::Insert,
                    old_line: None,
                    new_line: Some(1),
                    text: "new".to_string(),
                    missing_newline: false,
                },
            ],
        }],
    }
}

fn webc_429() -> WebcError {
    WebcError::ResponseFailedStatus {
        status: StatusCode::TOO_MANY_REQUESTS,
        body: String::new(),
        headers: Box::new(HeaderMap::new()),
    }
}

#[test]
fn webc_rate_limit_true_for_429() {
    assert!(is_webc_rate_limit(&webc_429()));
}

#[test]
fn webc_rate_limit_false_for_other_status() {
    let err = WebcError::ResponseFailedStatus {
        status: StatusCode::INTERNAL_SERVER_ERROR,
        body: String::new(),
        headers: Box::new(HeaderMap::new()),
    };
    assert!(!is_webc_rate_limit(&err));
}

#[test]
fn webc_rate_limit_false_for_non_http_error() {
    let err = WebcError::ResponseFailedNotJson {
        content_type: "text/plain".to_string(),
        body: String::new(),
    };
    assert!(!is_webc_rate_limit(&err));
}

#[test]
fn genai_rate_limit_true_for_http_429() {
    let err: GenaiError = GenaiError::HttpError {
        status: StatusCode::TOO_MANY_REQUESTS,
        canonical_reason: "Too Many Requests".to_string(),
        body: String::new(),
        headers: Box::default(),
    };
    assert!(is_rate_limit_error(&err));
}

#[test]
fn genai_rate_limit_false_for_http_500() {
    let err: GenaiError = GenaiError::HttpError {
        status: StatusCode::INTERNAL_SERVER_ERROR,
        canonical_reason: "Internal Server Error".to_string(),
        body: String::new(),
        headers: Box::default(),
    };
    assert!(!is_rate_limit_error(&err));
}

#[test]
fn genai_rate_limit_true_for_web_adapter_call_429() {
    let err: GenaiError = GenaiError::WebAdapterCall {
        adapter_kind: AdapterKind::OpenAI,
        webc_error: webc_429(),
    };
    assert!(is_rate_limit_error(&err));
}

#[test]
fn genai_rate_limit_true_for_web_model_call_429() {
    let err: GenaiError = GenaiError::WebModelCall {
        model_iden: ModelIden::new(AdapterKind::OpenAI, "gpt-4o"),
        webc_error: webc_429(),
    };
    assert!(is_rate_limit_error(&err));
}

#[test]
fn genai_rate_limit_true_for_web_stream_429() {
    let err: GenaiError = GenaiError::WebStream {
        model_iden: ModelIden::new(AdapterKind::OpenAI, "gpt-4o"),
        cause: "stream error".to_string(),
        error: Box::new(GenaiError::HttpError {
            status: StatusCode::TOO_MANY_REQUESTS,
            canonical_reason: "Too Many Requests".to_string(),
            body: String::new(),
            headers: Box::default(),
        }),
    };
    assert!(is_rate_limit_error(&err));
}

#[test]
fn genai_rate_limit_false_for_non_genai_error() {
    let err = std::io::Error::other("not a genai error");
    assert!(!is_rate_limit_error(&err));
}

#[test]
fn genai_rate_limit_true_for_http_400_with_nested_429() {
    let body = serde_json::json!({
        "error": {
            "message": "Provider returned error",
            "code": 400,
            "metadata": {
                "previous_errors": [
                    {"code": 429, "message": "Rate limit exceeded"}
                ]
            }
        }
    });
    let err: GenaiError = GenaiError::HttpError {
        status: StatusCode::BAD_REQUEST,
        canonical_reason: "Bad Request".to_string(),
        body: body.to_string(),
        headers: Box::default(),
    };
    assert!(is_rate_limit_error(&err));
}

#[test]
fn genai_rate_limit_false_for_http_400_with_nested_400() {
    let body = serde_json::json!({
        "error": {
            "message": "Bad request",
            "code": 400,
            "metadata": {
                "previous_errors": [
                    {"code": 400, "message": "Invalid parameter"}
                ]
            }
        }
    });
    let err: GenaiError = GenaiError::HttpError {
        status: StatusCode::BAD_REQUEST,
        canonical_reason: "Bad Request".to_string(),
        body: body.to_string(),
        headers: Box::default(),
    };
    assert!(!is_rate_limit_error(&err));
}

#[test]
fn genai_rate_limit_false_for_http_400_without_previous_errors() {
    let body = serde_json::json!({
        "error": {
            "message": "Bad request",
            "code": 400
        }
    });
    let err: GenaiError = GenaiError::HttpError {
        status: StatusCode::BAD_REQUEST,
        canonical_reason: "Bad Request".to_string(),
        body: body.to_string(),
        headers: Box::default(),
    };
    assert!(!is_rate_limit_error(&err));
}

#[test]
fn genai_rate_limit_false_for_http_400_with_malformed_body() {
    let err: GenaiError = GenaiError::HttpError {
        status: StatusCode::BAD_REQUEST,
        canonical_reason: "Bad Request".to_string(),
        body: "not json".to_string(),
        headers: Box::default(),
    };
    assert!(!is_rate_limit_error(&err));
}

#[test]
fn genai_rate_limit_false_for_http_400_with_empty_previous_errors() {
    let body = serde_json::json!({
        "error": {
            "metadata": {
                "previous_errors": []
            }
        }
    });
    let err: GenaiError = GenaiError::HttpError {
        status: StatusCode::BAD_REQUEST,
        canonical_reason: "Bad Request".to_string(),
        body: body.to_string(),
        headers: Box::default(),
    };
    assert!(!is_rate_limit_error(&err));
}

// --- ChatResponse rate-limit tests ---

#[test]
fn genai_rate_limit_true_for_chat_response_with_code_429() {
    let body = json!({
        "code": 429,
        "message": "openai/gpt-5.6-terra is temporarily rate-limited upstream.",
        "metadata": { "error_type": "rate_limit_exceeded" }
    });
    let err: GenaiError = GenaiError::ChatResponse {
        model_iden: ModelIden::new(AdapterKind::OpenAI, "openai/gpt-5.6-terra"),
        body,
    };
    assert!(is_rate_limit_error(&err));
}

#[test]
fn genai_rate_limit_true_for_chat_response_with_code_429_only() {
    // Body with code 429 but no metadata
    let body = json!({
        "code": 429,
        "message": "Rate limit exceeded"
    });
    let err: GenaiError = GenaiError::ChatResponse {
        model_iden: ModelIden::new(AdapterKind::OpenAI, "some-model"),
        body,
    };
    assert!(is_rate_limit_error(&err));
}

#[test]
fn genai_rate_limit_false_for_chat_response_with_other_error() {
    let body = json!({
        "code": 500,
        "message": "Internal server error"
    });
    let err: GenaiError = GenaiError::ChatResponse {
        model_iden: ModelIden::new(AdapterKind::OpenAI, "some-model"),
        body,
    };
    assert!(!is_rate_limit_error(&err));
}

#[test]
fn genai_rate_limit_false_for_chat_response_with_unrelated_metadata() {
    let body = json!({
        "message": "Bad request",
        "metadata": { "error_type": "invalid_request" }
    });
    let err: GenaiError = GenaiError::ChatResponse {
        model_iden: ModelIden::new(AdapterKind::OpenAI, "some-model"),
        body,
    };
    assert!(!is_rate_limit_error(&err));
}

#[test]
fn genai_rate_limit_false_for_chat_response_empty_body() {
    let body = json!({});
    let err: GenaiError = GenaiError::ChatResponse {
        model_iden: ModelIden::new(AdapterKind::OpenAI, "some-model"),
        body,
    };
    assert!(!is_rate_limit_error(&err));
}

fn big_user(chars: usize) -> ChatMessage {
    ChatMessage::user("x".repeat(chars))
}

#[test]
fn split_point_searches_back_from_the_end() {
    // each big message estimates to ~10k tokens (chars / 4); the last
    // three already cover the 24k tail window
    let messages = vec![
        ChatMessage::user("one"),
        ChatMessage::assistant("two"),
        ChatMessage::user("three"),
        ChatMessage::assistant("four"),
        big_user(40_000),
        ChatMessage::assistant("y".repeat(40_000)),
        ChatMessage::user("z".repeat(40_000)),
    ];

    assert_eq!(Compact::split_point(&messages, &[]), Some(4));
}

#[test]
fn split_point_keeps_tool_call_with_its_result() {
    let messages = vec![
        ChatMessage::user("one"),
        ChatMessage::assistant("two"),
        ChatMessage::assistant(MessageContent::from_tool_calls(vec![ToolCall {
            call_id: "call-1".to_string(),
            fn_name: ToolName::Read.name(),
            fn_arguments: json!({"file_path": "src/lib.rs"}),
            thought_signatures: None,
        }])),
        ChatMessage::tool(MessageContent::from_tool_responses(vec![
            ToolResponse::new("call-1", "f".repeat(120_000)),
        ])),
        ChatMessage::user("three"),
        ChatMessage::assistant("four"),
    ];
    // the search back lands on the tool response message (its size alone
    // covers the window), so the split moves back to the tool call
    assert_eq!(Compact::split_point(&messages, &[]), Some(2));
}

#[test]
fn split_point_uses_provider_prompt_deltas_when_available() {
    // The messages are tiny, so content estimates alone would never fill the
    // tail window; the provider's 29k prompt delta must drive the cut back
    // to the previous response.
    let messages = vec![
        ChatMessage::user("a"),
        ChatMessage::assistant("b"),
        ChatMessage::user("c"),
        ChatMessage::assistant("d"),
    ];
    let usages = vec![
        None,
        Some(Usage {
            prompt_tokens: Some(1_000),
            completion_tokens: Some(10),
            ..Usage::default()
        }),
        None,
        Some(Usage {
            prompt_tokens: Some(30_000),
            completion_tokens: Some(10),
            ..Usage::default()
        }),
    ];

    assert_eq!(Compact::split_point(&messages, &usages), Some(1));
    assert_eq!(Compact::split_point(&messages, &[]), None);
}

#[test]
fn split_point_none_without_history_to_compact() {
    let messages = vec![ChatMessage::user("one"), ChatMessage::assistant("two")];
    assert_eq!(Compact::split_point(&messages, &[]), None);
    assert_eq!(Compact::split_point(&[], &[]), None);
}

#[test]
fn compacted_summary_replays_as_compaction_events() {
    let messages = vec![
        ChatMessage::user("one"),
        ChatMessage::assistant("two"),
        ChatMessage::user("three"),
    ];
    let compacted = Compact::compact_history(&messages, 2, "the summary".to_string());

    let events = replay_events(compacted);

    assert_eq!(
        events,
        vec![
            HarnessMsg::CompactStart {
                msg_id: 0,
                start_time: 0
            },
            HarnessMsg::CompactSummary {
                msg_id: 0,
                content: "The earlier part of this conversation was compacted into the following \
                 summary to free up context. Continue from where it leaves off.\n\nthe summary"
                    .to_string(),
            },
            HarnessMsg::UserPrompt {
                msg_id: 1,
                content: "three".to_string()
            },
        ]
    );
}

#[test]
fn compacted_history_is_summary_followed_by_tail() {
    let messages = vec![
        ChatMessage::user("one"),
        ChatMessage::assistant("two"),
        ChatMessage::user("three"),
        ChatMessage::assistant("four"),
    ];

    let compacted = Compact::compact_history(&messages, 2, "the summary".to_string());

    // only the summary replaces the compacted prefix
    assert_eq!(compacted.len(), 3);
    assert_eq!(compacted[0].role, genai::chat::ChatRole::User);
    assert_eq!(
        compacted[0].content.first_text(),
        Some(
            "The earlier part of this conversation was compacted into the following summary to free up context. Continue from where it leaves off.\n\nthe summary"
        )
    );
    assert_eq!(compacted[1].content.first_text(), Some("three"));
    assert_eq!(compacted[2].content.first_text(), Some("four"));
}

#[test]
fn compact_reestimates_context_from_the_surviving_tail() {
    let mut harness = Harness::new_without_session(&Config::default()).unwrap();
    // a side request (the summary call itself) counts towards the session
    harness.record_side_usage(
        &Usage {
            prompt_tokens: Some(95_000),
            completion_tokens: Some(3_000),
            ..Usage::default()
        },
        &mut |_| None,
    );

    let tail = big_user(40_000);
    let summary = ChatMessage::user("summary");
    let expected_tail_tokens = estimate_tokens(&tail);
    harness
        .apply_compaction(vec![summary, tail], Some(3_000), &mut |_| None)
        .unwrap();

    // neither the stale pre-compaction total nor the summary request's own
    // prompt may survive as the context size, or the trigger would fire
    // again and re-summarize the fresh summary
    assert_eq!(
        harness.usage().context_tokens,
        Some(3_000 + expected_tail_tokens)
    );
    // ...but the side usage still counts towards the session totals
    assert_eq!(harness.usage().session_input, Some(95_000));
    assert_eq!(harness.usage().session_output, Some(3_000));
}

#[test]
fn compact_estimates_summary_when_provider_usage_is_missing() {
    let mut harness = Harness::new_without_session(&Config::default()).unwrap();
    let summary = ChatMessage::user("a substantial compacted summary".repeat(20));
    let tail = ChatMessage::user("retained messages".repeat(10));
    let expected = estimate_tokens(&summary) + estimate_tokens(&tail);
    harness
        .apply_compaction(vec![summary, tail], None, &mut |_| None)
        .unwrap();

    assert_eq!(harness.usage().context_tokens, Some(expected));
    // An estimate is not a provider-reported completion or session cost.
    assert_eq!(harness.usage().session_output, None);
    let mut events = Vec::new();
    harness.replay_history(|event| events.push(event));
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, HarnessMsg::TokenUsage { .. }))
    );
}

#[test]
fn compact_summary_replays_with_its_completion_tokens() {
    let mut harness = Harness::new_without_session(&Config::default()).unwrap();
    harness
        .apply_compaction(
            vec![ChatMessage::user("summary"), ChatMessage::user("three")],
            Some(30),
            &mut |_| None,
        )
        .unwrap();

    let mut events = Vec::new();
    harness.replay_history(|event| events.push(event));

    // the summary's tokens are replayed as the usage of the first message
    let usage: Vec<_> = events
        .into_iter()
        .filter(|event| matches!(event, HarnessMsg::TokenUsage { .. }))
        .collect();
    assert_eq!(usage.len(), 1);
    assert!(matches!(
        usage[0],
        HarnessMsg::TokenUsage {
            prompt: None,
            response: Some(30),
            ..
        }
    ));
}

#[test]
fn side_usage_counts_towards_the_session_totals_only() {
    let mut usage = UsageTotals::default();
    usage.add_side(
        &Usage {
            prompt_tokens: Some(900),
            completion_tokens: Some(40),
            ..Usage::default()
        },
        None,
    );

    assert_eq!(usage.session_input, Some(900));
    assert_eq!(usage.session_output, Some(40));
    assert_eq!(usage.session_turns, Some(1));
    // and it says nothing about the size of the current context
    assert_eq!(usage.context_tokens, None);
    assert_eq!(usage.context_turns, None);
}

#[test]
fn side_usage_accumulates_cost() {
    let mut usage = UsageTotals::default();
    let pricing = TokenPrice {
        price_in: Some(0.001),
        price_read: Some(0.0001),
        price_out: Some(0.002),
    };

    usage.add_side(
        &Usage {
            prompt_tokens: Some(1_000),
            completion_tokens: Some(100),
            ..Usage::default()
        },
        Some(&pricing),
    );

    assert_eq!(usage.cost_in, Some(1.0));
    assert_eq!(usage.cost_out, Some(0.2));
    assert_eq!(usage.total_cost(), Some(1.2));
}

#[test]
fn replayed_usage_events_carry_the_model_context_size() {
    let totals = UsageTotals {
        context_tokens: Some(42),
        ..UsageTotals::default()
    };
    let model = ModelDef {
        context_len: Some(128_000),
        ..ModelDef::default()
    };
    let response_usages = vec![Some(Usage {
        completion_tokens: Some(42),
        ..Usage::default()
    })];

    let events = replay_events_with_usage(
        &[ChatMessage::assistant("hi")],
        response_usages,
        totals,
        &model,
    );

    let usage: Vec<_> = events
        .into_iter()
        .filter(|event| matches!(event, HarnessMsg::TokenUsage { .. }))
        .collect();
    assert_eq!(
        usage,
        vec![HarnessMsg::TokenUsage {
            prompt: None,
            response: Some(42),
            total: Some(42),
            size: Some(128_000),
            cost: None,
        }]
    );
}

#[test]
fn replayed_response_usage_combines_prompt_and_completion_tokens() {
    let totals = UsageTotals {
        context_tokens: Some(200),
        ..UsageTotals::default()
    };
    let model = ModelDef {
        context_len: Some(4_096),
        ..ModelDef::default()
    };
    let response_usages = vec![
        None,
        Some(Usage {
            prompt_tokens: Some(100),
            completion_tokens: Some(25),
            ..Usage::default()
        }),
        None,
        Some(Usage {
            prompt_tokens: Some(160),
            completion_tokens: Some(40),
            ..Usage::default()
        }),
    ];

    let events = replay_events_with_usage(
        &[
            ChatMessage::user("one"),
            ChatMessage::assistant("two"),
            ChatMessage::user("three"),
            ChatMessage::assistant("four"),
        ],
        response_usages,
        totals,
        &model,
    );

    let usage: Vec<_> = events
        .into_iter()
        .filter(|event| matches!(event, HarnessMsg::TokenUsage { .. }))
        .collect();
    assert_eq!(
        usage,
        vec![
            HarnessMsg::TokenUsage {
                prompt: Some(100),
                response: Some(25),
                total: Some(200),
                size: Some(4_096),
                cost: None,
            },
            HarnessMsg::TokenUsage {
                prompt: Some(60),
                response: Some(40),
                total: Some(200),
                size: Some(4_096),
                cost: None,
            },
        ]
    );
}

#[test]
fn record_usage_emits_one_combined_event_per_response() {
    let mut metrics = SessionMetrics::new(&SessionFile::default());
    let model = ModelDef {
        context_len: Some(4_096),
        ..ModelDef::default()
    };
    let messages = [
        ChatMessage::user("one"),
        ChatMessage::assistant("two"),
        ChatMessage::user("three"),
        ChatMessage::assistant("four"),
    ];
    let mut events = Vec::new();
    let mut on_event = |event| {
        events.push(event);
        None
    };

    metrics.record_usage(
        1,
        Some(Usage {
            prompt_tokens: Some(100),
            completion_tokens: Some(25),
            ..Usage::default()
        }),
        &messages[..2],
        &model,
        &mut on_event,
    );
    metrics.record_usage(
        3,
        Some(Usage {
            prompt_tokens: Some(160),
            completion_tokens: Some(40),
            ..Usage::default()
        }),
        &messages[..4],
        &model,
        &mut on_event,
    );

    assert_eq!(
        events,
        vec![
            HarnessMsg::TokenUsage {
                prompt: Some(100),
                response: Some(25),
                total: Some(125),
                size: Some(4_096),
                cost: None,
            },
            HarnessMsg::TokenUsage {
                prompt: Some(60),
                response: Some(40),
                total: Some(200),
                size: Some(4_096),
                cost: None,
            },
        ]
    );
    assert_eq!(metrics.last_prompt_tokens(), Some(160));
}

#[test]
fn replayed_response_usage_skips_negative_delta_and_empty_usage() {
    let response_usages = vec![
        None,
        Some(Usage {
            prompt_tokens: Some(200),
            completion_tokens: Some(20),
            ..Usage::default()
        }),
        None,
        Some(Usage {
            prompt_tokens: Some(150),
            completion_tokens: Some(30),
            ..Usage::default()
        }),
        None,
        Some(Usage::default()),
    ];
    let events = replay_events_with_usage(
        &[
            ChatMessage::user("one"),
            ChatMessage::assistant("two"),
            ChatMessage::user("three"),
            ChatMessage::assistant("four"),
            ChatMessage::user("five"),
            ChatMessage::assistant("six"),
        ],
        response_usages,
        UsageTotals {
            context_tokens: Some(500),
            ..UsageTotals::default()
        },
        &ModelDef::default(),
    );

    let usage: Vec<_> = events
        .into_iter()
        .filter(|event| matches!(event, HarnessMsg::TokenUsage { .. }))
        .collect();
    assert_eq!(
        usage,
        vec![
            HarnessMsg::TokenUsage {
                prompt: Some(200),
                response: Some(20),
                total: Some(500),
                size: None,
                cost: None,
            },
            HarnessMsg::TokenUsage {
                prompt: None,
                response: Some(30),
                total: Some(500),
                size: None,
                cost: None,
            },
        ]
    );
}

#[test]
fn harness_record_usage_emits_event_and_updates_session_info() {
    let mut harness = Harness::new_without_session(&Config::default()).unwrap();
    let mut events = Vec::new();

    harness.record_side_usage(
        &Usage {
            prompt_tokens: Some(500),
            completion_tokens: Some(50),
            ..Usage::default()
        },
        &mut |event| {
            events.push(event);
            None
        },
    );

    // the side request's usage is not the context size, so the event carries
    // no total and leaves the context display alone
    assert_eq!(
        events,
        vec![HarnessMsg::TokenUsage {
            prompt: Some(500),
            response: Some(50),
            total: None,
            size: None,
            cost: None,
        }]
    );
    assert_eq!(
        harness.session_info().lock().unwrap().usage.session_input,
        Some(500)
    );
    assert_eq!(harness.snapshot().total_cost, None);
}

#[test]
fn prompt_queue_runs_prompts_in_the_order_they_arrived() {
    let queue = PromptQueue::new(Arc::new(AtomicU32::new(0)));
    let (reply_tx, mut replies) = tokio::sync::mpsc::unbounded_channel();

    queue.push_prompt("first".to_string(), &reply_tx);
    queue.push_prompt("second".to_string(), &reply_tx);

    assert_eq!(queue.len(), 2);
    assert!(matches!(
        replies.try_recv(),
        Ok(CommandReply::PromptQueued { size: 1, .. })
    ));
    assert!(matches!(
        replies.try_recv(),
        Ok(CommandReply::PromptQueued { size: 2, .. })
    ));

    // drain hands back every waiting prompt in arrival order, with assigned IDs
    assert!(matches!(queue.pop(), Some(UserRequest::Prompt { prompt, .. }) if prompt == "first"));
    assert!(matches!(queue.pop(), Some(UserRequest::Prompt { prompt, .. }) if prompt == "second"));
    assert!(queue.is_empty());
    assert!(queue.pop().is_none());
}

#[test]
fn prompt_queue_clear_drops_every_waiting_prompt() {
    let queue = PromptQueue::new(Arc::new(AtomicU32::new(0)));
    let (reply_tx, _replies) = tokio::sync::mpsc::unbounded_channel();

    queue.push_prompt("first".to_string(), &reply_tx);
    queue.push_prompt("second".to_string(), &reply_tx);

    assert_eq!(queue.clear(), 2);
    assert!(queue.is_empty());
    assert!(queue.pop().is_none());
    assert_eq!(queue.clear(), 0);
}

#[test]
fn harness_counts_prompts_waiting_to_be_sent() {
    let harness = Harness::new_without_session(&Config::default()).unwrap();
    let queue = harness.prompt_queue();
    let (reply_tx, _replies) = tokio::sync::mpsc::unbounded_channel();

    queue.push_prompt("first".to_string(), &reply_tx);
    queue.push_prompt("second".to_string(), &reply_tx);

    assert_eq!(queue.len(), 2);
    assert_eq!(harness.snapshot().queued_prompts, 2);

    queue.clear();

    assert_eq!(queue.len(), 0);
    assert_eq!(harness.snapshot().queued_prompts, 0);
}

// The actor has no `&mut` on the harness while a turn is running, so the prompt
// it receives has to land in the same queue the turn drains.
#[test]
fn harness_prompt_queue_handle_shares_the_same_queue() {
    let harness = Harness::new_without_session(&Config::default()).unwrap();
    let queue = harness.prompt_queue();
    let (reply_tx, _replies) = tokio::sync::mpsc::unbounded_channel();

    queue.push_prompt("while busy".to_string(), &reply_tx);

    assert_eq!(queue.len(), 1);
    assert!(
        matches!(queue.pop(), Some(UserRequest::Prompt { prompt, .. }) if prompt == "while busy")
    );
    assert_eq!(queue.len(), 0);
}

#[test]
fn apply_compaction_with_empty_history_reestimates_without_panicking() {
    let mut harness = Harness::new_without_session(&Config::default()).unwrap();
    harness
        .apply_compaction(Vec::new(), Some(30), &mut |_| None)
        .unwrap();

    assert_eq!(harness.usage().context_tokens, Some(30));
}

#[test]
fn empty_response_usage_preserves_context_and_persists_response_without_event() {
    let totals = UsageTotals {
        context_tokens: Some(42_000),
        context_turns: Some(3),
        session_turns: Some(4),
        ..Default::default()
    };
    let session_file = SessionFile {
        totals: totals.clone(),
        ..Default::default()
    };
    let mut metrics = SessionMetrics::new(&session_file);
    let messages = vec![ChatMessage::user("hello"), ChatMessage::assistant("hi")];
    let mut events = Vec::new();
    metrics.record_usage(
        1,
        Some(Usage::default()),
        &messages,
        &ModelDef::default(),
        &mut |e| {
            events.push(e);
            None
        },
    );
    assert_eq!(metrics.totals, totals);
    assert!(events.is_empty());
    assert_eq!(metrics.usage, vec![None, None]);
    assert!(
        matches!(&metrics.pending_blocks[1], gaius::session::SessionBlock::Response { usage: None, totals: t, .. } if t == &totals)
    );
}

#[test]
fn compaction_retains_tail_response_usages_through_checkpoint_and_replay() {
    use gaius::{
        harness::compact::tail_start,
        session::{Session, SessionFileRef},
    };
    use std::{env, fs, path::PathBuf};
    use uuid::Uuid;
    let messages = vec![
        ChatMessage::user("old"),
        ChatMessage::assistant("old answer"),
        ChatMessage::user("keep"),
        ChatMessage::assistant("answer"),
        ChatMessage::user("keep more"),
        ChatMessage::assistant("answer more"),
        ChatMessage::user("pending"),
    ];
    let u = |prompt, completion| {
        Some(Usage {
            prompt_tokens: Some(prompt),
            completion_tokens: Some(completion),
            ..Usage::default()
        })
    };
    let session_file = SessionFile {
        messages: messages.clone(),
        usages: vec![None, u(100, 10), None, u(200, 20), None, u(260, 30)],
        ..Default::default()
    };
    let mut metrics = SessionMetrics::new(&session_file);
    let compacted = Compact::compact_history(&messages, 2, "summary".into());
    metrics.compact(Some(5), Some(100), messages.len(), 2, compacted.len());
    assert_eq!(metrics.usage.len(), compacted.len());
    assert_eq!(
        metrics.usage[0].as_ref().unwrap().completion_tokens,
        Some(5)
    );
    assert_eq!(metrics.usage[2], u(200, 20));
    assert_eq!(metrics.usage[4], u(260, 30));
    assert_eq!(metrics.usage[5], None);
    assert_eq!(metrics.last_prompt_tokens(), Some(260));
    assert_eq!(metrics.usage[0].as_ref().unwrap().prompt_tokens, Some(100));
    assert_eq!(tail_start(&compacted, &metrics.usage, 25), Some(4));
    assert_eq!(tail_start(&compacted, &metrics.usage, 120), Some(1));
    let path = env::temp_dir().join(format!("gaius-compacted-{}.mpk", Uuid::now_v7()));
    let session = Session::new(PathBuf::from("/tmp"));
    session
        .serialize_session(
            &path,
            SessionFileRef {
                proj_dir: &session.proj,
                messages: &compacted,
                totals: &metrics.totals,
                usages: &metrics.usage,
                blocks: &[],
            },
        )
        .unwrap();
    let loaded = Session::deserialize_session(&path, true).unwrap();
    fs::remove_file(path).unwrap();
    assert_eq!(loaded.usages, metrics.usage);
    let events = replay_events_with_usage(
        &loaded.messages,
        loaded.usages,
        loaded.totals,
        &ModelDef::default(),
    );
    let responses: Vec<_> = events
        .into_iter()
        .filter_map(|e| match e {
            HarnessMsg::TokenUsage {
                prompt,
                response: Some(n),
                ..
            } => Some((prompt, n)),
            _ => None,
        })
        .collect();
    assert_eq!(responses, vec![(None, 5), (Some(100), 20), (Some(60), 30)]);
}
