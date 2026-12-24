use gaius::{
    dirs::Dirs,
    session::{Session, SessionBlock, SessionFileRef},
    token_usage::UsageTotals,
};
use genai::chat::ChatMessage;
use std::fs;
use uuid::Uuid;

#[test]
fn renaming_an_active_session_preserves_history_on_next_save() {
    let dir = std::env::temp_dir().join(format!("gaius-rename-{}", Uuid::now_v7()));
    Dirs::set_sessions_dir(Some(dir.clone()));

    let session = Session::new(dir.clone());
    let id = session.id.clone().unwrap();
    let path = Dirs::session_file(&id).unwrap();
    let totals = UsageTotals::default();
    let mut messages = vec![ChatMessage::user("hi"), ChatMessage::assistant("hello")];
    let save = |messages: &Vec<ChatMessage>, blocks: &[SessionBlock]| {
        session
            .save(SessionFileRef {
                proj_dir: &session.proj,
                messages,
                totals: &totals,
                usages: &[],
                blocks,
            })
            .unwrap();
    };
    save(&messages, &[]);
    let original_len = fs::metadata(&path).unwrap().len();

    // The picker uses a separate Session instance and replaces the file.
    let mut picker_session = Session::from_named(id).unwrap();
    let long_name = "A much longer name for the active conversation";
    picker_session.rename(long_name.into()).unwrap();
    assert!(fs::metadata(&path).unwrap().len() > original_len);

    messages.push(ChatMessage::user("next"));
    save(
        &messages,
        &[SessionBlock::Request(vec![messages[2].clone()])],
    );
    let (loaded, good_len) = Session::deserialize_inner(&path, true).unwrap();
    assert_eq!(loaded.name, long_name);
    assert_eq!(
        serde_json::to_value(&loaded.messages).unwrap(),
        serde_json::to_value(&messages).unwrap()
    );
    assert_eq!(good_len, fs::metadata(&path).unwrap().len());

    // A shorter replacement must also use the new checkpoint's end.
    picker_session.rename("short".into()).unwrap();
    messages.push(ChatMessage::assistant("done"));
    save(
        &messages,
        &[SessionBlock::Response {
            message: messages[3].clone(),
            usage: None,
            totals: totals.clone(),
        }],
    );
    let (loaded, good_len) = Session::deserialize_inner(&path, true).unwrap();
    assert_eq!(loaded.name, "short");
    assert_eq!(
        serde_json::to_value(&loaded.messages).unwrap(),
        serde_json::to_value(&messages).unwrap()
    );
    assert_eq!(good_len, fs::metadata(&path).unwrap().len());

    Dirs::set_sessions_dir(None);
    fs::remove_dir_all(dir).unwrap();
}
