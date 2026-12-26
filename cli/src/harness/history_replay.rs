/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::{
    diff_view::DiffView,
    harness::{Harness, HarnessMsg, metrics::SessionMetrics},
    models::ModelDef,
    tools::engine::ToolStatus,
};
use genai::chat::{ChatMessage, ChatRole, ContentPart, CustomPart, MessageContent};
use serde_json::{Value, json};
use uuid::Uuid;

impl Harness {
    /// Replay the entire chat history as `HarnessEvent` callbacks, pairing
    /// assistant tool-calls with their following tool-response messages.
    ///
    /// TUI and CLI callers can use this as the single code path for rendering
    /// both live turns and previously-saved history.
    pub fn replay_history<F>(&self, on_event: F)
    where
        F: FnMut(HarnessMsg),
    {
        replay_messages(
            &self.history.messages,
            &self.metrics,
            self.client.model(),
            on_event,
        );
        self.update_session_info();
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum MessageExtType {
    Default,
    Plan(String),
    Compact,
}

pub trait MessageExt {
    fn create_custom(data: Value, text: &str) -> ChatMessage {
        let marker = ContentPart::Custom(CustomPart {
            model_iden: None,
            data,
        });
        let content = MessageContent::from_parts(vec![marker, ContentPart::Text(text.to_string())]);
        ChatMessage::user(content)
    }

    fn create_plan(plan_id: &str, text: &str) -> ChatMessage {
        Self::create_custom(json!({"kind": "plan", "plan_id": plan_id}), text)
    }

    fn create_compact_summary(text: &str) -> ChatMessage {
        Self::create_custom(json!({"kind": "compact_summary"}), text)
    }

    fn msg_type(&self) -> MessageExtType;

    fn tool_status(&self) -> ToolStatus;

    fn emit_diff_markers<F>(&self, on_event: &mut F)
    where
        F: FnMut(HarnessMsg);
}

impl MessageExt for ChatMessage {
    fn tool_status(&self) -> ToolStatus {
        self.content
            .custom_parts()
            .iter()
            .find_map(|part| {
                part.data.as_object().and_then(|obj| {
                    obj.get("tool_error").and_then(|value| {
                        value.as_u64().map(ToolStatus::from_value).or_else(|| {
                            value.as_bool().map(|flag| {
                                if flag {
                                    ToolStatus::Error
                                } else {
                                    ToolStatus::Valid
                                }
                            })
                        })
                    })
                })
            })
            .unwrap_or(ToolStatus::Valid)
    }

    fn msg_type(&self) -> MessageExtType {
        let custom_parts = self.content.custom_parts();
        let Some(custom) = custom_parts.first() else {
            return MessageExtType::Default;
        };

        let data = &custom.data;
        // Older sessions stored the kind as a bare string
        let kind = data
            .get("kind")
            .and_then(Value::as_str)
            .or_else(|| data.as_str());

        match kind {
            Some("plan") => MessageExtType::Plan(
                data.get("plan_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            ),
            Some("compact_summary") => MessageExtType::Compact,
            _ => MessageExtType::Default,
        }
    }

    fn emit_diff_markers<F>(&self, on_event: &mut F)
    where
        F: FnMut(HarnessMsg),
    {
        for part in self.content.custom_parts() {
            if let Some(diff) = DiffView::from_marker(&part.data) {
                on_event(HarnessMsg::DiffView(diff));
            }
        }
    }
}

/// Replay a slice of chat history as `HarnessEvent` callbacks, pairing
/// assistant tool-calls with their following tool-response messages.
///
/// TUI and CLI callers can use this as the single code path for rendering
/// both live turns and previously-saved history.
pub fn replay_messages<F>(
    history: &[ChatMessage],
    metrics: &SessionMetrics,
    model: &ModelDef,
    mut on_event: F,
) where
    F: FnMut(HarnessMsg),
{
    let mut msg_id_counter = 0u32;
    let mut next_msg_id = || {
        let id = msg_id_counter;
        msg_id_counter += 1;
        id
    };
    let mut pending_tool_calls: Vec<(String, String, String)> = Vec::new();
    let mut messages = history.iter().enumerate().peekable();

    while let Some((index, message)) = messages.next() {
        match message.role {
            ChatRole::User => {
                pending_tool_calls.clear();
                let text = message.content.texts().join("");
                if !text.is_empty() {
                    match message.msg_type() {
                        MessageExtType::Plan(plan_id) => {
                            let plan_id = if plan_id.is_empty() {
                                Uuid::now_v7().to_string()
                            } else {
                                plan_id
                            };
                            on_event(HarnessMsg::PlanMessage {
                                plan_id,
                                content: text,
                            });
                        }
                        MessageExtType::Compact => {
                            let msg_id = next_msg_id();
                            on_event(HarnessMsg::CompactStart {
                                msg_id,
                                start_time: 0,
                            });
                            on_event(HarnessMsg::CompactSummary {
                                msg_id,
                                content: text,
                            });
                        }
                        MessageExtType::Default => {
                            on_event(HarnessMsg::UserPrompt {
                                msg_id: next_msg_id(),
                                content: text,
                            });
                        }
                    }
                }
                metrics.emit_synthetic_usage(index, model, &mut on_event);
            }
            ChatRole::Assistant => {
                let text = message.content.texts().join("");

                // Emit any stored thinking/reasoning content first
                for part in message.content.parts() {
                    match part {
                        ContentPart::ReasoningContent(text) if !text.is_empty() => {
                            on_event(HarnessMsg::Thinking {
                                msg_id: next_msg_id(),
                                content: text.clone(),
                            });
                        }
                        _ => {}
                    }
                }

                // Collect pending tool calls from this assistant turn
                for tc in message.content.tool_calls() {
                    pending_tool_calls.push((
                        tc.call_id.clone(),
                        tc.fn_name.clone(),
                        tc.fn_arguments.to_string(),
                    ));
                }

                if !text.is_empty() {
                    on_event(HarnessMsg::AgentMessage {
                        msg_id: next_msg_id(),
                        content: text,
                    });
                }
                metrics.emit_response_usage(index, model, &mut on_event);

                // Match consecutive Tool-role response messages to the pending
                // tool calls in order.
                loop {
                    let is_tool = match messages.peek() {
                        Some((_, m)) => m.role == ChatRole::Tool,
                        None => false,
                    };
                    if !is_tool {
                        break;
                    }
                    let (next_index, next_msg) = messages.next().unwrap();
                    let responses: Vec<&genai::chat::ToolResponse> =
                        next_msg.content.tool_responses();
                    let status = next_msg.tool_status();
                    for resp in responses {
                        if let Some((call_id, name, args)) = pending_tool_calls.first() {
                            on_event(HarnessMsg::ToolCall {
                                call_id: call_id.clone(),
                                name: name.clone(),
                                arguments: (*args).clone(),
                                start_time: 0,
                            });
                            on_event(HarnessMsg::ToolResult {
                                call_id: resp.call_id.clone(),
                                name: name.clone(),
                                result: resp.content.clone(),
                                status,
                            });
                            pending_tool_calls.remove(0);
                        }
                    }
                    next_msg.emit_diff_markers(&mut on_event);
                    metrics.emit_synthetic_usage(next_index, model, &mut on_event);
                }

                // Any remaining unmatched calls — emit with empty result so
                // the UI always renders something.
                for (call_id, name, args) in pending_tool_calls.drain(..) {
                    on_event(HarnessMsg::ToolCall {
                        call_id: call_id.clone(),
                        name: name.clone(),
                        arguments: args,
                        start_time: 0,
                    });
                    on_event(HarnessMsg::ToolResult {
                        call_id,
                        name,
                        result: String::new(),
                        status: ToolStatus::Valid,
                    });
                }
            }
            ChatRole::Tool => {
                // Unmatched tool response — display inline as agent text.
                let text = message.content.texts().join("");
                if !text.is_empty() {
                    on_event(HarnessMsg::AgentMessage {
                        msg_id: next_msg_id(),
                        content: text,
                    });
                }
                for tr in message.content.tool_responses() {
                    on_event(HarnessMsg::AgentMessage {
                        msg_id: next_msg_id(),
                        content: format!("[tool {}]: {}", tr.call_id, tr.content),
                    });
                }
                message.emit_diff_markers(&mut on_event);
                metrics.emit_synthetic_usage(index, model, &mut on_event);
            }
            ChatRole::System => {
                pending_tool_calls.clear();
                metrics.emit_synthetic_usage(index, model, &mut on_event);
            }
        }
    }
}
