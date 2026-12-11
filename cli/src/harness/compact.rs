/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use super::{Harness, HarnessMsg, history_replay::MessageExt};
use crate::util::time_now;
use genai::chat::{
    ChatMessage, ChatRequest, ChatRole, ContentPart, CustomPart, MessageContent, Usage,
};
use serde_json::json;
use std::error::Error;

const COMPACT_THRESHOLD: f64 = 0.70;
const COMPACT_TAIL_TOKENS: i32 = 24_000;
const DEFAULT_CONTEXT_LEN: i32 = 128_000;

const COMPACT_SYS_PROMPT: &str = "\
You are compacting the context of a coding agent session. Summarize the conversation above \
into handoff notes that let the agent continue the work without losing anything important.

Include:
- the user's requests, goals and any constraints they stated
- decisions made and the reasoning behind them
- files that were read, created or edited, with their paths
- commands run, errors hit and how they were resolved
- unfinished work and the exact next steps

Be factual and concise. Keep file paths, identifiers, names and values exactly as they appear. \
Do not continue the conversation and do not call tools. Reply with the summary only.";

const COMPACT_USER_MESSAGE: &str = "Summarize the conversation above into the handoff notes \
described in your instructions.";

const COMPACT_SUMMARY_HEADER: &str = "The earlier part of this conversation was compacted into \
the following summary to free up context. Continue from where it leaves off.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactOutcome {
    Compacted,
    NothingToCompact,
    Failed,
    Cancelled,
}

impl Harness {
    pub async fn compact<F>(&mut self, on_event: &mut F) -> Result<(), Box<dyn Error>>
    where
        F: FnMut(HarnessMsg) -> Option<String>,
    {
        self.set_cancel(false);
        self.update_session_info();

        let outcome = match Compact::compact_now(self, on_event).await {
            Ok(outcome) => outcome,
            Err(err) => {
                self.drop_queued_prompts(on_event);
                return Err(err);
            }
        };

        match outcome {
            CompactOutcome::NothingToCompact => {
                self.send_system_message("Nothing to compact".to_string(), on_event);
            }
            CompactOutcome::Cancelled => {
                self.send_system_message("Compaction cancelled".to_string(), on_event);
                self.drop_queued_prompts(on_event);
            }
            // A failure already reported itself with a system message.
            CompactOutcome::Failed => self.drop_queued_prompts(on_event),
            CompactOutcome::Compacted => {}
        }

        Ok(())
    }

    pub fn apply_compaction<F>(
        &mut self,
        messages: Vec<ChatMessage>,
        summary_tokens: Option<i32>,
        on_event: &mut F,
    ) -> Result<(), Box<dyn Error>>
    where
        F: FnMut(HarnessMsg) -> Option<String>,
    {
        // Re-estimate the context size from what survived: the summary
        // plus the kept tail. Neither the stale pre-compaction total nor
        // the summary request's own (side) usage may leak into this, or
        // the compaction trigger would fire again on the fresh summary.
        let summary_context_tokens =
            summary_tokens.unwrap_or_else(|| messages.first().map_or(0, estimate_tokens));
        let context_tokens = Some(
            summary_context_tokens + messages.iter().skip(1).map(estimate_tokens).sum::<i32>(),
        );
        let old_message_len = self.history.messages.len();
        let retained_len = messages.len().saturating_sub(1);
        let removed = if retained_len <= old_message_len {
            old_message_len - retained_len
        } else {
            // An unrelated replacement cannot contain an old tail.
            old_message_len
        };
        self.metrics.compact(
            summary_tokens,
            context_tokens,
            old_message_len,
            removed,
            messages.len(),
        );
        self.history.messages = messages;
        self.save_history()?;
        on_event(HarnessMsg::TokenUsage {
            prompt: None,
            response: None,
            total: self.metrics.totals.total_tokens(),
            size: self.client.model().context_len,
            cost: self.metrics.totals.total_cost(),
        });
        Ok(())
    }
}

pub struct Compact;

impl Compact {
    pub async fn maybe_compact<F>(
        harness: &mut Harness,
        on_event: &mut F,
    ) -> Result<CompactOutcome, Box<dyn Error>>
    where
        F: FnMut(HarnessMsg) -> Option<String>,
    {
        if Self::should_compact(harness) {
            Self::compact_now(harness, on_event).await
        } else {
            Ok(CompactOutcome::NothingToCompact)
        }
    }

    pub async fn compact_now<F>(
        harness: &mut Harness,
        on_event: &mut F,
    ) -> Result<CompactOutcome, Box<dyn Error>>
    where
        F: FnMut(HarnessMsg) -> Option<String>,
    {
        let Some(split) = Self::split_point(&harness.history().messages, &harness.metrics.usage)
        else {
            return Ok(CompactOutcome::NothingToCompact);
        };

        let msg_id = harness.next_msg_id();
        on_event(HarnessMsg::CompactStart {
            msg_id,
            start_time: time_now(),
        });

        let older = harness.history().messages[..split].to_vec();
        let (summary, summary_tokens) =
            match Self::request_summary(harness, older, msg_id, on_event).await {
                Ok(result) => result,
                Err(err) => {
                    if harness.is_cancel() {
                        return Ok(CompactOutcome::Cancelled);
                    }
                    on_event(HarnessMsg::SystemMessage(format!(
                        "Context compaction failed: {err}"
                    )));
                    return Ok(CompactOutcome::Failed);
                }
            };

        let compacted = Self::compact_history(&harness.history().messages, split, summary);
        harness.apply_compaction(compacted, summary_tokens, on_event)?;

        Ok(CompactOutcome::Compacted)
    }

    fn should_compact(harness: &Harness) -> bool {
        harness.usage().total_tokens().is_some_and(|tokens| {
            tokens as f64 >= Self::context_len(harness) as f64 * COMPACT_THRESHOLD
        })
    }

    fn context_len(harness: &Harness) -> i32 {
        match harness.client().model().context_len {
            Some(context_len) if context_len > 0 => context_len,
            _ => DEFAULT_CONTEXT_LEN,
        }
    }

    pub fn split_point(messages: &[ChatMessage], usages: &[Option<Usage>]) -> Option<usize> {
        let mut split = tail_start(messages, usages, COMPACT_TAIL_TOKENS)?;
        while split > 0 && split < messages.len() && messages[split].role == ChatRole::Tool {
            split -= 1;
        }

        (split > 0).then_some(split)
    }

    fn request(messages: Vec<ChatMessage>) -> ChatRequest {
        let mut request = ChatRequest::new(messages);
        request.system = Some(COMPACT_SYS_PROMPT.to_string());
        request
            .messages
            .push(ChatMessage::user(COMPACT_USER_MESSAGE.to_string()));

        request
    }

    /// Run the summary request and return the summary text together with the
    /// tokens it cost to generate, so the cost can be attached to the summary
    /// message that replaces the compacted history.
    async fn request_summary<F>(
        harness: &mut Harness,
        messages: Vec<ChatMessage>,
        msg_id: u32,
        on_event: &mut F,
    ) -> Result<(String, Option<i32>), Box<dyn Error>>
    where
        F: FnMut(HarnessMsg) -> Option<String>,
    {
        let content = harness
            .exec_chat_cancellable(Self::request(messages))
            .await?;

        let summary = content
            .content
            .joined_texts()
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
            .ok_or("compaction request returned an empty summary")?;

        // The summary is shown as agent output, with the usage of the summary
        // request rendered under it.
        on_event(HarnessMsg::CompactSummary {
            msg_id,
            content: Self::summary_message_text(&summary),
        });
        harness.record_side_usage(&content.usage, on_event);

        Ok((summary, content.usage.completion_tokens))
    }

    /// The full text of the summary message: the header explaining the
    /// compaction followed by the summary itself.
    fn summary_message_text(summary: &str) -> String {
        format!("{COMPACT_SUMMARY_HEADER}\n\n{summary}")
    }

    pub fn compact_history(
        messages: &[ChatMessage],
        split: usize,
        summary: String,
    ) -> Vec<ChatMessage> {
        let mut compacted = Vec::with_capacity(messages.len() - split + 1);
        // Marker so replay shows the summary as compaction output instead of
        // a user prompt.
        let marker = ContentPart::Custom(CustomPart {
            model_iden: None,
            data: json!("compact_summary"),
        });
        compacted.push(ChatMessage::user(MessageContent::from_parts(vec![
            marker,
            ContentPart::Text(Self::summary_message_text(&summary)),
        ])));
        compacted.extend(messages[split..].iter().cloned());

        compacted
    }
}

pub fn estimate_tokens(message: &ChatMessage) -> i32 {
    (message.size() / 4) as i32
}

/// A token range attributed to messages `[start, end)`.
#[derive(Clone, Copy, Debug)]
struct TokenSpan {
    start: usize,
    end: usize,
    tokens: i32,
}

/// Find the first message index of the most recent `window_tokens` worth of
/// conversation, using provider-reported usage where available.
///
/// Each response's `prompt_tokens` is the provider's context size at request
/// time, so the delta from the previous response attributes the tokens added
/// since then to that message range. `completion_tokens` belongs to the
/// response message. Messages not covered by any span (older formats, a
/// pending tail, a compaction summary) fall back to `estimate_tokens`.
pub fn tail_start(
    messages: &[ChatMessage],
    usages: &[Option<Usage>],
    window_tokens: i32,
) -> Option<usize> {
    if messages.is_empty() {
        return None;
    }

    let mut spans: Vec<TokenSpan> = Vec::new();
    let mut prev_prompt: Option<(usize, i32)> = None;

    for (index, usage_opt) in usages.iter().take(messages.len()).enumerate() {
        let Some(usage) = usage_opt else {
            continue;
        };
        if let Some(prompt_tokens) = usage.prompt_tokens {
            match prev_prompt {
                Some((prev_index, prev_tokens)) if prev_index < index => {
                    let delta = prompt_tokens - prev_tokens;
                    if delta >= 0 {
                        // A prompt on the synthetic summary is only the
                        // pre-compaction baseline, not part of this span.
                        let start = if prev_index == 0 && messages[0].has_compact_summary_marker() {
                            1
                        } else {
                            prev_index
                        };
                        spans.push(TokenSpan {
                            start,
                            end: index,
                            tokens: delta,
                        });
                    }
                }
                None if index > 0 => spans.push(TokenSpan {
                    start: 0,
                    end: index,
                    tokens: prompt_tokens,
                }),
                _ => {}
            }
            prev_prompt = Some((index, prompt_tokens));
        }
        if let Some(completion_tokens) = usage.completion_tokens {
            spans.push(TokenSpan {
                start: index,
                end: index + 1,
                tokens: completion_tokens.max(0),
            });
        }
    }

    // Only fill gaps: a provider span already accounts for its whole range.
    let mut covered = vec![false; messages.len()];
    for span in &spans {
        for slot in covered.iter_mut().take(span.end).skip(span.start) {
            *slot = true;
        }
    }
    for (index, message) in messages.iter().enumerate() {
        if !covered[index] {
            spans.push(TokenSpan {
                start: index,
                end: index + 1,
                tokens: estimate_tokens(message),
            });
        }
    }
    spans.sort_by_key(|span| (span.end, span.start));

    let mut split = messages.len();
    let mut tokens = 0i32;
    for span in spans.iter().rev() {
        if span.end > split {
            continue;
        }
        split = split.min(span.start);
        tokens += span.tokens;
        if tokens >= window_tokens {
            break;
        }
    }

    (split > 0 && split < messages.len()).then_some(split)
}
