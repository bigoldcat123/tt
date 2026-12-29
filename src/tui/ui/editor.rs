//! 输入框编辑、图片占位符和消息组装。
use crate::{
    clipboard::{self, Paste},
    images::{Draft, MARK, MAX_BYTES, MAX_COUNT},
};
use anyhow::{Result, ensure};
use crossterm::event::KeyCode as Key;
use serde_json::{Value, json};
use std::{borrow::Cow, path::Path};

/// 消息编辑器，管理文本、光标和待发送的图片，并按输入顺序组装消息。
#[derive(Default)]
pub(in crate::tui) struct Editor {
    pub(super) text: String,
    pos: usize,
    images: Vec<Draft>,
}

impl Editor {
    pub(super) fn has_images(&self) -> bool {
        !self.images.is_empty()
    }

    pub(super) fn paste_from(&mut self, root: &Path, text: Option<String>) -> Result<()> {
        let remaining = MAX_BYTES - self.images.iter().map(|image| image.size).sum::<usize>();
        let paste = match text {
            Some(s) => clipboard::pasted(root, s, remaining)?,
            None => clipboard::system(root, remaining)?,
        };
        self.paste(paste)
    }

    pub(in crate::tui) fn message(&self) -> (String, Value) {
        if self.has_images() {
            (self.display().0.into_owned(), self.content())
        } else {
            let text = self.text.trim().to_owned();
            (text.clone(), Value::String(text))
        }
    }

    pub(super) fn display(&self) -> (Cow<'_, str>, usize) {
        if self.images.is_empty() {
            return (Cow::Borrowed(&self.text), self.pos);
        }
        const IMAGE: &str = "[image]";
        let cursor = self.pos
            + self.text[..self.pos].matches(MARK).count() * (IMAGE.len() - MARK.len_utf8());
        (Cow::Owned(self.text.replace(MARK, IMAGE)), cursor)
    }

    fn paste(&mut self, paste: Paste) -> Result<()> {
        match paste {
            Paste::Text(s) => self.insert(&s),
            Paste::Images(images) => {
                ensure!(
                    self.images.len() + images.len() <= MAX_COUNT,
                    "每条消息最多 16 张图片"
                );
                let marks = MARK.to_string().repeat(images.len());
                ensure!(self.text.len() + marks.len() <= 32768, "输入框已满");
                let index = self.text[..self.pos].matches(MARK).count();
                self.images.splice(index..index, images);
                self.text.insert_str(self.pos, &marks);
                self.pos += marks.len();
            }
        }
        Ok(())
    }

    fn content(&self) -> Value {
        let mut parts = vec![];
        for (i, text) in self.text.split(MARK).enumerate() {
            if i > 0 {
                parts.push(json!({"type":"input_image","image_url":self.images[i - 1].url}));
            }
            if !text.is_empty() {
                parts.push(json!({"type":"input_text","text":text}));
            }
        }
        Value::Array(parts)
    }

    fn remove(&mut self, start: usize, end: usize) {
        if self.text[start..end].starts_with(MARK) {
            self.images.remove(self.text[..start].matches(MARK).count());
        }
        self.text.drain(start..end);
        self.pos = start;
    }

    pub(super) fn insert(&mut self, s: &str) {
        // Only clipboard image objects can insert the reserved placeholder.
        let clean;
        let s = if s.contains(MARK) {
            clean = s.replace(MARK, "�");
            &clean
        } else {
            s
        };
        let space = 32768 - self.text.len();
        let s = &s[..s.floor_char_boundary(space.min(s.len()))];
        self.text.insert_str(self.pos, s);
        self.pos += s.len();
    }
    pub(super) fn key(&mut self, key: Key, ctrl: bool) {
        let prev = self.text.floor_char_boundary(self.pos.saturating_sub(1));
        let next = self
            .text
            .ceil_char_boundary((self.pos + 1).min(self.text.len()));
        match key {
            Key::Backspace => self.remove(prev, self.pos),
            Key::Delete => self.remove(self.pos, next),
            Key::Home => self.pos = 0,
            Key::End => self.pos = self.text.len(),
            Key::Left => self.pos = prev,
            Key::Right => self.pos = next,
            Key::Char('u') if ctrl => *self = Self::default(),
            Key::Char('j') if ctrl => self.insert("\n"),
            Key::Char(c) if !ctrl && !c.is_control() => self.insert(&c.to_string()),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{message::Kind, session::Session};
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::fs;

    #[test]
    fn paste_edit_persist_and_replay() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let first = dir.join("one.png");
        let second = dir.join("two.png");
        let png=STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=")?;
        fs::write(&first, &png)?;
        fs::write(&second, &png)?;
        let mut editor = Editor::default();
        editor.insert("左边");
        editor.paste(clipboard::pasted(
            dir,
            "one.png\ntwo.png".into(),
            MAX_BYTES,
        )?)?;
        editor.insert("右边");
        assert_eq!(editor.display().0, "左边[image][image]右边");
        editor.key(Key::Left, false);
        editor.key(Key::Left, false);
        editor.key(Key::Backspace, false);
        assert_eq!(editor.display().0, "左边[image]右边");
        editor.key(Key::Left, false);
        editor.paste(clipboard::pasted(dir, "one.png".into(), MAX_BYTES)?)?;
        editor.insert("中间");
        assert_eq!(editor.display().0, "左边[image]中间[image]右边");
        fs::remove_file(&first)?;
        fs::remove_file(&second)?;
        let mut s = Session::new(dir)?;
        s.append_user(editor.display().0.into_owned(), editor.content(), None)?;
        let data = format!("data:image/png;base64,{}", STANDARD.encode(&png));
        assert!(!dir.join("attachments").exists());

        let turn_id = s.history[0].turn.unwrap();
        let entry: Value = serde_json::from_slice(&fs::read(&s.path)?)?;
        assert_eq!(
            entry,
            json!({"kind":"user","turn":turn_id,"text":"左边[image]中间[image]右边"})
        );
        let journal = crate::journal::location(&s.path, turn_id)?;
        let input: Value = serde_json::from_slice(&fs::read(journal)?)?;
        let image = json!({"type":"input_image","image_url":data});
        assert_eq!(
            input,
            json!({"role":"user","content":[
                {"type":"input_text","text":"左边"}, image,
                {"type":"input_text","text":"中间"}, image,
                {"type":"input_text","text":"右边"}
            ]})
        );
        let path = s.path.clone();
        drop(s);
        let mut s = Session::load(path)?;
        assert_eq!(s.history[0].text, editor.display().0);
        let mut turn = crate::history::History::load(&s.path, &false.into())?;
        let first = turn.input.items()?;
        let parts = first[0]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 5);
        assert_eq!(parts[0]["text"], "左边");
        assert_eq!(parts[1]["image_url"], data);
        assert_eq!(parts[2]["text"], "中间");
        assert_eq!(parts[3], parts[1]);
        assert_eq!(parts[4]["text"], "右边");
        s.append(Kind::User, "再次查看".into())?;
        let mut turn = crate::history::History::load(&s.path, &false.into())?;
        assert_eq!(
            turn.input.items()?,
            json!([first[0], {"role":"user","content":"再次查看"}])
        );
        Ok(())
    }

    #[test]
    fn failed_batch_and_cancel_remove_drafts() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        fs::write(dir.join("one.png"), b"\x89PNG\r\n\x1a\n")?;
        fs::write(dir.join("bad.png"), b"not an image")?;
        assert!(clipboard::pasted(dir, "one.png bad.png".into(), MAX_BYTES).is_err());
        assert!(clipboard::pasted(dir, "one.png one.png".into(), 10).is_err());
        assert_eq!(fs::read_dir(dir)?.count(), 2);
        let mut editor = Editor::default();
        editor.paste(clipboard::pasted(dir, "one.png".into(), MAX_BYTES)?)?;
        assert_eq!(fs::read_dir(dir)?.count(), 2);
        editor.key(Key::Home, false);
        editor.key(Key::Delete, false);
        assert_eq!(fs::read_dir(dir)?.count(), 2);
        assert!(editor.images.is_empty());
        Ok(())
    }
}
