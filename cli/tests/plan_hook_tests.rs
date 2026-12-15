use gaius::{
    config::Config,
    harness::{
        Harness, HarnessMsg, Mode,
        history_replay::{MessageExt, MessageExtType},
    },
    plan_hook::{KEEP_OPTION, PlanHook},
};

#[test]
fn keeping_a_plan_switches_back_to_default_and_reports_it() {
    let mut harness = Harness::new_without_session(&Config::default()).unwrap();
    let mut events = Vec::new();
    harness.set_mode(Mode::Plan, &mut |event| {
        events.push(event);
        None
    });
    assert_eq!(harness.mode(), Mode::Plan);
    assert_eq!(events, vec![HarnessMsg::ModeChanged(Mode::Plan)]);

    harness.plan_hook_mut().record("the plan".into(), None);
    events.clear();
    let stop = PlanHook::run(&mut harness, |event| {
        events.push(event);
        Some(KEEP_OPTION.to_string())
    });

    assert!(!stop);
    assert_eq!(harness.mode(), Mode::Default);
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, HarnessMsg::ModeChanged(Mode::Default)))
            .count(),
        1
    );
}

#[test]
fn clearing_context_stores_the_plan_without_a_second_update() {
    let mut harness = Harness::new_without_session(&Config::default()).unwrap();
    let mut events = Vec::new();
    harness.set_mode(Mode::Plan, &mut |event| {
        events.push(event);
        None
    });

    let plan_id = harness
        .plan_hook_mut()
        .record("the plan".into(), Some("plan-123".into()));
    harness.store_plan_message(plan_id, "the plan".into());
    events.clear();

    let stop = PlanHook::run(&mut harness, |event| {
        events.push(event);
        Some("Clear Context".to_string())
    });

    assert!(!stop);
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, HarnessMsg::PlanMessage { .. }))
            .count(),
        0
    );

    let stored_plans: Vec<_> = harness
        .history()
        .messages
        .iter()
        .filter(|message| {
            matches!(
                message.msg_type(),
                MessageExtType::Plan(ref id) if id == "plan-123"
            )
        })
        .collect();
    assert_eq!(stored_plans.len(), 1);
}
