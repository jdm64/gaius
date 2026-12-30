/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::harness::{Harness, HarnessMsg, Mode};
use uuid::Uuid;

const CLEAR_OPTION: &str = "Clear Context";
pub const KEEP_OPTION: &str = "Keep Context";
const REFINE_OPTION: &str = "Refine Plan";
const STOP_OPTION: &str = "Stop";
const HOOK_OPTIONS: [&str; 4] = [KEEP_OPTION, CLEAR_OPTION, REFINE_OPTION, STOP_OPTION];
const QUESTION_TITLE: &str = "How to proceed with the plan?";

const SYSTEM_PROMPT: &str =
    "You are in Plan mode. Do not implement the request or modify files or system state.
    Research the request, then you MUST call the plan tool with the final plan.
    The plan must be specific enough to implement and clear enough for the user to evaluate.
    Do not just describe the plan in text; the plan tool call is required.";
const REFINE_PROMPT: &str = "Call the plan tool again making the following changes:";
const IMPLEMENT_PROMPT: &str = "Implement the following plan";
const IMPLEMENT_DETAILS_PROMPT: &str = "Implement the plan with the following changes:";

enum PlanAction {
    Clear(String),
    Keep(String),
    Refine(String),
    Stop,
}

#[derive(Clone, Debug)]
struct PendingPlan {
    id: String,
    text: String,
}

#[derive(Default)]
pub struct PlanHook {
    pending: Option<PendingPlan>,
}

impl PlanHook {
    pub fn record(&mut self, text: String, plan_id: Option<String>) -> String {
        let id = plan_id.unwrap_or(
            self.pending
                .as_ref()
                .map_or(Uuid::now_v7().to_string(), |p| p.id.clone()),
        );
        self.pending = Some(PendingPlan {
            id: id.clone(),
            text,
        });
        id
    }

    pub fn clear_pending(&mut self) {
        self.pending = None;
    }

    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    fn from_str(val: &str) -> Option<PlanAction> {
        let (option, details) = val.split_once('\n').unwrap_or((val, ""));
        let details = details.trim();

        match option.trim() {
            CLEAR_OPTION => Some(PlanAction::Clear(details.to_string())),
            KEEP_OPTION => Some(PlanAction::Keep(details.to_string())),
            REFINE_OPTION => Some(PlanAction::Refine(details.to_string())),
            STOP_OPTION => Some(PlanAction::Stop),
            _ => None,
        }
    }

    fn ask_user() -> HarnessMsg {
        HarnessMsg::AskUser {
            call_id: Uuid::now_v7().to_string(),
            title: QUESTION_TITLE.to_string(),
            options: HOOK_OPTIONS.iter().map(|s| s.to_string()).collect(),
        }
    }

    pub fn sys_prompt() -> String {
        SYSTEM_PROMPT.to_owned()
    }

    fn user_prompt(details: String) -> String {
        if details.is_empty() {
            IMPLEMENT_PROMPT.to_owned()
        } else {
            format!("{} {}", IMPLEMENT_DETAILS_PROMPT, details)
        }
    }

    pub fn run<F>(harness: &mut Harness, mut on_event: F) -> bool
    where
        F: FnMut(HarnessMsg) -> Option<String>,
    {
        if !harness.plan_hook().has_pending() {
            return false;
        }

        let Some(answer) = on_event(Self::ask_user()) else {
            return false;
        };

        let Some(mode) = Self::from_str(answer.as_str()) else {
            return false;
        };

        // Only consume the pending plan after receiving a valid user decision.
        let Some(pending) = harness.plan_hook_mut().pending.take() else {
            return false;
        };
        let plan_text = pending.text;
        let plan_id = pending.id;
        match mode {
            PlanAction::Clear(details) => {
                harness.clear_context();
                harness.send_user_message(Self::user_prompt(details), &mut on_event);
                harness.store_plan_message(plan_id, plan_text);
            }
            PlanAction::Keep(details) => {
                harness.send_user_message(Self::user_prompt(details), &mut on_event);
            }
            PlanAction::Refine(details) => {
                let has_details = !details.is_empty();
                if has_details {
                    let prompt = format!("{} {}", REFINE_PROMPT, details);
                    harness.send_user_message(prompt, &mut on_event);
                }

                // plan mode is still active, but pending is cleared
                // so re-record with the existing plan_id
                harness.plan_hook_mut().record(plan_text, Some(plan_id));
                return !has_details; // no details, stop and let user explain
            }
            PlanAction::Stop => {
                return true;
            }
        }

        harness.set_mode(Mode::Default, &mut on_event);

        false
    }
}
