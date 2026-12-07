/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use agent_client_protocol::{
    v1::schema::SessionUpdate as V1Update, v2::schema::SessionUpdate as V2Update,
};
use gaius::{
    acp::{protocol_v1::ProtocolV1, protocol_v2::ProtocolV2},
    harness::HarnessMsg,
};
use serde_json::json;

fn token_usage(total: Option<i32>, size: Option<i32>, cost: Option<f64>) -> HarnessMsg {
    HarnessMsg::TokenUsage {
        prompt: Some(10),
        response: Some(5),
        total,
        size,
        cost,
    }
}

#[test]
fn v1_usage_update_reports_tokens_context_and_cost() {
    let msg = token_usage(Some(123), Some(200_000), Some(0.5));
    let note = ProtocolV1::to_update(&msg, "session", false).unwrap();
    let V1Update::UsageUpdate(usage) = note.update else {
        panic!("expected a usage update")
    };

    assert_eq!(
        serde_json::to_value(usage).unwrap(),
        json!({ "used": 123, "size": 200_000, "cost": { "amount": 0.5, "currency": "USD" } })
    );
}

#[test]
fn v2_usage_update_reports_tokens_context_and_cost() {
    let msg = token_usage(Some(123), Some(200_000), Some(0.5));
    let note = ProtocolV2::to_update(&msg, "session", false).unwrap();
    let V2Update::UsageUpdate(usage) = note.update else {
        panic!("expected a usage update")
    };

    assert_eq!(
        serde_json::to_value(usage).unwrap(),
        json!({ "used": 123, "size": 200_000, "cost": { "amount": 0.5, "currency": "USD" } })
    );
}

#[test]
fn usage_update_omits_cost_when_unavailable() {
    let msg = token_usage(Some(123), Some(200_000), None);

    let v1 = ProtocolV1::to_update(&msg, "session", false).unwrap();
    let V1Update::UsageUpdate(usage) = v1.update else {
        panic!("expected a usage update")
    };
    assert_eq!(
        serde_json::to_value(usage).unwrap(),
        json!({ "used": 123, "size": 200_000 })
    );

    let v2 = ProtocolV2::to_update(&msg, "session", false).unwrap();
    let V2Update::UsageUpdate(usage) = v2.update else {
        panic!("expected a usage update")
    };
    assert_eq!(
        serde_json::to_value(usage).unwrap(),
        json!({ "used": 123, "size": 200_000 })
    );
}

#[test]
fn plan_messages_are_dedicated_plan_updates_in_both_protocols() {
    let msg = HarnessMsg::PlanMessage {
        plan_id: "plan-123".into(),
        content: "# Markdown plan".into(),
    };

    let v1 = ProtocolV1::to_update(&msg, "session", true).unwrap();
    let V1Update::PlanUpdate(update) = v1.update else {
        panic!("expected a v1 plan update")
    };
    assert_eq!(
        serde_json::to_value(update).unwrap(),
        json!({ "plan": { "type": "markdown", "planId": "plan-123", "content": "# Markdown plan" } })
    );

    let v2 = ProtocolV2::to_update(&msg, "session", true).unwrap();
    let V2Update::PlanUpdate(update) = v2.update else {
        panic!("expected a v2 plan update")
    };
    assert_eq!(
        serde_json::to_value(update).unwrap(),
        json!({ "plan": { "type": "markdown", "planId": "plan-123", "content": "# Markdown plan" } })
    );
}

#[test]
fn agent_messages_remain_agent_message_updates() {
    let msg = HarnessMsg::AgentMessage {
        msg_id: 7,
        content: "ordinary response".into(),
    };
    assert!(matches!(
        ProtocolV1::to_update(&msg, "session", true).unwrap().update,
        V1Update::AgentMessageChunk(_)
    ));
    assert!(matches!(
        ProtocolV2::to_update(&msg, "session", true).unwrap().update,
        V2Update::AgentMessage(_)
    ));
}

#[test]
fn usage_update_is_not_sent_without_tokens_or_context_size() {
    for msg in [
        token_usage(None, Some(200_000), Some(0.5)),
        token_usage(Some(123), None, Some(0.5)),
        token_usage(None, None, None),
    ] {
        assert!(ProtocolV1::to_update(&msg, "session", false).is_none());
        assert!(ProtocolV2::to_update(&msg, "session", false).is_none());
    }
}
