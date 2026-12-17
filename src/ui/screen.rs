use super::{App, Kind};
use crate::api::Effort;
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{DisableBracketedPaste, EnableBracketedPaste},
    execute, queue,
    style::{Color, Print, ResetColor, SetForegroundColor},
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::io::{self, Write};
use unicode_width::UnicodeWidthChar;

// Request button/wheel reports in SGR format without tracking every pointer movement.
const ENABLE_WHEEL: &str = "\x1b[?1000h\x1b[?1006h";
const DISABLE_WHEEL: &str = "\x1b[?1006l\x1b[?1000l";

const AQUA: Color = Color::AnsiValue(80);
const SOFT: Color = Color::AnsiValue(245);
const BLUE: Color = Color::AnsiValue(111);
const GOLD: Color = Color::AnsiValue(215);
const GREEN: Color = Color::AnsiValue(114);
const PLAIN: Color = Color::Reset;
type Row = (Color, String);

fn sanitize(c: char) -> char {
    match c {
        '\t' => ' ',
        '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => '�',
        _ if c.is_control() => '�',
        _ => c,
    }
}

fn fit(text: &str, width: usize) -> String {
    let mut left = width;
    text.chars()
        .map(sanitize)
        .take_while(|c| {
            let w = c.width().unwrap_or(0);
            if w > left {
                return false;
            }
            left -= w;
            true
        })
        .collect()
}

fn columns(text: &str) -> usize {
    text.chars().map(|c| sanitize(c).width().unwrap_or(0)).sum()
}

fn footer(model: &str, effort: Effort, title: &str, path: &str, width: usize) -> String {
    // Keep the effort visible even when the model, title and path need shortening.
    let effort = effort.as_str();
    let available = width - 4 - columns(effort) - 3;
    let left_width = columns(model) + 3 + columns(title);
    let path_budget = (available / 3)
        .max(6)
        .max(available.saturating_sub(left_width));
    let mut right = path.to_owned();
    if columns(path) > path_budget {
        let mut remaining = path_budget - 1;
        let mut start = path.len();
        for (i, c) in path.char_indices().rev() {
            let size = sanitize(c).width().unwrap_or(0);
            if size > remaining {
                break;
            }
            remaining -= size;
            start = i;
        }
        right = format!("…{}", &path[start..]);
    }
    let budget = available - columns(&right) - 3;
    let shorten = |s: &str, limit: usize| {
        if columns(s) > limit {
            format!("{}…", fit(s, limit - 1))
        } else {
            s.to_owned()
        }
    };
    let model = shorten(model, budget - columns(title).min(4));
    let title = shorten(title, budget - columns(&model));
    let left = format!("  {model} · {effort} · {title}");
    let gap = width - columns(&left) - columns(&right);
    format!("{left}{}{right}", " ".repeat(gap))
}

fn wrap(s: &str, width: usize, pos: usize) -> (Vec<String>, (usize, usize)) {
    let mut lines = vec![];
    let mut current = String::new();
    let mut col = 0;
    let mut cursor = (0, 0);
    for (i, c) in s.char_indices() {
        let w = if c == '\n' {
            0
        } else {
            sanitize(c).width().unwrap_or(0)
        };
        if col + w > width {
            lines.push(std::mem::take(&mut current));
            col = 0;
        }
        if i == pos {
            cursor = (col, lines.len());
        }
        if c == '\n' {
            lines.push(std::mem::take(&mut current));
            col = 0;
        } else {
            current.push(sanitize(c));
            col += w;
        }
    }
    if pos == s.len() {
        cursor = (col, lines.len());
    }
    lines.push(current);
    (lines, cursor)
}

fn bubble(rows: &mut Vec<Row>, kind: &Kind, s: &str, width: usize) {
    let (label, color, body) = match kind {
        Kind::User => ("你", BLUE, PLAIN),
        Kind::Assistant => ("tt", AQUA, PLAIN),
        Kind::Tool => ("  ·", SOFT, SOFT),
        Kind::Todo => ("任务", GREEN, GREEN),
        Kind::Notice => ("提示", GOLD, GOLD),
    };
    if matches!(kind, Kind::Tool) {
        rows.push((color, format!("{label}  {s}")));
        return;
    }
    rows.push((color, format!("  {label}")));
    for line in wrap(s, width - 5, usize::MAX).0 {
        rows.push((body, format!("    {line}")));
    }
    rows.push((PLAIN, String::new()));
}

fn transcript(app: &mut App, width: usize, height: usize) -> Vec<Row> {
    let mut rows = vec![];
    if app.session.history.is_empty() {
        rows.push((AQUA, "  开始新对话".into()));
        rows.push((
            SOFT,
            "  当前目录的文件由各对话共享，聊天记录独立保存。".into(),
        ));
        rows.push((PLAIN, String::new()));
        rows.push((PLAIN, "  试试「看看这个项目，告诉我如何运行」".into()));
        rows.push((SOFT, "  输入 /help 查看命令与快捷键".into()));
    }
    if !app.partial.is_empty() {
        bubble(&mut rows, &Kind::Assistant, &app.partial, width);
    }
    if !app.note.is_empty() {
        bubble(&mut rows, &Kind::Notice, &app.note, width);
    }
    // Only wrap the visible tail of long conversations.
    let mut chunks = Vec::new();
    let mut len = rows.len();
    for entry in app.session.history.iter().rev() {
        if len >= height + app.scroll {
            break;
        }
        let mut chunk = vec![];
        bubble(&mut chunk, &entry.kind, &entry.display(), width);
        len += chunk.len();
        chunks.push(chunk);
    }
    app.scroll = app.scroll.min(len.saturating_sub(height));
    let start = len.saturating_sub(height + app.scroll);
    chunks
        .into_iter()
        .rev()
        .flatten()
        .chain(rows)
        .skip(start)
        .take(height)
        .collect()
}

pub struct Screen {
    previous: Vec<Row>,
    height: usize,
}

fn restore() {
    let _ = execute!(
        io::stdout(),
        ResetColor,
        Show,
        Print(DISABLE_WHEEL),
        DisableBracketedPaste,
        LeaveAlternateScreen
    );
    let _ = terminal::disable_raw_mode();
}

impl Drop for Screen {
    fn drop(&mut self) {
        restore();
    }
}

impl Screen {
    pub fn enter() -> io::Result<Self> {
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |e| {
            restore();
            hook(e);
        }));
        terminal::enable_raw_mode()?;
        let screen = Self {
            previous: vec![],
            height: 0,
        };
        execute!(
            io::stdout(),
            EnterAlternateScreen,
            EnableBracketedPaste,
            Print(ENABLE_WHEEL),
            Hide
        )?;
        Ok(screen)
    }
    pub fn reset(&mut self) {
        self.previous.clear();
    }
    pub fn page(&self) -> usize {
        self.height.saturating_sub(10).max(1)
    }

    pub fn render(&mut self, app: &mut App) -> io::Result<()> {
        let (w, h) = terminal::size()?;
        let width = usize::from(w).saturating_sub(1);
        let height = usize::from(h);
        self.height = height;
        if height < 9 || width < 28 {
            return self.draw(vec![(GOLD, "请放大终端 (29 × 9)".into())], None, width);
        }
        let content_height = height - 1;
        let mut rows = Vec::with_capacity(height);
        let mut cursor = None;
        if let Some(picker) = &app.picker {
            let count = content_height - 3;
            let start = (picker.index.saturating_sub(count / 2))
                .min(picker.items.len().saturating_sub(count));
            rows.push((
                AQUA,
                format!(
                    "  工作目录中的对话   {}/{}",
                    picker.index + 1,
                    picker.items.len()
                ),
            ));
            for (i, (path, title)) in picker.items.iter().enumerate().skip(start).take(count) {
                let marker = if *path == app.session.path {
                    "●"
                } else {
                    " "
                };
                let (color, arrow) = if i == picker.index {
                    (AQUA, "›")
                } else {
                    (PLAIN, " ")
                };
                rows.push((color, format!(" {arrow} {marker}  {}  {title}", i + 1)));
            }
            rows.resize(content_height - 2, (PLAIN, String::new()));
            rows.push((SOFT, "─".repeat(width)));
            rows.push((SOFT, "  ↑↓ 选择    Enter 打开    Esc 返回".into()));
        } else if let Some(a) = &mut app.approval {
            let lines = wrap(&a.preview, width - 3, usize::MAX).0;
            let count = content_height - 3;
            a.offset = a.offset.min(lines.len().saturating_sub(count));
            rows.push((
                GOLD,
                format!(
                    "  允许执行此操作？   {}–{} / {}",
                    a.offset + 1,
                    (a.offset + count).min(lines.len()),
                    lines.len()
                ),
            ));
            rows.extend(
                lines
                    .into_iter()
                    .skip(a.offset)
                    .take(count)
                    .map(|l| (PLAIN, format!("  {l}"))),
            );
            rows.resize(content_height - 2, (PLAIN, String::new()));
            rows.push((GOLD, "─".repeat(width)));
            rows.push((GOLD, "  y 允许   n 拒绝   ↑↓ 滚动   Esc 取消本轮".into()));
        } else {
            let (display, pos) = app.editor.display();
            let (lines, (cx, cy)) = wrap(&display, width - 5, pos);
            let count = if app.job.is_some() {
                1
            } else {
                lines.len().min((content_height - 3).min(5))
            };
            let start = cy.saturating_sub(count - 1);
            let body = content_height - 1 - count;
            rows.extend(transcript(app, width, body));
            rows.resize(body, (PLAIN, String::new()));
            rows.push((
                if app.job.is_some() { AQUA } else { SOFT },
                "─".repeat(width),
            ));
            if app.job.is_some() {
                rows.push((AQUA, format!("  ◌  {} …", app.status)));
            } else {
                cursor = Some(((4 + cx) as u16, (rows.len() + cy - start) as u16));
                for (i, line) in lines.into_iter().skip(start).take(count).enumerate() {
                    let prompt = if i == 0 { "  › " } else { "    " };
                    if app.editor.text.is_empty() {
                        rows.push((SOFT, "  › 输入消息…".into()));
                    } else {
                        rows.push((PLAIN, format!("{prompt}{line}")));
                    }
                }
            }
        }
        rows.push((
            AQUA,
            footer(
                &app.config.model,
                app.config.effort,
                &app.session.title,
                &app.root.to_string_lossy(),
                width,
            ),
        ));
        self.draw(rows, cursor, width)
    }

    fn draw(&mut self, rows: Vec<Row>, cursor: Option<(u16, u16)>, width: usize) -> io::Result<()> {
        let mut out = io::BufWriter::new(io::stdout().lock());
        queue!(out, Hide)?;
        if self.previous.len() != rows.len() {
            queue!(out, Clear(ClearType::All))?;
            self.reset();
        }
        for (i, (color, line)) in rows.iter().enumerate() {
            if self.previous.get(i) == rows.get(i) {
                continue;
            }
            queue!(
                out,
                MoveTo(0, i as u16),
                Clear(ClearType::CurrentLine),
                SetForegroundColor(*color),
                Print(fit(line, width)),
                ResetColor
            )?;
        }
        if let Some((x, y)) = cursor {
            queue!(out, MoveTo(x, y), Show)?;
        }
        self.previous = rows;
        out.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn footer_aligns_mixed_width_fields() {
        let path = "/Users/example/开发/项目";
        let line = footer("gpt-5.6", Effort::High, "对话标题", path, 80);
        assert!(line.starts_with("  gpt-5.6 · high · 对话标题  "));
        assert!(line.ends_with(path));
        assert_eq!(columns(&line), 80);
        for width in 28..80 {
            let line = footer(
                "model-with-a-long-name",
                Effort::Medium,
                "很长的对话标题",
                path,
                width,
            );
            assert_eq!(columns(&line), width);
            assert!(line.contains(" · medium · 很") && line.ends_with("/项目"));
        }
    }

    #[test]
    fn wide_input_and_terminal_controls() {
        assert_eq!(
            wrap("你好a", 4, 6),
            (vec!["你好".into(), "a".into()], (0, 1))
        );
        assert_eq!(fit("好好", 3), "好");
        assert!(!fit("a\x1b[2J", 10).contains('\x1b'));
    }
}
