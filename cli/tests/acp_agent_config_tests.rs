/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use gaius::{
    acp::{
        engine::ACPEngine,
        message_v1::ConfigBuilderV1,
        protocol_v1::ProtocolV1,
        state::{PendingPrompts, SessState},
    },
    actor::HarnessActorClient,
    agents::AgentDefinition,
    config::Config,
    harness::Harness,
    skills::SkillIndex,
};
use std::sync::Arc;

fn engine() -> ACPEngine {
    let config = Arc::new(Config::default());
    let harness = Harness::new(&config, None).unwrap();
    let (actor, actor_rx) = HarnessActorClient::new(harness).unwrap();

    ACPEngine {
        actor,
        replies: actor_rx.replies,
        sess_state: SessState::default(),
        prompts: PendingPrompts::default(),
        initialized: false,
        protocol: Box::new(ProtocolV1),
        config,
        curr_agent: AgentDefinition::default().name,
        models: vec![],
        curr_model: Default::default(),
        skills: SkillIndex::default(),
    }
}

#[tokio::test]
async fn v1_agent_option_lists_agents_and_tracks_selection() {
    let mut engine = engine();

    let value = serde_json::to_value(ConfigBuilderV1::agents(&engine)).unwrap();
    assert_eq!(value["id"], "agent");
    assert_eq!(value["name"], "Agent");
    assert_eq!(value["category"], "mode");
    assert_eq!(value["currentValue"], "basic");
    assert_eq!(value["options"][0]["value"], "basic");
    assert_eq!(value["options"][1]["value"], "minimal");

    engine.set_agent("minimal".into()).await.unwrap();
    assert_eq!(engine.curr_agent, "minimal");
    let value = serde_json::to_value(ConfigBuilderV1::agents(&engine)).unwrap();
    assert_eq!(value["currentValue"], "minimal");
}

#[tokio::test]
async fn set_agent_rejects_an_unknown_agent() {
    let mut engine = engine();

    let err = engine.set_agent("missing".into()).await.unwrap_err();
    assert_eq!(i32::from(err.code), -32602);
}
