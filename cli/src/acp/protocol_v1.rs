/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::{
    acp::{
        engine::ACPEngine, protocol::ACPProtocol, reply, request_v1::ConfigBuilderV1,
        state::PendingPrompts,
    },
    actor::{AnswerSender, FinishedReason},
    commands::Command as GaiusCommand,
    harness::HarnessMsg,
    tools::{engine::ToolStatus, spec::ToolName},
};
use agent_client_protocol::{Client, ConnectionTo, Error, Responder, SentRequest, v1::schema::*};
use serde_json::{Value, from_str};
use uuid::Uuid;

pub struct ProtocolV1;

impl ProtocolV1 {
    fn to_tool_call(call_id: &str, name: &str, args: &str) -> SessionUpdate {
        let tool_name = ToolName::from_name(name);
        let kind = tool_name.map_or(ToolKind::Other, |tool| match tool {
            ToolName::Read => ToolKind::Read,
            ToolName::Write | ToolName::Edit => ToolKind::Edit,
            ToolName::Bash => ToolKind::Execute,
            ToolName::Glob | ToolName::Grep => ToolKind::Search,
            ToolName::WebFetch | ToolName::WebSearch => ToolKind::Fetch,
            _ => ToolKind::Other,
        });
        let json_args = from_str::<Value>(args).unwrap_or_default();
        let title = format!("{} {}", name, ToolName::desc(tool_name, &json_args));
        let tool_call = ToolCall::new(ToolCallId::new(call_id), title)
            .name(name)
            .kind(kind)
            .status(ToolCallStatus::InProgress)
            .raw_input(json_args);

        SessionUpdate::ToolCall(tool_call)
    }

    fn to_tool_result(call_id: &str, result: &str, status: ToolStatus) -> SessionUpdate {
        let status = match status {
            ToolStatus::Valid => ToolCallStatus::Completed,
            ToolStatus::Error | ToolStatus::Failure => ToolCallStatus::Failed,
        };
        let block = ContentBlock::Text(TextContent::new(result));
        let content = vec![ToolCallContent::Content(Content::new(block))];
        let tool_call = ToolCallUpdate::new(
            ToolCallId::new(call_id),
            ToolCallUpdateFields::new().status(status).content(content),
        );

        SessionUpdate::ToolCallUpdate(tool_call)
    }

    pub fn to_update(
        msg: &HarnessMsg,
        session_id: &str,
        is_event: bool,
    ) -> Option<SessionNotification> {
        let text = |s: String| ContentBlock::Text(TextContent::new(s));
        let update = match msg {
            HarnessMsg::UserPrompt { msg_id, content } => {
                if is_event {
                    // live prompt, so client already has it because it sent it.
                    return None;
                }
                SessionUpdate::UserMessageChunk(
                    ContentChunk::new(text(content.clone()))
                        .message_id(MessageId::new(msg_id.to_string())),
                )
            }
            HarnessMsg::AgentMessage { msg_id, content } => SessionUpdate::AgentMessageChunk(
                ContentChunk::new(text(content.clone()))
                    .message_id(MessageId::new(msg_id.to_string())),
            ),
            HarnessMsg::PlanMessage {
                plan_id, content, ..
            } => SessionUpdate::PlanUpdate(PlanUpdate::new(PlanUpdateContent::markdown(
                plan_id.clone(),
                content.clone(),
            ))),
            HarnessMsg::AgentChunk { msg_id, content } => SessionUpdate::AgentMessageChunk(
                ContentChunk::new(text(content.clone()))
                    .message_id(MessageId::new(msg_id.to_string())),
            ),
            HarnessMsg::Thinking { msg_id, content }
            | HarnessMsg::ThinkingChunk { msg_id, content } => SessionUpdate::AgentThoughtChunk(
                ContentChunk::new(text(content.clone()))
                    .message_id(MessageId::new(msg_id.to_string())),
            ),
            HarnessMsg::ToolCall {
                call_id,
                name,
                arguments,
                ..
            } => Self::to_tool_call(call_id, name, arguments),
            HarnessMsg::ToolResult {
                call_id,
                result,
                status,
                ..
            } => Self::to_tool_result(call_id, result, *status),
            HarnessMsg::TokenUsage {
                total, size, cost, ..
            } => {
                if let Some(t) = total
                    && let Some(s) = size
                {
                    let usage = UsageUpdate::new(*t as u64, *s as u64);
                    let usage = match cost {
                        Some(cost) => usage.cost(Cost::new(*cost, "USD")),
                        None => usage,
                    };
                    SessionUpdate::UsageUpdate(usage)
                } else {
                    return None;
                }
            }
            HarnessMsg::CompactStart { msg_id, .. } => SessionUpdate::CompactionUpdate(
                CompactionUpdate::new(msg_id.to_string(), CompactionStatus::InProgress),
            ),
            HarnessMsg::CompactSummary { msg_id, content } => {
                let block = ContentBlock::Text(TextContent::new(content));
                SessionUpdate::CompactionUpdate(
                    CompactionUpdate::new(msg_id.to_string(), CompactionStatus::Completed)
                        .summary(vec![block]),
                )
            }
            HarnessMsg::QueueChanged(size) => SessionUpdate::Notice(Notice::new(
                NoticeSeverity::Info,
                format!("Queued prompts: {size}"),
            )),
            HarnessMsg::SystemMessage(message) => SessionUpdate::Notice(
                Notice::new(NoticeSeverity::Error, "System Message").description(message.clone()),
            ),
            HarnessMsg::ModeChanged(_)
            | HarnessMsg::TurnStarted(_)
            | HarnessMsg::TurnDuration(_)
            | HarnessMsg::DiffView(_)
            | HarnessMsg::AskUser { .. } => return None,
        };
        Some(SessionNotification::new(session_id.to_string(), update))
    }

    pub fn build_ask_request(
        sess_id: String,
        call_id: String,
        title: String,
        options: Vec<String>,
    ) -> CreateElicitationRequest {
        let scope = ElicitationSessionScope::new(sess_id).tool_call_id(call_id.as_str());
        let values = StringPropertySchema::new().enum_values(options);
        let details = StringPropertySchema::new();
        let schema = ElicitationSchema::new()
            .property("Choices", values, true)
            .property("Details", details, false);
        let mode = ElicitationFormMode::new(ElicitationScope::Session(scope), schema);
        CreateElicitationRequest::new(mode, title)
    }

    pub async fn send_ask_reply(
        sent: SentRequest<CreateElicitationResponse>,
        answer_tx: AnswerSender,
    ) {
        let answer = match sent.block_task().await {
            Ok(response) => match response.action {
                ElicitationAction::Accept(accepted) => {
                    let content = accepted.content.unwrap_or_default();
                    let value = |field: &str| {
                        content
                            .get(field)
                            .cloned()
                            .and_then(|value| serde_json::to_value(value).ok())
                            .and_then(|value| value.as_str().map(str::to_owned))
                            .unwrap_or_default()
                    };
                    (value("Choices"), value("Details"))
                }
                ElicitationAction::Decline
                | ElicitationAction::Cancel
                | ElicitationAction::Other(_) => (String::new(), String::new()),
                _ => (String::new(), String::new()),
            },
            Err(_) => (String::new(), String::new()),
        };
        let _ = answer_tx.send(answer);
    }
}

impl ACPProtocol for ProtocolV1 {
    fn send_error_notice(
        &self,
        title: String,
        msg: String,
        sess_id: String,
        cx: &ConnectionTo<Client>,
    ) {
        let note = Notice::new(NoticeSeverity::Error, title).description(msg);
        let _ = cx.send_notification(SessionNotification::new(
            sess_id,
            SessionUpdate::Notice(note),
        ));
    }

    fn send_config_update(
        &self,
        engine: &ACPEngine,
        session_id: &str,
        cx: &ConnectionTo<Client>,
    ) -> Result<(), Error> {
        let update = SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(
            ConfigBuilderV1::all(engine),
        ));
        cx.send_notification(SessionNotification::new(session_id.to_string(), update))
    }

    fn send_commands(
        &self,
        engine: &ACPEngine,
        session_id: &str,
        cx: &ConnectionTo<Client>,
    ) -> Result<(), Error> {
        let mut commands = vec![
            AvailableCommand::new(GaiusCommand::Plan.name(), GaiusCommand::Plan.description()),
            AvailableCommand::new(GaiusCommand::Info.name(), GaiusCommand::Info.description()),
            AvailableCommand::new("models-refresh", "Refresh the available models"),
        ];
        let skills = engine.get_skills();
        commands.extend(skills.into_iter().map(|(name, description)| {
            AvailableCommand::new(format!("sk:{name}"), description.clone())
        }));
        let update = SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(commands));
        cx.send_notification(SessionNotification::new(session_id.to_string(), update))
    }

    fn send_agent_msg(&self, session_id: &str, content: String, cx: &ConnectionTo<Client>) {
        let text = ContentBlock::Text(TextContent::new(content));
        let update = SessionUpdate::AgentMessageChunk(
            ContentChunk::new(text).message_id(MessageId::new(Uuid::now_v7().to_string())),
        );
        let _ = cx.send_notification(SessionNotification::new(session_id.to_string(), update));
    }

    fn send_command_finished(
        &self,
        _session_id: String,
        resp: Responder,
        _cx: &ConnectionTo<Client>,
    ) -> Result<(), Error> {
        reply(resp, PromptResponse::new(StopReason::EndTurn))
    }

    fn is_ack_prompt(&self) -> bool {
        false
    }

    fn ack_prompt(&self, _: u32, _: Box<Responder>) {
        // V1 responds only when the turn finishes in on_turn_finished().
    }

    fn on_message(&self, session_id: String, msg: &HarnessMsg, cx: &ConnectionTo<Client>) {
        if let Some(note) = Self::to_update(msg, &session_id, true) {
            let _ = cx.send_notification(note);
        }
    }

    fn on_ask_user(
        &self,
        sess_id: String,
        call_id: String,
        title: String,
        options: Vec<String>,
        answer_tx: AnswerSender,
        cx: &ConnectionTo<Client>,
    ) {
        let request = Self::build_ask_request(sess_id, call_id, title, options);
        let sent = cx.send_request(request);
        tokio::spawn(async move {
            Self::send_ask_reply(sent, answer_tx).await;
        });
    }

    fn on_cancel(&self, mut responders: Vec<Box<Responder>>) {
        if let Some(responder) = responders.drain(..).next() {
            let _ = reply(*responder, PromptResponse::new(StopReason::Cancelled));
        }
    }

    fn on_turn_finished(
        &self,
        sess_id: String,
        status: FinishedReason,
        pending: &PendingPrompts,
        cx: &ConnectionTo<Client>,
    ) {
        let mut error = None;
        let reason = match status {
            FinishedReason::Done => StopReason::EndTurn,
            FinishedReason::Cancel => StopReason::Cancelled,
            FinishedReason::Error(e) => {
                error = Some(e);
                StopReason::Cancelled
            }
        };

        let msg = PromptResponse::new(reason);
        let msg = if let Some(error_msg) = error {
            self.send_error_notice("Request Failed".into(), error_msg.clone(), sess_id, cx);
            let mut data = Meta::new();
            data.insert("error".to_string(), error_msg.into());
            msg.meta(data)
        } else {
            msg
        };

        pending.ack_first(|responder| {
            let _ = reply(*responder, msg);
        });
    }
}
