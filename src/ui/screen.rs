use super::{App, Kind};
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
        rows.push((PLAIN, String::new()));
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
        bubble(&mut chunk, &entry.kind, &entry.text, width);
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
        let mut rows = vec![
            (
                AQUA,
                format!(
                    "  tt   /   {}   ·   {}",
                    app.config.model, app.session.title
                ),
            ),
            (SOFT, format!("  {}", app.root.display())),
            (SOFT, "─".repeat(width)),
        ];
        let mut cursor = None;
        if let Some(picker) = &app.picker {
            let count = height - 6;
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
            rows.resize(height - 2, (PLAIN, String::new()));
            rows.push((SOFT, "─".repeat(width)));
            rows.push((SOFT, "  ↑↓ 选择    Enter 打开    Esc 返回".into()));
        } else if let Some(a) = &mut app.approval {
            let lines = wrap(&a.preview, width - 3, usize::MAX).0;
            let count = height - 6;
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
            rows.resize(height - 2, (PLAIN, String::new()));
            rows.push((GOLD, "─".repeat(width)));
            rows.push((GOLD, "  y 允许   n 拒绝   ↑↓ 滚动   Esc 取消本轮".into()));
        } else {
            let (lines, (cx, cy)) = wrap(&app.editor.text, width - 5, app.editor.pos);
            let count = lines.len().min((height - 7).min(5));
            let start = cy.saturating_sub(count - 1);
            let body = height - 5 - count;
            rows.extend(transcript(app, width, body));
            rows.resize(3 + body, (PLAIN, String::new()));
            rows.push((
                if app.job.is_some() { AQUA } else { SOFT },
                "─".repeat(width),
            ));
            if app.job.is_some() {
                rows.push((AQUA, format!("  ◌  {} …", app.status)));
                rows.push((SOFT, "  Esc 取消    滚轮或 PgUp/PgDn 滚动".into()));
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
                let hint = if app.scroll > 0 {
                    "  Esc 回到底部   滚轮或 PgDn 向下滚动"
                } else if width < 62 {
                    "  ^N 新建  ^L 对话  /help"
                } else {
                    "  Enter 发送   ^N 新建   ^L 对话   滚轮 历史   /help   ^C 退出"
                };
                rows.push((SOFT, hint.into()));
            }
        }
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
    fn wide_input_and_terminal_controls() {
        assert_eq!(
            wrap("你好a", 4, 6),
            (vec!["你好".into(), "a".into()], (0, 1))
        );
        assert_eq!(fit("好好", 3), "好");
        assert!(!fit("a\x1b[2J", 10).contains('\x1b'));
    }
}
