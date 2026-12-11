/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::models::TokenPrice;
use genai::chat::Usage;
use serde::{Deserialize, Serialize};

pub fn format_arrows(prompt: Option<i32>, response: Option<i32>) -> String {
    let in_tok = prompt.map_or("".to_string(), |t| format!("\u{2191}{}", t));
    let out_tok = response.map_or("".to_string(), |t| format!("\u{2193}{}", t));
    format!("{}{}", in_tok, out_tok)
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageTotals {
    pub context_turns: Option<i32>,
    pub context_tokens: Option<i32>,
    pub session_turns: Option<i32>,
    pub session_input: Option<i32>,
    pub session_output: Option<i32>,
    pub cost_in: Option<f64>,
    pub cost_read: Option<f64>,
    pub cost_out: Option<f64>,
}

impl UsageTotals {
    pub fn add(&mut self, usage: &Usage, pricing: Option<&TokenPrice>) {
        self.accumulate(usage, pricing, true);
    }

    pub fn add_side(&mut self, usage: &Usage, pricing: Option<&TokenPrice>) {
        self.accumulate(usage, pricing, false);
    }

    fn accumulate(&mut self, usage: &Usage, pricing: Option<&TokenPrice>, in_context: bool) {
        if in_context {
            self.context_tokens =
                Some(usage.prompt_tokens.unwrap_or(0) + usage.completion_tokens.unwrap_or(0));
            *self.context_turns.get_or_insert(0) += 1;
        }
        *self.session_turns.get_or_insert(0) += 1;

        if let Some(prompt_tokens) = usage.prompt_tokens {
            self.session_input = Some(self.session_input.unwrap_or(0) + prompt_tokens);
        }
        if let Some(completion_tokens) = usage.completion_tokens {
            self.session_output = Some(self.session_output.unwrap_or(0) + completion_tokens);
        }

        if let Some(pricing) = pricing {
            let cached = usage
                .prompt_tokens_details
                .as_ref()
                .and_then(|d| d.cached_tokens)
                .unwrap_or(0);
            let prompt = usage.prompt_tokens.unwrap_or(0);
            let completion = usage.completion_tokens.unwrap_or(0);
            let non_cached = prompt.saturating_sub(cached);

            if let Some(price_in) = pricing.price_in {
                self.cost_in = Some(self.cost_in.unwrap_or(0.0) + (non_cached as f64 * price_in));
            }
            if let Some(price_read) = pricing.price_read {
                self.cost_read = Some(self.cost_read.unwrap_or(0.0) + (cached as f64 * price_read));
            }
            if let Some(price_out) = pricing.price_out {
                self.cost_out =
                    Some(self.cost_out.unwrap_or(0.0) + (completion as f64 * price_out));
            }
        }
    }

    pub fn total_cost(&self) -> Option<f64> {
        let in_cost = self.cost_in.unwrap_or(0.0);
        let read_cost = self.cost_read.unwrap_or(0.0);
        let out_cost = self.cost_out.unwrap_or(0.0);
        let total = in_cost + read_cost + out_cost;
        if total > 0.0 { Some(total) } else { None }
    }

    pub fn total_tokens(&self) -> Option<i32> {
        self.context_tokens
    }

    pub fn clear(&mut self) {
        self.context_tokens = None;
        self.context_turns = None;
    }

    pub fn reset(&mut self) {
        self.clear();
        self.session_input = None;
        self.session_output = None;
        self.session_turns = None;
        self.cost_in = None;
        self.cost_read = None;
        self.cost_out = None;
    }
}

#[derive(Clone, Debug)]
pub struct SessionInfo {
    pub id: Option<String>,
    pub usage: UsageTotals,
}
