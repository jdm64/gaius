use gaius::{
    config::Config,
    harness::{Harness, HarnessMsg, Mode},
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
