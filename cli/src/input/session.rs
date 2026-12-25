/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::{
    actor::HarnessActorClient,
    input::{
        InputMode, PromptEditor,
        picklist::{PickList, PickListFilter},
    },
    session::Session,
    token_usage::SessionInfo,
    tui::TuiApp,
};
use chrono::{DateTime, Local};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::BTreeSet;

impl InputMode {
    pub async fn handle_session(
        app: &mut TuiApp,
        key: KeyEvent,
        mut picker: PickList<SessionPickerRow>,
        actor: &HarnessActorClient,
    ) -> Self {
        app.editor.handle_input_cursor(key);
        match key.code {
            KeyCode::Esc => {
                app.editor.clear_input();
                return Self::PromptInput;
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return Self::Exit;
            }
            KeyCode::Up if !picker.is_empty() => {
                picker.move_up();
            }
            KeyCode::Down if !picker.is_empty() => {
                picker.move_down();
            }
            KeyCode::Enter if !picker.is_empty() => {
                let Some(session) = picker.selected_session() else {
                    return Self::Session { picker };
                };
                if let Some(session_id) = &session.id {
                    if let Err(err) = actor.load_session(session_id.clone()).await {
                        app.editor
                            .set_status(format!("Error loading session: {}", err));
                    }
                } else {
                    app.editor
                        .set_status("Error loading session: missing session id".to_string());
                }
            }
            KeyCode::Char('d')
                if key.modifiers.contains(KeyModifiers::CONTROL) && !picker.is_empty() =>
            {
                let Some(session) = picker.selected_session() else {
                    return Self::Session { picker };
                };
                if let Some(session_id) = &session.id {
                    let display_name = session.display_name();
                    if let Err(e) = Session::delete(session_id) {
                        app.editor
                            .set_status(format!("Error deleting session: {}", e));
                    } else {
                        picker.replace(Session::list(None).to_rows(&app.editor.input));
                        app.editor
                            .set_status(format!("Deleted session: {}", display_name));
                    }
                } else {
                    app.editor
                        .set_status("Error deleting session: missing session id".to_string());
                }
            }
            KeyCode::Char('e')
                if key.modifiers.contains(KeyModifiers::CONTROL) && !picker.is_empty() =>
            {
                let Some(session) = picker.selected_session() else {
                    return Self::Session { picker };
                };
                app.editor.input = session.display_name();
                app.editor.cursor = app.editor.input.chars().count();
                app.editor.set_status("Rename session".to_string());
                return Self::SessionRename { picker };
            }
            KeyCode::Char('o')
                if key.modifiers.contains(KeyModifiers::CONTROL) && !picker.is_empty() =>
            {
                let Some(session) = picker.selected_session() else {
                    return Self::Session { picker };
                };
                match session.export() {
                    Ok(path) => {
                        app.editor
                            .set_status(format!("Exported session to {}", path));
                    }
                    Err(e) => {
                        app.editor
                            .set_status(format!("Error exporting session: {}", e));
                    }
                }
            }
            _ if PromptEditor::input_changed_key(key) => {
                picker.replace(Session::list(None).to_rows(&app.editor.input));
            }
            _ => {}
        };

        Self::Session { picker }
    }

    pub fn handle_session_rename(
        app: &mut TuiApp,
        key: KeyEvent,
        mut picker: PickList<SessionPickerRow>,
    ) -> InputMode {
        match key.code {
            KeyCode::Esc => {
                app.editor.clear_input();
                return InputMode::Session { picker };
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return InputMode::Exit;
            }
            KeyCode::Enter => {
                let new_name = app.editor.input.trim().to_string();
                if new_name.is_empty() {
                    app.editor
                        .set_status("Session name cannot be empty".to_string());
                    return InputMode::SessionRename { picker };
                }

                if picker.is_empty() {
                    app.editor.status_clear_input("No session selected");
                    return InputMode::Session { picker };
                }

                let Some(session) = picker.selected_session_mut() else {
                    app.editor.status_clear_input("No session selected");
                    return InputMode::Session { picker };
                };
                let selected_id = session.id.clone();
                match session.rename(new_name.clone()) {
                    Ok(()) => {
                        picker.replace(Session::list(None).to_rows(""));
                        if let Some(selected_id) = selected_id {
                            picker.selected = picker
                                .filtered
                                .iter()
                                .position(|row_index| {
                                    picker.rows[*row_index].id() == Some(selected_id.clone())
                                })
                                .unwrap_or_else(|| {
                                    picker.selected.min(picker.filtered.len().saturating_sub(1))
                                });
                        }
                        picker.clamp_selected();
                        app.editor
                            .status_clear_input(format!("Renamed session: {}", new_name));
                        return InputMode::Session { picker };
                    }
                    Err(e) => {
                        app.editor
                            .set_status(format!("Error renaming session: {}", e));
                        return InputMode::SessionRename { picker };
                    }
                }
            }
            _ => {
                app.editor.handle_input_cursor(key);
            }
        }

        InputMode::SessionRename { picker }
    }
}

impl PromptEditor {
    pub fn handle_session_info(key: KeyEvent, info: SessionInfo) -> InputMode {
        match key.code {
            KeyCode::Esc | KeyCode::Enter => InputMode::PromptInput,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => InputMode::Exit,
            _ => InputMode::SessionInfo { info },
        }
    }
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

pub trait ToPickList<T> {
    fn to_rows(self, query: &str) -> PickList<T>;
}

impl ToPickList<SessionPickerRow> for Vec<Session> {
    fn to_rows(self, query: &str) -> PickList<SessionPickerRow> {
        let mut rows = Vec::new();
        let mut current_day = None;

        for session in self {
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
