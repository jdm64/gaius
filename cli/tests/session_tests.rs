use gaius::{
    dirs::Dirs,
    harness::metrics::SessionMetrics,
    session::{SESSION_VERSION, Session, SessionBlock, SessionFile, SessionFileRef},
    session_legacy::{LegacyLedgerData, LegacySpan},
    token_usage::UsageTotals,
};
use genai::{
    ModelIden,
    adapter::AdapterKind,
    chat::{ChatMessage, ContentPart, MessageContent, Usage},
};
use rmp_serde::Serializer;
use serde::Serialize;
use serde_json::json;
use std::{
    cell::Cell,
    env::{self},
    fs::{self, OpenOptions},
    io::{BufReader, Cursor, Read, Write},
    path::PathBuf,
    rc::Rc,
};
use uuid::Uuid;

#[test]
fn session_round_trips_messages_with_custom_model_data() {
    let custom_data = json!({
        "type": "reasoning.text",
        "text": "All renamed successfully.",
        "format": "unknown",
        "index": 0
    });
    let custom_part = ContentPart::from_custom(
        custom_data.clone(),
        Some(ModelIden::new(
            AdapterKind::OpenAI,
            "xiaomi/mimo-v2.6-flash",
        )),
    );
    let messages = vec![
        ChatMessage::user("Please rename the files."),
        ChatMessage::assistant(MessageContent::from_parts(vec![custom_part])),
    ];

    let proj_file = env::current_dir()
        .unwrap_or_else(|_| PathBuf::new())
        .join("test.mpk");
    let session = Session::new(proj_file.clone());
    let session_file = SessionFile {
        proj_dir: proj_file.clone(),
        messages,
        ..SessionFile::default()
    };

    session
        .serialize_session(&proj_file, session_file.as_ref())
        .expect("save session");
    let loaded = Session::deserialize_session(&proj_file, true).expect("load session");
    std::fs::remove_file(&proj_file).expect("delete test session");

    assert_eq!(loaded._ver, 5);
    assert_eq!(loaded.messages.len(), 2);
    assert_eq!(loaded.messages[0].role, genai::chat::ChatRole::User);
    assert_eq!(loaded.messages[1].role, genai::chat::ChatRole::Assistant);

    let loaded_custom = serde_json::to_value(&loaded.messages[1].content).unwrap();
    assert_eq!(loaded_custom[0]["Custom"]["data"], custom_data);
    assert_eq!(
        loaded_custom[0]["Custom"]["model_iden"]["model_name"]["Shared"],
        "xiaomi/mimo-v2.6-flash"
    );
}

#[test]
fn read_headers_only_reports_prefix_before_torn_tail() {
    let path = std::env::temp_dir().join(format!("gaius-session-headers-{}.mpk", Uuid::now_v7()));
    let session = Session::new(PathBuf::from("/tmp"));
    let messages = vec![ChatMessage::user("hi"), ChatMessage::assistant("hello")];
    let usage = UsageTotals::default();
    let file = SessionFileRef {
        proj_dir: &session.proj,
        messages: &messages,
        totals: &usage,
        usages: &[],
        blocks: &[],
    };
    session.serialize_session(&path, file).unwrap();
    let full_len = fs::metadata(&path).unwrap().len();

    let mut expected = Vec::new();
    Session::encode_version(&mut expected).unwrap();
    SessionBlock::Title(Session::derived_name(&messages))
        .encode(&mut expected)
        .unwrap();
    SessionBlock::Workspace(session.proj.clone())
        .encode(&mut expected)
        .unwrap();

    let mut bytes = fs::read(&path).unwrap();
    bytes.extend_from_slice(&[9, 0, 0, 0, 0xcc]); // torn frame
    fs::write(&path, &bytes).unwrap();

    let (headers, prefix) = Session::deserialize_inner(&path, false).unwrap();
    assert_eq!(headers._ver, SESSION_VERSION);
    assert_eq!(prefix, expected.len() as u64);
    assert!(prefix < full_len);

    let (full, prefix) = Session::deserialize_inner(&path, true).unwrap();
    assert_eq!(full.messages.len(), 2);
    assert_eq!(prefix, full_len);

    fs::remove_file(&path).unwrap();
}

#[test]
fn load_leaves_torn_tail_in_place_until_the_next_append() {
    let dir = env::temp_dir().join(format!("gaius-session-load-{}", Uuid::now_v7()));
    Dirs::set_sessions_dir(Some(dir.clone()));
    let mut session = Session::new(dir.clone());
    let path = Dirs::session_file(session.id.as_deref().unwrap()).unwrap();
    let mut file = SessionFile {
        proj_dir: dir.clone(),
        messages: vec![ChatMessage::user("first")],
        ..SessionFile::default()
    };
    session.save(file.as_ref()).unwrap();
    let original = fs::read(&path).unwrap();
    let next_message = ChatMessage::user("second");
    let blocks = [SessionBlock::Request(vec![next_message.clone()])];
    file.messages.push(next_message);

    for torn_tail in [&[20, 0][..], &[20, 0, 0, 0, 0xcc]] {
        let mut bytes = original.clone();
        bytes.extend_from_slice(torn_tail);
        fs::write(&path, &bytes).unwrap();

        let loaded = session.load().unwrap();
        assert_eq!(loaded.messages.len(), 1);
        assert_eq!(fs::read(&path).unwrap(), bytes);

        session
            .save(SessionFileRef {
                blocks: &blocks,
                ..file.as_ref()
            })
            .unwrap();
        let (loaded, good_len) = Session::deserialize_inner(&path, true).unwrap();
        assert_eq!(loaded.messages.len(), 2);
        assert_eq!(loaded.messages[1].content.first_text(), Some("second"));
        assert_eq!(good_len, fs::metadata(&path).unwrap().len());
    }

    Dirs::set_sessions_dir(None);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn complete_invalid_frames_report_the_offset_and_preserve_the_suffix() {
    let path = env::temp_dir().join(format!("gaius-session-corrupt-{}.mpk", Uuid::now_v7()));
    let session = Session::new(PathBuf::from("/tmp"));
    let file = SessionFile {
        proj_dir: session.proj.clone(),
        messages: vec![ChatMessage::user("first")],
        ..SessionFile::default()
    };
    session.save_to(&path, file.as_ref()).unwrap();
    let original = fs::read(&path).unwrap();
    let mut suffix = Vec::new();
    let blocks = [SessionBlock::Request(vec![ChatMessage::user("later")])];
    blocks[0].encode(&mut suffix).unwrap();

    let mut trailing_bytes = suffix.clone();
    let len = u32::from_le_bytes(trailing_bytes[..4].try_into().unwrap());
    trailing_bytes[..4].copy_from_slice(&(len + 1).to_le_bytes());
    trailing_bytes.push(0xc1);

    for corrupt in [vec![1, 0, 0, 0, 0xc1], trailing_bytes] {
        let mut bytes = original.clone();
        bytes.extend_from_slice(&corrupt);
        bytes.extend_from_slice(&suffix);
        fs::write(&path, &bytes).unwrap();

        // Header-only readers don't inspect history, but a full read and an
        // append both fail rather than silently discarding the valid suffix.
        assert!(Session::deserialize_session(&path, false).is_ok());
        let Err(read_error) = Session::deserialize_session(&path, true) else {
            panic!("full read accepted a complete invalid frame");
        };
        let append_error = session
            .save_to(
                &path,
                SessionFileRef {
                    blocks: &blocks,
                    ..file.as_ref()
                },
            )
            .unwrap_err();
        for error in [read_error, append_error] {
            assert_eq!(
                error.downcast_ref::<std::io::Error>().unwrap().kind(),
                std::io::ErrorKind::InvalidData
            );
            assert!(error.to_string().contains(&format!(
                "invalid session frame at byte {}:",
                original.len()
            )));
        }
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }

    fs::remove_file(&path).unwrap();
}

#[test]
fn response_block_restores_last_prompt_tokens() {
    let path = std::env::temp_dir().join(format!(
        "gaius-session-prompt-tokens-{}.mpk",
        Uuid::now_v7()
    ));
    let session = Session::new(PathBuf::from("/tmp"));
    let initial = vec![ChatMessage::user("first")];
    let totals = UsageTotals::default();

    // The checkpoint has no response usages; the baseline must come
    // from the appended Response block on reload.
    let checkpoint = SessionFileRef {
        proj_dir: &session.proj,
        messages: &initial,
        totals: &totals,
        usages: &[],
        blocks: &[],
    };
    session.save_to(&path, checkpoint).unwrap();

    let usage = Usage {
        prompt_tokens: Some(1234),
        completion_tokens: Some(5),
        ..Usage::default()
    };
    let blocks = vec![
        SessionBlock::Request(vec![ChatMessage::user("second")]),
        SessionBlock::Response {
            message: ChatMessage::assistant("ok"),
            usage: Some(usage.clone()),
            totals: totals.clone(),
        },
    ];
    let mut full = initial.clone();
    full.push(ChatMessage::user("second"));
    full.push(ChatMessage::assistant("ok"));
    let appended = SessionFileRef {
        proj_dir: &session.proj,
        messages: &full,
        totals: &totals,
        usages: &[None, None, Some(usage)],
        blocks: &blocks,
    };
    session.save_to(&path, appended).unwrap();

    let loaded = Session::deserialize_session(&path, true).unwrap();
    assert_eq!(
        SessionMetrics::new(&loaded).last_prompt_tokens(),
        Some(1234)
    );
    let last_msg = loaded.messages.last().unwrap();
    assert_eq!(last_msg.content.joined_texts(), Some("ok".into()));
    fs::remove_file(&path).unwrap();
}

struct MeteredReader<R> {
    inner: R,
    bytes_read: Rc<Cell<usize>>,
}

impl<R: Read> Read for MeteredReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.bytes_read.set(self.bytes_read.get() + n);
        Ok(n)
    }
}

#[test]
fn headers_only_reads_a_bounded_prefix_from_the_underlying_reader() {
    for version in [3, 4, 5] {
        let mut bytes = Vec::new();
        if version == 5 {
            Session::encode_version(&mut bytes).unwrap();
            SessionBlock::Title("title".into())
                .encode(&mut bytes)
                .unwrap();
            SessionBlock::Workspace(PathBuf::from("/workspace"))
                .encode(&mut bytes)
                .unwrap();
        } else {
            let mut ser = Serializer::new(&mut bytes).with_struct_map();
            version.serialize(&mut ser).unwrap();
            "title".serialize(&mut ser).unwrap();
            if version == 4 {
                PathBuf::from("/workspace").serialize(&mut ser).unwrap();
            }
        }
        let header_len = bytes.len();
        bytes.resize(1024 * 1024, 0);
        let count = Rc::new(Cell::new(0));
        let reader = MeteredReader {
            inner: Cursor::new(bytes.clone()),
            bytes_read: count.clone(),
        };
        let (file, prefix) =
            Session::deserialize_reader(BufReader::new(reader), bytes.len() as u64, false).unwrap();
        assert_eq!(file.name, "title");
        assert!(file.messages.is_empty());
        if version == 5 {
            assert_eq!(prefix, header_len as u64);
        }
        assert!(
            count.get() <= 8192,
            "version {version} read {} bytes",
            count.get()
        );
        assert!(count.get() < bytes.len());
    }
}

#[test]
fn legacy_recovery_handles_summary_clipping_and_provider_reset() {
    let messages = vec![
        ChatMessage::user("summary"),
        ChatMessage::assistant("retained"),
        ChatMessage::user("next"),
        ChatMessage::assistant("response"),
        ChatMessage::user("next"),
        ChatMessage::assistant("reset"),
    ];
    let spans = vec![
        LegacySpan {
            start: 0,
            end: 1,
            prompt: None,
            response: Some(5),
        },
        LegacySpan {
            start: 1,
            end: 2,
            prompt: None,
            response: Some(10),
        },
        // The old compactor clipped this prompt span to index 1.
        LegacySpan {
            start: 1,
            end: 3,
            prompt: Some(60),
            response: None,
        },
        LegacySpan {
            start: 3,
            end: 4,
            prompt: None,
            response: Some(20),
        },
        // A provider reset has no prompt span, but the last count survives.
        LegacySpan {
            start: 5,
            end: 6,
            prompt: None,
            response: Some(30),
        },
    ];
    struct TestLedger(Vec<LegacySpan>);
    impl LegacyLedgerData for TestLedger {
        fn spans(&self) -> &[LegacySpan] {
            &self.0
        }
        fn last_index(&self) -> Option<usize> {
            Some(5)
        }
        fn last_tokens(&self) -> Option<i32> {
            Some(40)
        }
    }
    let usage = TestLedger(spans).to_usages(&messages);
    assert_eq!(usage[0].as_ref().unwrap().completion_tokens, Some(5));
    assert_eq!(usage[1].as_ref().unwrap().prompt_tokens, None);
    assert_eq!(usage[3].as_ref().unwrap().prompt_tokens, Some(60));
    assert_eq!(usage[5].as_ref().unwrap().prompt_tokens, Some(40));
    assert_eq!(usage[5].as_ref().unwrap().completion_tokens, Some(30));
}

#[test]
fn legacy_ledgers_recover_response_usage_and_survive_migration() {
    use gaius::{
        harness::{HarnessMsg, history_replay},
        models::ModelDef,
    };
    use serde::Serialize;
    #[derive(Serialize)]
    struct Span {
        start: usize,
        end: usize,
        prompt: Option<i32>,
        response: Option<i32>,
    }
    #[derive(Serialize)]
    struct Ledger {
        spans: Vec<Span>,
        last_prompt_tokens: Option<i32>,
        last_prompt_index: Option<usize>,
        usage: UsageTotals,
    }
    let messages = vec![
        ChatMessage::user("one"),
        ChatMessage::assistant("two"),
        ChatMessage::user("three"),
        ChatMessage::assistant("four"),
    ];
    let ledger = Ledger {
        spans: vec![
            Span {
                start: 0,
                end: 1,
                prompt: Some(100),
                response: None,
            },
            Span {
                start: 1,
                end: 2,
                prompt: None,
                response: Some(25),
            },
            Span {
                start: 1,
                end: 3,
                prompt: Some(60),
                response: None,
            },
            Span {
                start: 3,
                end: 4,
                prompt: None,
                response: Some(40),
            },
        ],
        last_prompt_tokens: Some(160),
        last_prompt_index: Some(3),
        usage: UsageTotals {
            context_tokens: Some(200),
            ..Default::default()
        },
    };
    for version in [3, 4] {
        let path = env::temp_dir().join(format!("gaius-legacy-{version}-{}.mpk", Uuid::now_v7()));
        let mut data = Vec::new();
        let mut ser = rmp_serde::Serializer::new(&mut data).with_struct_map();
        version.serialize(&mut ser).unwrap();
        "legacy".serialize(&mut ser).unwrap();
        if version == 4 {
            PathBuf::from("/project").serialize(&mut ser).unwrap();
        }
        messages.serialize(&mut ser).unwrap();
        ledger.serialize(&mut ser).unwrap();
        fs::write(&path, data).unwrap();
        let loaded = Session::deserialize_session(&path, true).unwrap();
        assert_eq!(loaded.totals, ledger.usage);
        assert_eq!(loaded.usages[1].as_ref().unwrap().prompt_tokens, Some(100));
        assert_eq!(loaded.usages[3].as_ref().unwrap().prompt_tokens, Some(160));
        assert_eq!(
            loaded.usages[3].as_ref().unwrap().completion_tokens,
            Some(40)
        );
        let metrics = SessionMetrics::new(&loaded);
        let mut events = Vec::new();
        history_replay::replay_messages(&loaded.messages, &metrics, &ModelDef::default(), |e| {
            events.push(e)
        });
        let usage: Vec<_> = events
            .into_iter()
            .filter_map(|e| match e {
                HarnessMsg::TokenUsage {
                    prompt, response, ..
                } => Some((prompt, response)),
                _ => None,
            })
            .collect();
        assert_eq!(usage, vec![(Some(100), Some(25)), (Some(60), Some(40))]);
        let session = Session::new(loaded.proj_dir.clone());
        session.serialize_session(&path, loaded.as_ref()).unwrap();
        let migrated = Session::deserialize_session(&path, true).unwrap();
        assert_eq!(migrated.usages, loaded.usages);
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn retry_discards_complete_and_torn_frames_from_failed_append() {
    let path = std::env::temp_dir().join(format!("gaius-retry-{}.mpk", Uuid::now_v7()));
    let session = Session::new(PathBuf::from("/tmp"));
    let totals = UsageTotals::default();
    let mut messages = vec![ChatMessage::user("first")];
    session
        .save_to(
            &path,
            SessionFileRef {
                proj_dir: &session.proj,
                messages: &messages,
                totals: &totals,
                usages: &[],
                blocks: &[],
            },
        )
        .unwrap();

    let blocks = [
        SessionBlock::Request(vec![ChatMessage::user("second")]),
        SessionBlock::Request(vec![ChatMessage::user("third")]),
    ];
    messages.push(ChatMessage::user("second"));
    messages.push(ChatMessage::user("third"));
    let mut partial = Vec::new();
    blocks[0].encode(&mut partial).unwrap();
    partial.extend_from_slice(&[20, 0, 0, 0, 0xcc]); // torn second frame
    OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(&partial)
        .unwrap();
    session.append_dirty.set(true); // simulate a failed write or sync

    session
        .save_to(
            &path,
            SessionFileRef {
                proj_dir: &session.proj,
                messages: &messages,
                totals: &totals,
                usages: &[],
                blocks: &blocks,
            },
        )
        .unwrap();
    let (loaded, good_len) = Session::deserialize_inner(&path, true).unwrap();
    assert_eq!(loaded.messages.len(), 3);
    assert_eq!(loaded.messages[1].content.first_text(), Some("second"));
    assert_eq!(loaded.messages[2].content.first_text(), Some("third"));
    assert_eq!(good_len, fs::metadata(&path).unwrap().len());
    fs::remove_file(path).unwrap();
}
