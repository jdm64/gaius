use gaius::{
    config::Config,
    dirs::Dirs,
    harness::{Harness, HarnessMsg, compact::Compact},
    session::{Session, SessionFile},
    token_usage::UsageTotals,
};
use genai::chat::{ChatMessage, Usage};
use std::fs;
use uuid::Uuid;

#[test]
fn compaction_appends_a_replace_checkpoint_with_retained_usage() {
    let dir = std::env::temp_dir().join(format!("gaius-compact-{}", Uuid::now_v7()));
    fs::create_dir_all(&dir).unwrap();
    Dirs::set_sessions_dir(Some(dir.clone()));
    let messages = vec![
        ChatMessage::user("one"),
        ChatMessage::assistant("two"),
        ChatMessage::user("three"),
        ChatMessage::assistant("four"),
    ];
    let usage = |prompt, completion| {
        Some(Usage {
            prompt_tokens: Some(prompt),
            completion_tokens: Some(completion),
            ..Usage::default()
        })
    };
    let session = Session::new(dir.clone());
    let id = session.id.clone().unwrap();
    let file = SessionFile {
        proj_dir: dir.clone(),
        messages: messages.clone(),
        usages: vec![None, usage(100, 10), None, usage(150, 20)],
        totals: UsageTotals {
            context_tokens: Some(170),
            ..Default::default()
        },
        ..Default::default()
    };
    session.save(file.as_ref()).unwrap();
    let path = Dirs::session_file(&id).unwrap();
    let original_len = fs::metadata(&path).unwrap().len();
    let mut harness = Harness::new(&Config::default(), Some(id.clone())).unwrap();
    let compacted = Compact::compact_history(&messages, 2, "summary".into());
    harness
        .apply_compaction(compacted, Some(7), &mut |_| None)
        .unwrap();
    assert!(fs::metadata(&path).unwrap().len() > original_len);
    drop(harness);
    let harness = Harness::new(&Config::default(), Some(id)).unwrap();
    let mut events = Vec::new();
    harness.replay_history(|event| events.push(event));
    let usages: Vec<_> = events
        .into_iter()
        .filter_map(|e| match e {
            HarnessMsg::TokenUsage {
                prompt,
                response: Some(response),
                ..
            } => Some((prompt, response)),
            _ => None,
        })
        .collect();
    assert_eq!(usages, vec![(None, 7), (Some(50), 20)]);
    Dirs::set_sessions_dir(None);
    fs::remove_dir_all(dir).unwrap();
}
