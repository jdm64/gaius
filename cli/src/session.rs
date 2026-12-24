/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::{
    dirs::Dirs,
    input::picklist::{PickList, PickListFilter},
    session_legacy::deserialize_v4,
    token_usage::UsageTotals,
};
use chrono::{DateTime, Local};
use genai::chat::{ChatMessage, ChatRole, MessageContent, Usage};
use rmp_serde::{Deserializer, Serializer};
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    collections::BTreeSet,
    env::current_dir,
    error::Error,
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Read, Write},
    path::{Path, PathBuf},
    time::{self, SystemTime},
};
use uuid::Uuid;

#[derive(Default)]
pub struct SessionFile {
    pub _ver: i32,
    pub name: String,
    pub proj_dir: PathBuf,
    pub messages: Vec<ChatMessage>,
    pub usages: Vec<Option<Usage>>,
    pub totals: UsageTotals,
}

impl SessionFile {
    pub fn as_ref(&self) -> SessionFileRef<'_> {
        SessionFileRef {
            proj_dir: &self.proj_dir,
            messages: &self.messages,
            totals: &self.totals,
            usages: &self.usages,
            blocks: &[],
        }
    }
}

pub struct SessionFileRef<'a> {
    pub proj_dir: &'a PathBuf,
    pub messages: &'a Vec<ChatMessage>,
    pub totals: &'a UsageTotals,
    pub usages: &'a [Option<Usage>],
    pub blocks: &'a [SessionBlock],
}

impl<'a> SessionFileRef<'a> {
    fn encode_blocks(&self) -> Result<Vec<u8>, Box<dyn Error>> {
        let mut out = Vec::new();
        for block in self.blocks {
            block.encode(&mut out)?;
        }
        Ok(out)
    }
}

pub const SESSION_VERSION: i32 = 5;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum SessionBlock {
    Title(String),
    Workspace(PathBuf),
    Request(Vec<ChatMessage>),
    Response {
        message: ChatMessage,
        usage: Option<Usage>,
        totals: UsageTotals,
    },
    Clear {
        totals: UsageTotals,
    },
    Replace {
        messages: Vec<ChatMessage>,
        usages: Vec<Option<Usage>>,
        totals: UsageTotals,
    },
}

impl SessionBlock {
    pub fn encode(&self, out: &mut Vec<u8>) -> Result<(), Box<dyn Error>> {
        let mut buf = Vec::new();
        let mut ser = Serializer::new(&mut buf).with_struct_map();
        self.serialize(&mut ser)?;
        out.extend_from_slice(&(buf.len() as u32).to_le_bytes());
        out.extend_from_slice(&buf);
        Ok(())
    }
}

pub struct Session {
    pub id: Option<String>,
    pub name: Option<String>,
    pub proj: PathBuf,
    pub modified: SystemTime,
    persisted_len: Cell<u64>,
    log_version: Cell<i32>,
    pub append_dirty: Cell<bool>,
}

pub enum SessionPickerRow {
    Header(String),
    Session(Session),
}

impl SessionPickerRow {
    pub fn id(&self) -> Option<String> {
        match self {
            Self::Session(session) => session.id.clone(),
            _ => None,
        }
    }
}

impl PickListFilter for SessionPickerRow {
    fn matches_query(&self, query: &str) -> bool {
        match self {
            Self::Header(_) => false,
            Self::Session(session) => {
                query.is_empty()
                    || session.display_name().to_lowercase().contains(query)
                    || session
                        .id
                        .as_deref()
                        .unwrap_or_default()
                        .to_lowercase()
                        .contains(query)
            }
        }
    }
}

impl PickList<SessionPickerRow> {
    pub fn selected_session(&self) -> Option<&Session> {
        self.selected_row().and_then(|x| match x {
            SessionPickerRow::Session(session) => Some(session),
            SessionPickerRow::Header(_) => None,
        })
    }

    pub fn selected_session_mut(&mut self) -> Option<&mut Session> {
        self.selected_row_mut().and_then(|x| match x {
            SessionPickerRow::Session(session) => Some(session),
            SessionPickerRow::Header(_) => None,
        })
    }

    pub fn display_rows(&self) -> Vec<usize> {
        if self.filtered.is_empty() {
            return Vec::new();
        }

        let selected: BTreeSet<usize> = self.filtered.iter().copied().collect();
        let mut display_rows = Vec::new();
        for (index, row) in self.rows.iter().enumerate() {
            match row {
                SessionPickerRow::Session(_) if selected.contains(&index) => {
                    display_rows.push(index);
                }
                SessionPickerRow::Header(_) => {
                    let has_selected_session = self.rows[index + 1..]
                        .iter()
                        .enumerate()
                        .take_while(|(_, row)| !matches!(row, SessionPickerRow::Header(_)))
                        .any(|(offset, row)| {
                            matches!(row, SessionPickerRow::Session(_))
                                && selected.contains(&(index + 1 + offset))
                        });
                    if has_selected_session {
                        display_rows.push(index);
                    }
                }
                SessionPickerRow::Session(_) => {}
            }
        }
        display_rows
    }
}

impl Session {
    pub fn picker_rows(sessions: Vec<Session>, query: &str) -> PickList<SessionPickerRow> {
        let mut rows = Vec::new();
        let mut current_day = None;

        for session in sessions {
            let date: DateTime<Local> = session.modified.into();
            let day = date.date_naive();
            if current_day != Some(day) {
                rows.push(SessionPickerRow::Header(
                    date.format("%a, %d %b %Y").to_string(),
                ));
                current_day = Some(day);
            }
            rows.push(SessionPickerRow::Session(session));
        }
        let mut picker = PickList::all(rows);
        picker.filter(query);
        picker
    }
}

impl Default for Session {
    fn default() -> Self {
        Self::new(current_dir().unwrap_or_default())
    }
}

impl Session {
    pub fn new(project: PathBuf) -> Self {
        Self {
            id: Some(Uuid::now_v7().to_string()),
            name: None,
            proj: project,
            modified: SystemTime::now(),
            persisted_len: Cell::new(0),
            log_version: Cell::new(0),
            append_dirty: Cell::new(false),
        }
    }

    pub fn from_named(name: String) -> Result<Self, Box<dyn Error>> {
        Dirs::validate_session_id(name.as_str())?;
        Ok(Self {
            id: Some(name),
            name: None,
            proj: current_dir().unwrap_or_default(),
            modified: SystemTime::now(),
            persisted_len: Cell::new(0),
            log_version: Cell::new(0),
            append_dirty: Cell::new(false),
        })
    }

    pub fn new_temp() -> Self {
        Self {
            id: None,
            ..Self::default()
        }
    }

    pub fn fork(&mut self) {
        self.id = Some(Uuid::now_v7().to_string());
        self.persisted_len.set(0);
        self.log_version.set(0);
        self.append_dirty.set(false);
    }

    pub fn deserialize_session(
        path: &Path,
        read_msgs: bool,
    ) -> Result<SessionFile, Box<dyn Error>> {
        Ok(Self::deserialize_inner(path, read_msgs)?.0)
    }

    /// Returns the session file and the byte length of the validated prefix.
    /// An incomplete final frame is ignored; a complete malformed frame is an error.
    pub fn deserialize_inner(
        path: &Path,
        read_msgs: bool,
    ) -> Result<(SessionFile, u64), Box<dyn Error>> {
        let file = File::open(path)?;
        let file_len = file.metadata()?.len();
        Self::deserialize_reader(BufReader::new(file), file_len, read_msgs)
    }

    pub fn deserialize_reader<R: Read>(
        reader: R,
        file_len: u64,
        read_msgs: bool,
    ) -> Result<(SessionFile, u64), Box<dyn Error>> {
        let mut reader = CountingReader {
            inner: reader,
            position: 0,
        };
        let version: i32 = {
            let mut des = Deserializer::new(&mut reader);
            Deserialize::deserialize(&mut des)?
        };
        match version {
            SESSION_VERSION => Self::deserialize_v5(&mut reader, file_len, read_msgs, version),
            ..SESSION_VERSION => deserialize_v4(&mut reader, file_len, read_msgs, version),
            _ => Err(format!("unsupported session version {version}").into()),
        }
    }

    fn deserialize_v5<R: Read>(
        reader: &mut CountingReader<R>,
        file_len: u64,
        read_msgs: bool,
        version: i32,
    ) -> Result<(SessionFile, u64), Box<dyn Error>> {
        let mut name = String::new();
        let mut proj_dir = current_dir().unwrap_or_default();
        let mut messages: Vec<ChatMessage> = Vec::new();
        let mut usages: Vec<Option<Usage>> = Vec::new();
        let mut totals = UsageTotals::default();
        let mut good_len = reader.position;

        while reader.position < file_len {
            let frame_offset = reader.position;
            if file_len - frame_offset < 4 {
                break; // torn length prefix
            }
            let mut prefix = [0; 4];
            if let Err(error) = reader.read_exact(&mut prefix) {
                if error.kind() == std::io::ErrorKind::UnexpectedEof {
                    break;
                }
                return Err(error.into());
            }
            let len = u32::from_le_bytes(prefix) as u64;
            if len > file_len - reader.position {
                break; // torn payload
            }
            // Don't reserve the declared length up front: the underlying file
            // may be shorter than the length observed when it was opened.
            let mut payload = Vec::new();
            reader.take(len).read_to_end(&mut payload)?;
            if (payload.len() as u64) < len {
                break; // torn payload
            }
            let invalid_frame = |reason| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid session frame at byte {frame_offset}: {reason}"),
                )
            };
            let mut remaining = payload.as_slice();
            let block: SessionBlock =
                Deserialize::deserialize(&mut Deserializer::new(&mut remaining))
                    .map_err(|error| invalid_frame(error.to_string()))?;
            if !remaining.is_empty() {
                return Err(invalid_frame("trailing bytes after block".to_string()).into());
            }
            good_len = reader.position;

            match block {
                SessionBlock::Title(value) => name = value,
                SessionBlock::Workspace(value) => {
                    proj_dir = value;
                    if !read_msgs {
                        // Report only the prefix actually consumed,
                        // so a torn tail after Workspace is not
                        // mistaken for a known-good append point.
                        return Ok((
                            SessionFile {
                                _ver: version,
                                name,
                                proj_dir,
                                messages,
                                totals,
                                usages,
                            },
                            good_len,
                        ));
                    }
                }
                SessionBlock::Request(delta) => {
                    usages.resize(usages.len() + delta.len(), None);
                    messages.extend(delta);
                }
                SessionBlock::Response {
                    message,
                    usage: resp_usage,
                    totals: resp_totals,
                } => {
                    messages.push(message);
                    usages.push(resp_usage);
                    totals = resp_totals;
                }
                SessionBlock::Clear {
                    totals: cleared_usage,
                } => {
                    messages.clear();
                    usages.clear();
                    totals = cleared_usage;
                }
                SessionBlock::Replace {
                    messages: replacement_messages,
                    usages: replacement_usages,
                    totals: replacement_usage,
                } => {
                    messages = replacement_messages;
                    usages = replacement_usages;
                    usages.resize(messages.len(), None);
                    totals = replacement_usage;
                }
            }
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
            good_len,
        ))
    }

    pub fn encode_version(mut out: &mut Vec<u8>) -> Result<(), Box<dyn Error>> {
        let mut ser = Serializer::new(&mut out);
        SESSION_VERSION.serialize(&mut ser)?;
        Ok(())
    }

    pub fn serialize_session(
        &self,
        path: &Path,
        session_file: SessionFileRef,
    ) -> Result<(), Box<dyn Error>> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let name = self
            .name
            .clone()
            .unwrap_or_else(|| Self::derived_name(session_file.messages));
        let mut usages = session_file.usages.to_vec();
        usages.resize(session_file.messages.len(), None);
        let blocks = [
            SessionBlock::Title(name),
            SessionBlock::Workspace(session_file.proj_dir.clone()),
            SessionBlock::Replace {
                messages: session_file.messages.clone(),
                usages,
                totals: session_file.totals.clone(),
            },
        ];

        let mut buf = Vec::new();
        Self::encode_version(&mut buf)?;
        for block in blocks {
            block.encode(&mut buf)?;
        }

        let mut file = File::create(path)?;
        file.write_all(&buf)?;
        file.sync_all()?;
        self.persisted_len.set(buf.len() as u64);
        self.log_version.set(SESSION_VERSION);
        self.append_dirty.set(false);
        Ok(())
    }

    pub fn load(&mut self) -> Result<SessionFile, Box<dyn Error>> {
        let Some(session_id) = self.id.clone() else {
            return Ok(SessionFile::default());
        };

        let path = Dirs::session_file(session_id.as_str())?;
        if path.is_file() {
            let (file, good_len) = Self::deserialize_inner(path.as_path(), true)?;
            self.proj = file.proj_dir.clone();
            self.name = Some(file.name.clone());
            self.log_version.set(file._ver);
            self.persisted_len.set(good_len);
            self.append_dirty.set(false);
            // Loading is read-only. A later append can revalidate and remove
            // an incomplete tail before writing.
            Ok(file)
        } else {
            Ok(SessionFile {
                name: self.name.clone().unwrap_or_default(),
                proj_dir: self.proj.clone(),
                ..SessionFile::default()
            })
        }
    }

    pub fn save(&self, session_file: SessionFileRef) -> Result<(), Box<dyn Error>> {
        if let Some(session_id) = &self.id {
            let path = Dirs::session_file(session_id.as_str())?;
            self.save_to(path.as_path(), session_file)?;
        }
        Ok(())
    }

    /// Save to an explicit path. Used by `save` and by tests; `save_history`
    /// in the harness normally goes through `save`.
    pub fn save_to(&self, path: &Path, session_file: SessionFileRef) -> Result<(), Box<dyn Error>> {
        if !path.is_file() || self.log_version.get() != SESSION_VERSION {
            let tmp_path = path.with_extension("tmp");
            self.serialize_session(tmp_path.as_path(), session_file)?;
            fs::rename(tmp_path, path)?;
            return Ok(());
        }

        let buf = session_file.encode_blocks()?;
        if buf.is_empty() {
            return Ok(());
        }

        let file_len = fs::metadata(path)?.len();
        let persisted_len = self.persisted_len.get();
        // Only truncate to the remembered offset when retrying our own failed
        // append. Otherwise the file may have been replaced by a rename (or
        // extended elsewhere), so an old offset is not a valid frame boundary.
        let good_len = if self.append_dirty.get() && persisted_len <= file_len {
            persisted_len
        } else if persisted_len == 0 || persisted_len != file_len {
            Self::deserialize_inner(path, true)?.1
        } else {
            persisted_len
        };
        if good_len != file_len {
            let f = OpenOptions::new().write(true).open(path)?;
            f.set_len(good_len)?;
        }
        // Remember the base before writing so a retry discards the entire
        // batch, including any complete frames written before an error.
        self.persisted_len.set(good_len);
        let mut f = OpenOptions::new().append(true).open(path)?;
        self.append_dirty.set(true);
        f.write_all(&buf)?;
        f.sync_all()?;
        self.persisted_len.set(good_len + buf.len() as u64);
        self.append_dirty.set(false);
        Ok(())
    }

    pub fn list(cwd: Option<&Path>) -> Vec<Session> {
        let dir = match Dirs::sessions_dir() {
            Ok(d) => d,
            Err(_) => return Vec::new(),
        };

        let mut sessions: Vec<(SystemTime, Session)> = std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .filter_map(|entry| entry.ok())
                    .filter_map(|entry| {
                        let path = entry.path();
                        if path.extension()? == "mpk" {
                            let data = Self::deserialize_session(path.as_path(), false).ok()?;
                            if cwd.is_some_and(|cwd| data.proj_dir != cwd) {
                                return None;
                            }
                            let id = path.file_stem()?.to_str().map(|s| s.to_string());
                            let modified = entry
                                .metadata()
                                .and_then(|metadata| metadata.modified())
                                .unwrap_or(time::UNIX_EPOCH);

                            Some((
                                modified,
                                Session {
                                    id,
                                    name: Some(data.name),
                                    proj: data.proj_dir,
                                    modified,
                                    persisted_len: Cell::new(0),
                                    log_version: Cell::new(data._ver),
                                    append_dirty: Cell::new(false),
                                },
                            ))
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        sessions.sort_by(|(a, _), (b, _)| b.cmp(a));
        sessions.into_iter().map(|(_, session)| session).collect()
    }

    pub fn delete(session_id: &str) -> Result<(), Box<dyn Error>> {
        Dirs::validate_session_id(session_id)?;
        let path = Dirs::session_file(session_id)?;
        if path.is_file() {
            std::fs::remove_file(path)?;
        }
        Ok(())
    }

    pub fn exists(session_id: &str) -> bool {
        Dirs::session_file(session_id).is_ok_and(|path| path.is_file())
    }

    pub fn name(session_id: &str) -> Result<String, Box<dyn Error>> {
        let path = Dirs::session_file(session_id)?;
        if path.is_file() {
            let data = Self::deserialize_session(path.as_path(), false)?;
            Ok(data.name)
        } else {
            Err("Session file not found".into())
        }
    }

    pub fn rename(&mut self, new_name: String) -> Result<(), Box<dyn Error>> {
        let Some(session_id) = self.id.clone() else {
            return Err("Cannot rename a session without an id".into());
        };

        let session_file = self.load()?;
        let path = Dirs::session_file(session_id.as_str())?;
        let tmp_path = path.with_extension("tmp");

        self.name = Some(new_name);
        self.serialize_session(tmp_path.as_path(), session_file.as_ref())?;
        fs::rename(&tmp_path, &path)?;

        Ok(())
    }

    pub fn display_name(&self) -> String {
        self.name
            .as_deref()
            .or(self.id.as_deref())
            .unwrap_or("<none>")
            .to_string()
    }

    pub fn export(&self) -> Result<String, Box<dyn Error>> {
        let Some(session_id) = &self.id else {
            return Err("Cannot export a session without an id".into());
        };

        let path = Dirs::session_file(session_id.as_str())?;
        if !path.is_file() {
            return Err("Session file not found".into());
        }

        let data = Self::deserialize_session(path.as_path(), true)?;

        let export_path = current_dir()?.join(format!("{}.json", session_id));
        let export_data = serde_json::json!({
            "version": data._ver,
            "name": data.name,
            "proj_dir": data.proj_dir,
            "messages": data.messages,
            "usage": data.totals,
        });

        let json = serde_json::to_string_pretty(&export_data)?;
        fs::write(&export_path, &json)?;

        Ok(export_path
            .file_name()
            .map_or(session_id.clone(), |f| f.to_string_lossy().to_string()))
    }

    pub fn derived_name(messages: &[ChatMessage]) -> String {
        fn first_text(content: &MessageContent) -> Option<String> {
            content.first_text().map(|s| s.to_string())
        }

        messages
            .iter()
            .find(|m| m.role == ChatRole::User)
            .and_then(|m| first_text(&m.content))
            .map(|s| {
                s.chars()
                    .take(60)
                    .filter(|c| !c.is_control())
                    .collect::<String>()
            })
            .unwrap_or("<unamed>".to_string())
    }
}

pub struct CountingReader<R> {
    inner: R,
    position: u64,
}

impl<R: Read> Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.position += n as u64;
        Ok(n)
    }
}
