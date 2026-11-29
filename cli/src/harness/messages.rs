/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use super::{Harness, HarnessMsg};
use crate::tool_engine::ToolResult;
use genai::chat::{ChatMessage, ContentPart, CustomPart, MessageContent, ToolCall, Usage};
use serde_json::json;
use std::error::Error;
use uuid::Uuid;

impl Harness {
    pub fn send_system_message<F>(&self, message: String, on_event: &mut F)
    where
        F: FnMut(HarnessMsg) -> Option<String>,
    {
        on_event(HarnessMsg::SystemMessage(message));
    }

    pub fn send_user_message<F>(&mut self, message: String, on_event: &mut F)
    where
        F: FnMut(HarnessMsg) -> Option<String>,
    {
        let msg_id = self.next_msg_id();
        self.send_user_message_with_id(message, msg_id, on_event);
    }

    pub fn send_user_message_with_id<F>(&mut self, message: String, msg_id: u32, on_event: &mut F)
    where
        F: FnMut(HarnessMsg) -> Option<String>,
    {
        self.history
            .messages
            .push(ChatMessage::user(message.clone()));
        on_event(HarnessMsg::UserPrompt {
            msg_id,
            content: message,
        });
    }

    pub fn send_plan_message<F>(&mut self, message: String, on_event: &mut F)
    where
        F: FnMut(HarnessMsg) -> Option<String>,
    {
        let marker = ContentPart::Custom(CustomPart {
            model_iden: None,
            data: json!("plan"),
        });
        let content = MessageContent::from_parts(vec![marker, ContentPart::Text(message.clone())]);

        self.history.messages.push(ChatMessage::user(content));
        on_event(HarnessMsg::PlanMessage {
            msg_id: self.next_msg_id(),
            content: message,
        });
    }

    pub fn send_skill_message<F>(
        &mut self,
        name: String,
        msg_id: u32,
        mut on_event: F,
    ) -> Result<(), Box<dyn Error>>
    where
        F: FnMut(HarnessMsg) -> Option<String>,
    {
        let skill_command = format!("/skill {}", name);
        self.send_user_message_with_id(skill_command, msg_id, &mut on_event);

        let tc = ToolCall {
            call_id: Uuid::new_v4().to_string(),
            fn_name: "skill".to_string(),
            fn_arguments: json!({ "name": name }),
            thought_signatures: None,
        };
        let assistant_content = MessageContent::from_tool_calls(vec![tc.clone()]);
        self.history
            .messages
            .push(ChatMessage::assistant(assistant_content.clone()));

        if let Some(text) = assistant_content.joined_texts() {
            on_event(HarnessMsg::AgentMessage {
                msg_id: self.next_msg_id(),
                content: text,
            });
        }

        self.send_tool_call_event(&tc, &mut on_event);

        let result = self.tool_engine.load_skill(&name);
        let status = result.status();
        match result {
            ToolResult::Text(text) | ToolResult::Error(text) | ToolResult::Failure(text) => {
                self.send_tool_result_event(&tc, text, status, &mut on_event)
            }
            _ => {
                return Err("Tool engine failed to run skill".into());
            }
        }

        Ok(())
    }

    pub fn drop_queued_prompts<F>(&self, on_event: &mut F)
    where
        F: FnMut(HarnessMsg) -> Option<String>,
    {
        let dropped = self.prompt_queue.clear();
        if dropped > 0 {
            on_event(HarnessMsg::QueueChanged(0));
            let plural = if dropped == 1 { "" } else { "s" };
            on_event(HarnessMsg::SystemMessage(format!(
                "Dropped {dropped} queued prompt{plural}"
            )));
        }
    }

    pub fn record_usage<F>(
        &mut self,
        prompt_idx: usize,
        response_idx: usize,
        usage_opt: Option<Usage>,
        on_event: &mut F,
    ) where
        F: FnMut(HarnessMsg) -> Option<String>,
    {
        let Some(usage) = usage_opt else {
            return;
        };

        let model = self.client.model();
        self.token_usage
            .record_with_event(prompt_idx, response_idx, &usage, model, on_event);
    }

    /// Record the usage of a side request — one whose messages are not part of
    /// the chat history, like the compaction summary call — so its tokens and
    /// cost are counted in the session usage.
    pub fn record_side_usage<F>(&mut self, usage: &Usage, on_event: &mut F)
    where
        F: FnMut(HarnessMsg) -> Option<String>,
    {
        let model = self.client.model();
        self.token_usage
            .record_side_usage(usage, model.pricing.as_ref());
        on_event(HarnessMsg::TokenUsage {
            prompt: usage.prompt_tokens,
            response: usage.completion_tokens,
            // A side request (such as compaction) does not change the active
            // conversation context. `apply_compaction` emits the new total
            // after it replaces the history.
            total: None,
            size: model.context_len,
            cost: self.token_usage.usage().total_cost(),
        });
        self.update_session_info();
    }
}
