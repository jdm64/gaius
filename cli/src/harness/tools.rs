/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use super::{Harness, HarnessMsg};
use crate::{
    diff_view::DiffView,
    render::util::RenderUtil,
    tools::{
        engine::{ToolResult, ToolStatus},
        spec::ToolName,
    },
    util::time_now,
};
use genai::chat::{ChatMessage, ContentPart, CustomPart, ToolCall, ToolResponse};
use serde_json::json;

impl Harness {
    pub async fn call_tools<F>(&mut self, tool_calls: &[ToolCall], on_event: &mut F)
    where
        F: FnMut(HarnessMsg) -> Option<String>,
    {
        let mut completed_plan = None;

        for tc in tool_calls {
            if self.is_cancel() {
                return;
            }

            self.send_tool_call_event(tc, on_event);

            let result = self
                .tool_engine
                .execute(&tc.fn_name, &tc.fn_arguments, self.cancel_handle())
                .await;
            let status = result.status();
            match result {
                ToolResult::Question(title, options) => {
                    let answer = on_event(HarnessMsg::AskUser {
                        call_id: tc.call_id.to_string(),
                        title,
                        options,
                    })
                    .unwrap_or_default();
                    self.send_tool_result_event(tc, answer, status, on_event);
                }
                ToolResult::Text(text) => {
                    if tc.fn_name == ToolName::Plan.as_str() {
                        let plan_text = RenderUtil::plan_to_md(&tc.fn_arguments);
                        let plan_id = self.plan_hook.record(plan_text.clone(), None);
                        completed_plan = Some((plan_id, plan_text));
                    }
                    self.send_tool_result_event(tc, text, status, on_event);
                }
                ToolResult::FileEdit { message, diff } => {
                    self.send_diff_view_event(tc, message, diff, on_event);
                }
                ToolResult::Error(err) | ToolResult::Failure(err) => {
                    self.send_tool_result_event(tc, err, status, on_event);
                }
            }
        }

        if let Some((plan_id, plan_text)) = completed_plan {
            self.send_plan_message(plan_id, plan_text, on_event);
        }
    }

    pub fn send_tool_call_event<F>(&mut self, tc: &ToolCall, on_event: &mut F)
    where
        F: FnMut(HarnessMsg) -> Option<String>,
    {
        on_event(HarnessMsg::ToolCall {
            call_id: tc.call_id.to_string(),
            name: tc.fn_name.to_string(),
            arguments: tc.fn_arguments.to_string(),
            start_time: time_now(),
        });
    }

    pub fn send_tool_result_event<F>(
        &mut self,
        tc: &ToolCall,
        result: String,
        status: ToolStatus,
        on_event: &mut F,
    ) where
        F: FnMut(HarnessMsg) -> Option<String>,
    {
        let result = self.tool_engine.truncate_output(result);
        let mut message: ChatMessage = ToolResponse::new(&tc.call_id, result.clone()).into();
        message.content.push(ContentPart::Custom(CustomPart {
            model_iden: None,
            data: json!({ "tool_error": status as i32 }),
        }));
        self.history.messages.push(message);
        on_event(HarnessMsg::ToolResult {
            call_id: tc.call_id.to_string(),
            name: tc.fn_name.to_string(),
            result,
            status,
        });
    }

    fn send_diff_view_event<F>(
        &mut self,
        tc: &ToolCall,
        result: String,
        diff: DiffView,
        on_event: &mut F,
    ) where
        F: FnMut(HarnessMsg) -> Option<String>,
    {
        let marker = diff.to_part();
        let mut message: ChatMessage = ToolResponse::new(&tc.call_id, result.clone()).into();
        message.content.push(marker);
        self.history.messages.push(message);
        on_event(HarnessMsg::ToolResult {
            call_id: tc.call_id.to_string(),
            name: tc.fn_name.to_string(),
            result,
            status: ToolStatus::Valid,
        });
        on_event(HarnessMsg::DiffView(diff));
    }
}
