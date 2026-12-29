//! 会话列表、选中位置和选择器按键。
use super::Tui;
use crate::session::{self, Session};
use anyhow::Result;
use crossterm::event::KeyCode as Key;
use std::path::{Path, PathBuf};

/// 历史会话选择器，保存可切换的会话列表和当前选中项。
pub(in crate::tui) struct Picker {
    pub(super) items: Vec<(PathBuf, String)>,
    pub(super) index: usize,
}

impl Picker {
    pub(super) fn open(dir: &Path, current: &Path) -> Result<Option<Self>> {
        let items = session::list(dir)?;
        let index = items
            .iter()
            .position(|(path, _)| path == current)
            .unwrap_or(0);
        Ok((!items.is_empty()).then_some(Self { items, index }))
    }
}

impl Tui {
    pub(super) fn handle_picker_key(&mut self, key: Key, cancel: bool) -> bool {
        let Some(picker) = &mut self.picker else {
            return false;
        };
        match key {
            Key::Up => picker.index = picker.index.saturating_sub(1),
            Key::Down => picker.index = (picker.index + 1).min(picker.items.len() - 1),
            Key::Enter => {
                let path = picker.items[picker.index].0.clone();
                if path != self.core.session.path {
                    match Session::load(path) {
                        Ok(session) => self.switch(session),
                        Err(e) => self.note = e.to_string(),
                    }
                }
                self.picker = None;
            }
            _ if cancel || key == Key::Esc => self.picker = None,
            _ => {}
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyEvent, KeyModifiers as Mods};

    #[test]
    fn cancel_preserves_draft_and_enter_switches_sessions() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut app = Tui::open(tmp.path().into())?;
        let current = app.core.session.path.clone();
        let other = Session::new(&app.core.dir)?.path.clone();
        app.editor.insert("草稿");
        let open = KeyEvent::new(Key::Char('l'), Mods::CONTROL);
        app.key(open, 10)?;
        assert!(!app.key(KeyEvent::new(Key::Char('c'), Mods::CONTROL), 10)?);
        assert!(app.picker.is_none());
        assert_eq!(app.core.session.path, current);
        assert_eq!(app.editor.text, "草稿");

        app.key(open, 10)?;
        let picker = app.picker.as_ref().unwrap();
        assert_eq!(picker.items[picker.index].0, current);
        let direction = if picker.index == 0 {
            Key::Down
        } else {
            Key::Up
        };
        app.key(KeyEvent::new(direction, Mods::NONE), 10)?;
        app.key(KeyEvent::new(Key::Enter, Mods::NONE), 10)?;
        assert!(app.picker.is_none());
        assert_eq!(app.core.session.path, other);
        assert!(app.editor.text.is_empty());
        Ok(())
    }
}
