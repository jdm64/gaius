/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::{
    harness::HarnessMsg,
    models::ModelDef,
    session::{Session, SessionBlock, SessionFile, SessionFileRef},
    token_usage::UsageTotals,
};
use genai::chat::{ChatMessage, Usage};
use std::error::Error;

#[derive(PartialEq)]
pub enum SaveMode {
    Append,
    Clear,
    Replace,
}

pub struct SessionMetrics {
    pub totals: UsageTotals,
    pub usage: Vec<Option<Usage>>,
    pub pending_blocks: Vec<SessionBlock>,
    pub persisted_up_to: usize,
    pub save_mode: SaveMode,
}

impl SessionMetrics {
    pub fn new(session_file: &SessionFile) -> Self {
        Self {
            totals: session_file.totals.clone(),
            usage: session_file.usages.clone(),
            pending_blocks: Vec::new(),
            persisted_up_to: session_file.messages.len(),
            save_mode: SaveMode::Append,
        }
    }

    pub fn clear(&mut self) {
        self.usage.clear();
        self.totals.clear();
        self.pending_blocks.clear();
        self.persisted_up_to = 0;
        self.save_mode = SaveMode::Clear;
    }

    pub fn reload(&mut self, session_file: &SessionFile) {
        self.totals = session_file.totals.clone();
        self.usage = session_file.usages.clone();
        self.pending_blocks.clear();
        self.persisted_up_to = session_file.messages.len();
        self.save_mode = SaveMode::Append;
    }

    /// Prompt tokens of the most recent response that reported them. Derived
    /// from `usage` so there is no second copy of this state to keep in sync.
    pub fn last_prompt_tokens(&self) -> Option<i32> {
        self.usage
            .iter()
            .rev()
            .find_map(|usage| usage.as_ref()?.prompt_tokens)
    }

    /// Prompt tokens added since the previous response before `index`. A
    /// decrease means the provider reported a different accounting basis, so
    /// there is no meaningful delta to show.
    fn prompt_delta(&self, index: usize, prompt_tokens: Option<i32>) -> Option<i32> {
        let prompt_tokens = prompt_tokens?;
        if index == 0 {
            return None;
        }
        let previous = self
            .usage
            .iter()
            .take(index)
            .rev()
            .find_map(|usage| usage.as_ref()?.prompt_tokens);
        match previous {
            Some(previous) if prompt_tokens >= previous => Some(prompt_tokens - previous),
            Some(_) => None,
            None => Some(prompt_tokens),
        }
    }

    pub fn record_usage<F>(
        &mut self,
        prompt_idx: usize,
        usage: Option<Usage>,
        messages: &[ChatMessage],
        model: &ModelDef,
        on_event: &mut F,
    ) where
        F: FnMut(HarnessMsg) -> Option<String>,
    {
        // Providers may return a default Usage rather than no usage at all.
        // Treat both the same, but still persist the response message.
        let usage = usage.filter(|u| u.prompt_tokens.is_some() || u.completion_tokens.is_some());
        // Apply the usage first so the Response block can snapshot the
        // running totals after this response.
        let prompt_delta = usage
            .as_ref()
            .and_then(|usage| self.prompt_delta(prompt_idx, usage.prompt_tokens));
        if let Some(usage) = &usage {
            self.totals.add(usage, model.pricing.as_ref());
        }

        let response_idx = messages.len() - 1;
        if self.persisted_up_to <= response_idx {
            if self.persisted_up_to < response_idx {
                self.pending_blocks.push(SessionBlock::Request(
                    messages[self.persisted_up_to..response_idx].to_vec(),
                ));
            }
            self.pending_blocks.push(SessionBlock::Response {
                message: messages[response_idx].clone(),
                usage: usage.clone(),
                totals: self.totals.clone(),
            });
            self.usage.resize(response_idx, None);
            self.usage.push(usage.clone());
            self.persisted_up_to = response_idx + 1;
        }

        let Some(usage) = usage else {
            return;
        };
        on_event(HarnessMsg::TokenUsage {
            prompt: prompt_delta,
            response: usage.completion_tokens,
            total: self.totals.context_tokens,
            size: model.context_len,
            cost: self.totals.total_cost(),
        });
    }

    /// Record the usage of a side request — one whose messages are not part of
    /// the chat history, like the compaction summary call — so its tokens and
    /// cost are counted in the session usage.
    pub fn record_side_usage<F>(&mut self, usage: &Usage, model: &ModelDef, on_event: &mut F)
    where
        F: FnMut(HarnessMsg) -> Option<String>,
    {
        self.totals.add_side(usage, model.pricing.as_ref());
        on_event(HarnessMsg::TokenUsage {
            prompt: usage.prompt_tokens,
            response: usage.completion_tokens,
            // A side request (such as compaction) does not change the active
            // conversation context. `apply_compaction` emits the new total
            // after it replaces the history.
            total: None,
            size: model.context_len,
            cost: self.totals.total_cost(),
        });
    }

    /// Emit the prompt delta and completion tokens of a stored response as a
    /// single event. History replay uses this instead of emitting one arrow
    /// for the prompt and another for the response.
    pub fn emit_response_usage<F>(&self, index: usize, model: &ModelDef, on_event: &mut F)
    where
        F: FnMut(HarnessMsg),
    {
        let Some(Some(usage)) = self.usage.get(index) else {
            return;
        };
        let prompt = self.prompt_delta(index, usage.prompt_tokens);
        let response = usage.completion_tokens;
        if prompt.is_none() && response.is_none() {
            return;
        }
        on_event(HarnessMsg::TokenUsage {
            prompt,
            response,
            total: self.totals.context_tokens,
            size: model.context_len,
            cost: self.totals.total_cost(),
        });
    }

    /// Emit the completion tokens stored at a non-assistant message index.
    /// Only the compaction summary message carries one (set when compaction
    /// replaces the history); all other non-response messages have none.
    pub fn emit_synthetic_usage<F>(&self, index: usize, model: &ModelDef, on_event: &mut F)
    where
        F: FnMut(HarnessMsg),
    {
        let Some(Some(usage)) = self.usage.get(index) else {
            return;
        };
        let Some(response) = usage.completion_tokens else {
            return;
        };
        on_event(HarnessMsg::TokenUsage {
            prompt: None,
            response: Some(response),
            total: self.totals.context_tokens,
            size: model.context_len,
            cost: self.totals.total_cost(),
        });
    }

    pub fn compact(
        &mut self,
        summary_tokens: Option<i32>,
        context_tokens: Option<i32>,
        old_message_len: usize,
        removed: usize,
        message_len: usize,
    ) {
        // The new history is a summary followed by the retained old tail.
        // The usage vector may not yet include a pending request tail.
        self.usage.resize(old_message_len, None);
        let retained = if message_len > 0 && removed <= old_message_len {
            self.usage[removed..].to_vec()
        } else {
            Vec::new()
        };
        // Retained prompt counts are absolute provider values. Remember the
        // preceding count on the synthetic summary so the first retained
        // response replays its delta rather than the entire removed context.
        // It is only a baseline, not the summary request's prompt usage.
        let baseline = retained
            .iter()
            .any(|u| u.as_ref().is_some_and(|u| u.prompt_tokens.is_some()))
            .then(|| {
                self.usage[..removed.min(old_message_len)]
                    .iter()
                    .rev()
                    .find_map(|u| u.as_ref()?.prompt_tokens)
            })
            .flatten();
        self.usage = Vec::with_capacity(message_len);
        if message_len > 0 {
            self.usage.push(None);
            self.usage.extend(retained);
        }
        self.usage.resize(message_len, None);
        // Replay keeps the summary's completion tokens as the first
        // message's response usage, mirroring the old summary span.
        if let Some(first) = self.usage.first_mut()
            && (summary_tokens.is_some() || baseline.is_some())
        {
            *first = Some(Usage {
                prompt_tokens: baseline,
                completion_tokens: summary_tokens,
                ..Usage::default()
            });
        }

        self.totals.context_tokens = context_tokens;
        self.save_mode = SaveMode::Replace;
        self.pending_blocks.clear();
        self.persisted_up_to = message_len;
    }

    pub fn save(
        &mut self,
        session: &Session,
        messages: &Vec<ChatMessage>,
    ) -> Result<(), Box<dyn Error>> {
        let mut blocks: Vec<SessionBlock> = Vec::new();
        if self.save_mode == SaveMode::Replace {
            // A checkpoint supersedes everything pending: the Replace
            // snapshot already contains the current history and totals.
            let mut response_usages = self.usage.clone();
            response_usages.resize(messages.len(), None);
            blocks.push(SessionBlock::Replace {
                messages: messages.clone(),
                usages: response_usages,
                totals: self.totals.clone(),
            });
        } else {
            if self.save_mode == SaveMode::Clear {
                blocks.push(SessionBlock::Clear {
                    totals: self.totals.clone(),
                });
            }
            blocks.extend(self.pending_blocks.iter().cloned());
            // Flush any tail that has no following response (tool results,
            // a cancelled prompt, skill/plan messages) as a Request, so it
            // survives a restart instead of being lost.
            if self.persisted_up_to < messages.len() {
                blocks.push(SessionBlock::Request(
                    messages[self.persisted_up_to..].to_vec(),
                ));
            }
        }

        let session_file = SessionFileRef {
            proj_dir: &session.proj,
            messages,
            totals: &self.totals,
            usages: &self.usage,
            blocks: &blocks,
        };

        // On error the pending blocks and checkpoint flags are left intact
        // so the next save retries the same batch; `Session::save`
        // truncates any torn tail before appending, so a retry cannot
        // duplicate what already landed.
        session.save(session_file)?;
        self.pending_blocks.clear();
        self.persisted_up_to = messages.len();
        self.save_mode = SaveMode::Append;
        Ok(())
    }
}
