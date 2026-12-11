/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use super::{Harness, HarnessMsg};
use crate::tool_engine::ToolResult;
use genai::chat::{ChatMessage, ContentPart, CustomPart, MessageContent, ToolCall};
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

    pub fn send_plan_message<F>(&mut self, plan_id: String, message: String, on_event: &mut F)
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
            plan_id,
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
}
