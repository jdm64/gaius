/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::{
    session::{CountingReader, SessionFile},
    token_usage::UsageTotals,
};
use genai::chat::{ChatMessage, ChatRole, Usage};
use rmp_serde::Deserializer;
use serde::Deserialize;
use std::{env::current_dir, error::Error, io::Read};

pub fn deserialize_v4<R: Read>(
    reader: &mut CountingReader<R>,
    file_len: u64,
    read_msgs: bool,
    version: i32,
) -> Result<(SessionFile, u64), Box<dyn Error>> {
    // Versions 1-4 used a fixed sequence of MessagePack values.
    let mut des = Deserializer::new(reader);
    let name: String = Deserialize::deserialize(&mut des)?;
    let proj_dir = if version >= 4 {
        Deserialize::deserialize(&mut des)?
    } else {
        current_dir().unwrap_or_default()
    };
    let messages: Vec<ChatMessage>;
    let totals: UsageTotals;
    let usages: Vec<Option<Usage>>;
    if read_msgs {
        messages = Deserialize::deserialize(&mut des)?;
        if version >= 3 {
            let ledger: LegacyLedger = Deserialize::deserialize(&mut des)?;
            usages = ledger.to_usages(&messages);
            totals = ledger.usage;
        } else if version == 2 {
            let v2: TokenUsageLedgerV2 = Deserialize::deserialize(&mut des)?;
            usages = v2.to_usages(&messages);
            totals = UsageTotals {
                context_tokens: v2.last_total_tokens,
                session_input: v2.last_prompt_tokens,
                ..Default::default()
            };
        } else {
            usages = vec![None; messages.len()];
            totals = UsageTotals::default();
        }
    } else {
        messages = Vec::new();
        usages = Vec::new();
        totals = UsageTotals::default();
    }
    Ok((
        SessionFile {
            _ver: version,
            name,
            proj_dir,
            messages,
            totals,
            usages,
        },
        file_len,
    ))
}

#[derive(Deserialize)]
pub struct LegacySpan {
    pub start: usize,
    pub end: usize,
    pub prompt: Option<i32>,
    pub response: Option<i32>,
}

pub trait LegacyLedgerData {
    fn spans(&self) -> &[LegacySpan];
    fn last_index(&self) -> Option<usize>;
    fn last_tokens(&self) -> Option<i32>;

    /// Legacy prompt spans hold deltas, not absolute provider counts. Rebuild a
    /// cumulative series for replay and tail selection; spans lost to old
    /// compaction or a provider accounting reset cannot be reconstructed exactly.
    fn to_usages(&self, messages: &[ChatMessage]) -> Vec<Option<Usage>> {
        let mut usages = vec![None; messages.len()];
        let mut previous_prompt: Option<(usize, i32)> = None;
        let mut prompt_links = vec![None; messages.len()];
        for span in self.spans() {
            if span.start >= span.end || span.end > messages.len() {
                continue;
            }
            if let Some(prompt) = span.prompt
                && span.end < messages.len()
                && messages[span.end].role == ChatRole::Assistant
            {
                let base = previous_prompt
                    .filter(|(index, _)| *index == span.start)
                    .map_or(0, |(_, tokens)| tokens);
                let cumulative = base.saturating_add(prompt);
                usages[span.end]
                    .get_or_insert_with(Usage::default)
                    .prompt_tokens = Some(cumulative);
                previous_prompt = Some((span.end, cumulative));
                prompt_links[span.end] = Some((span.start, prompt));
            }
            if let Some(response) = span.response
                && span.end == span.start + 1
            {
                usages[span.start]
                    .get_or_insert_with(Usage::default)
                    .completion_tokens = Some(response);
            }
        }
        // The last absolute prompt count is available even after a provider reset
        // or compaction. Walk backwards through linked deltas to recover other
        // absolute counts, stopping where the legacy ledger has a gap.
        if let (Some(mut index), Some(mut tokens)) = (self.last_index(), self.last_tokens())
            && index < messages.len()
            && messages[index].role == ChatRole::Assistant
        {
            usages[index]
                .get_or_insert_with(Usage::default)
                .prompt_tokens = Some(tokens);
            while let Some((previous, delta)) = prompt_links[index] {
                if messages[previous].role != ChatRole::Assistant
                    || (previous != 0
                        && usages[previous]
                            .as_ref()
                            .and_then(|u| u.prompt_tokens)
                            .is_none())
                {
                    // A clipped legacy span can start on an unrelated retained
                    // assistant. Only follow a link to a known prompt (or the
                    // initial response, whose prompt had no preceding span).
                    break;
                }
                let Some(value) = tokens.checked_sub(delta).filter(|v| *v >= 0) else {
                    break;
                };
                index = previous;
                tokens = value;
                usages[index]
                    .get_or_insert_with(Usage::default)
                    .prompt_tokens = Some(tokens);
            }
        }
        usages
    }
}

/// TokenUsageLedger as written by versions 3-4.
#[derive(Deserialize)]
pub struct LegacyLedger {
    spans: Vec<LegacySpan>,
    last_prompt_tokens: Option<i32>,
    last_prompt_index: Option<usize>,
    pub usage: UsageTotals,
}

impl LegacyLedgerData for LegacyLedger {
    fn spans(&self) -> &[LegacySpan] {
        &self.spans
    }

    fn last_index(&self) -> Option<usize> {
        self.last_prompt_index
    }

    fn last_tokens(&self) -> Option<i32> {
        self.last_prompt_tokens
    }
}

#[derive(Deserialize)]
pub struct TokenUsageLedgerV2 {
    spans: Vec<LegacySpan>,
    pub last_prompt_tokens: Option<i32>,
    last_prompt_index: Option<usize>,
    pub last_total_tokens: Option<i32>,
}

impl LegacyLedgerData for TokenUsageLedgerV2 {
    fn spans(&self) -> &[LegacySpan] {
        &self.spans
    }

    fn last_index(&self) -> Option<usize> {
        self.last_prompt_index
    }

    fn last_tokens(&self) -> Option<i32> {
        self.last_prompt_tokens
    }
}
