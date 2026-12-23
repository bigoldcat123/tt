use super::App;
use crate::{api::Effort, message::Kind, skills};
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{DisableBracketedPaste, EnableBracketedPaste, MouseButton, MouseEvent, MouseEventKind},
    execute, queue,
    style::{Attribute, Color, Print, ResetColor, SetAttribute, SetForegroundColor},
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::{
    io::{self, Write},
    ops::Range,
};
use unicode_width::UnicodeWidthChar;

// Report drags and wheel events in SGR format, without idle mouse motion.
const ENABLE_MOUSE: &str = "\x1b[?1002h\x1b[?1006h";
const DISABLE_MOUSE: &str = "\x1b[?1006l\x1b[?1002l";

const AQUA: Color = Color::AnsiValue(80);
const SOFT: Color = Color::AnsiValue(245);
const BLUE: Color = Color::AnsiValue(111);
const GOLD: Color = Color::AnsiValue(215);
const GREEN: Color = Color::AnsiValue(114);
const PLAIN: Color = Color::Reset;
type Row = (Color, Line);
type Point = (usize, usize); // row, display column

#[derive(Clone, Debug, Default, PartialEq)]
struct Line {
    text: String,
    // The prompt and margins are UI decorations. Only hard breaks go on the clipboard.
    prefix: usize,
    continued: bool,
    highlight: Range<usize>,
}

impl From<String> for Line {
    fn from(text: String) -> Self {
        Self {
            text,
            ..Self::default()
        }
    }
}

impl From<&str> for Line {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}

impl Line {
    fn padded(mut self, prefix: &str) -> Self {
        self.text.insert_str(0, prefix);
        self.prefix = prefix.len();
        self
    }

    fn range(&self, row: usize, start: Point, end: Point) -> Range<usize> {
        if start == end || row < start.0 || row > end.0 {
            return 0..0;
        }
        let mut col = columns(&self.text[..self.prefix]);
        let mut first = None;
        for (i, c) in self.text[self.prefix..].char_indices() {
            let width = c.width().unwrap_or(0);
            if width == 0 {
                continue;
            }
            let offset = self.prefix + i;
            if row == end.0 && col > end.1 {
                return first.unwrap_or(offset)..offset;
            }
            col += width;
            if row > start.0 || col > start.1 {
                first.get_or_insert(offset);
            }
        }
        first.unwrap_or(self.text.len())..self.text.len()
    }
}

fn selected_text(rows: &[Row], anchor: Point, tip: Point) -> String {
    let (start, end) = (anchor.min(tip), anchor.max(tip));
    let mut text = String::new();
    for (i, (_, line)) in rows.iter().enumerate().take(end.0 + 1).skip(start.0) {
        if i > start.0 && !line.continued {
            text.push('\n');
        }
        text.push_str(&line.text[line.range(i, start, end)]);
    }
    text
}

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
    let icon = match effort {
        Effort::Low => " 🌛",
        Effort::Medium => " 🌍",
        Effort::High => " 🌞",
    };
    let effort = effort.as_str();
    let available = width - 4 - columns(effort) - 3;
    // Leave at least 15 columns for the model, title, separator and path.
    let icon = if available >= 15 + columns(icon) {
        icon
    } else {
        ""
    };
    let available = available - columns(icon);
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
    let left = format!("  {model} · {effort}{icon} · {title}");
    let gap = width - columns(&left) - columns(&right);
    format!("{left}{}{right}", " ".repeat(gap))
}

fn wrap(s: &str, width: usize, pos: usize) -> (Vec<Line>, (usize, usize)) {
    let mut lines = vec![];
    let mut current = Line::default();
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
            current.continued = true;
            col = 0;
        }
        if i == pos {
            cursor = (col, lines.len());
        }
        if c == '\n' {
            lines.push(std::mem::take(&mut current));
            col = 0;
        } else {
            current.text.push(sanitize(c));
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
        Kind::Reasoning => ("思考过程", SOFT, SOFT),
        Kind::Summary => ("思考摘要", SOFT, SOFT),
        Kind::Assistant => ("tt", AQUA, PLAIN),
        Kind::Tool => ("  ·", SOFT, SOFT),
        Kind::Todo => ("任务", GREEN, GREEN),
        Kind::Notice => ("提示", GOLD, GOLD),
    };
    if matches!(kind, Kind::Tool) {
        rows.push((color, format!("{label}  {s}").into()));
        return;
    }
    rows.push((color, format!("  {label}").into()));
    for line in wrap(s, width - 5, usize::MAX).0 {
        rows.push((body, line.padded("    ")));
    }
    rows.push((PLAIN, Line::default()));
}

// Keep spaces and path separators on soft wraps so selection copies the original text.
fn skill_field(rows: &mut Vec<Row>, color: Color, text: &str, prefix: &str, width: usize) {
    let indent = " ".repeat(columns(prefix));
    let mut line = Line::default();
    let mut used = 0;
    for word in text.split_inclusive([' ', '/']) {
        let size = columns(word);
        let move_word = used > 0 && used + size > width && size <= width;
        for (i, c) in word.chars().map(sanitize).enumerate() {
            let w = c.width().unwrap_or(0);
            if (i == 0 && move_word) || used + w > width {
                let pad = if line.continued { &indent } else { prefix };
                rows.push((color, std::mem::take(&mut line).padded(pad)));
                line.continued = true;
                used = 0;
            }
            line.text.push(c);
            used += w;
        }
    }
    if !line.text.is_empty() {
        let pad = if line.continued { &indent } else { prefix };
        rows.push((color, line.padded(pad)));
    }
}

fn skill_rows(rows: &mut Vec<Row>, list: &skills::Listing, width: usize) {
    let count = list.items.len();
    let more = if list.truncated { "+" } else { "" };
    rows.push((BLUE, format!("  本地 Skills · {count}{more} 项").into()));
    let digits = count.to_string().len();
    let indent = " ".repeat(digits + 4);
    let available = width - indent.len() - 1;
    for (index, skill) in list.items.iter().enumerate() {
        rows.push((PLAIN, Line::default()));
        let prefix = format!("  {:>digits$}. ", index + 1);
        skill_field(rows, AQUA, &skill.name, &prefix, available);
        skill_field(rows, PLAIN, &skill.description, &indent, available.min(96));
        skill_field(rows, SOFT, &skill.path, &indent, available);
    }
    if list.truncated {
        rows.push((GOLD, "  结果已截断，请用 /skills 关键词 筛选".into()));
    }
    rows.push((PLAIN, Line::default()));
}

fn transcript(app: &mut App, width: usize, height: usize) -> Vec<Row> {
    let mut rows = vec![];
    if app.session.history.is_empty() {
        rows.push((AQUA, "  开始新对话".into()));
        rows.push((
            SOFT,
            "  当前目录的文件由各对话共享，聊天记录独立保存。".into(),
        ));
        rows.push((PLAIN, Line::default()));
        rows.push((PLAIN, "  试试「看看这个项目，告诉我如何运行」".into()));
        rows.push((SOFT, "  输入 /help 查看命令与快捷键".into()));
    }
    if !app.summary.trim().is_empty() {
        bubble(&mut rows, &Kind::Summary, &app.summary, width);
    } else if !app.reasoning.trim().is_empty() {
        bubble(&mut rows, &Kind::Reasoning, &app.reasoning, width);
    }
    if !app.partial.is_empty() {
        bubble(&mut rows, &Kind::Assistant, &app.partial, width);
    }
    let list_start = rows.len();
    if let Some(list) = &app.skill_list {
        skill_rows(&mut rows, list, width);
    } else if !app.note.is_empty() {
        bubble(&mut rows, &Kind::Notice, &app.note, width);
    }
    let scroll = app
        .scroll
        .unwrap_or_else(|| (rows.len() - list_start).saturating_sub(height));
    // Only wrap the visible tail of long conversations.
    let mut chunks = Vec::new();
    let mut len = rows.len();
    for entry in app.session.history.iter().rev() {
        if len >= height + scroll {
            break;
        }
        let mut chunk = vec![];
        bubble(&mut chunk, &entry.kind, &entry.text, width);
        len += chunk.len();
        chunks.push(chunk);
    }
    let scroll = scroll.min(len.saturating_sub(height));
    app.scroll = Some(scroll);
    let start = len.saturating_sub(height + scroll);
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
    drag: Option<(Point, Point)>,
    copy_notice: Option<String>,
    height: usize,
}

fn restore() {
    let _ = execute!(
        io::stdout(),
        ResetColor,
        Show,
        Print(DISABLE_MOUSE),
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
            drag: None,
            copy_notice: None,
            height: 0,
        };
        execute!(
            io::stdout(),
            EnterAlternateScreen,
            EnableBracketedPaste,
            Print(ENABLE_MOUSE),
            Hide
        )?;
        Ok(screen)
    }
    pub fn clear_selection(&mut self) {
        self.drag = None;
        self.copy_notice = None;
    }

    pub fn mouse(&mut self, mouse: MouseEvent) {
        let point = (mouse.row as usize, mouse.column as usize);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.copy_notice = None;
                self.drag = Some((point, point));
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some((_, tip)) = &mut self.drag {
                    *tip = point;
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some((anchor, _)) = self.drag.take() {
                    let text = selected_text(&self.previous, anchor, point);
                    if !text.trim().is_empty() {
                        self.copy_notice = Some(match crate::clipboard::copy(&text) {
                            Ok(()) => "已复制".into(),
                            Err(e) => format!("复制失败  {e}"),
                        });
                    }
                }
            }
            _ => {}
        }
    }

    pub fn reset(&mut self) {
        self.clear_selection();
        self.previous.clear();
    }
    pub fn page(&self) -> usize {
        self.height.saturating_sub(10).max(1)
    }

    pub fn render(&mut self, app: &mut App) -> io::Result<()> {
        // Keep the visible rows fixed during a drag, even as the agent streams.
        if let Some((a, b)) = self.drag {
            let mut out = io::BufWriter::new(io::stdout().lock());
            queue!(out, Hide)?;
            for (i, (color, line)) in self.previous.iter_mut().enumerate() {
                let range = line.range(i, a.min(b), a.max(b));
                if line.highlight != range {
                    line.highlight = range;
                    paint(&mut out, i, *color, line)?;
                }
            }
            return out.flush();
        }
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
                )
                .into(),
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
                rows.push((
                    color,
                    format!(" {arrow} {marker}  {}  {title}", i + 1).into(),
                ));
            }
            rows.resize(content_height - 2, (PLAIN, Line::default()));
            rows.push((SOFT, "─".repeat(width).into()));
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
                )
                .into(),
            ));
            rows.extend(
                lines
                    .into_iter()
                    .skip(a.offset)
                    .take(count)
                    .map(|l| (PLAIN, l.padded("  "))),
            );
            rows.resize(content_height - 2, (PLAIN, Line::default()));
            rows.push((GOLD, "─".repeat(width).into()));
            rows.push((GOLD, "  y 允许   n 拒绝   ↑↓ 滚动   Esc 取消本轮".into()));
        } else {
            let (display, pos) = app.editor.display();
            let (lines, (cx, cy)) = wrap(&display, width - 5, pos);
            let count = lines.len().min((content_height - 3).min(5));
            let start = cy.saturating_sub(count - 1);
            let body = content_height - 1 - count;
            rows.extend(transcript(app, width, body));
            rows.resize(body, (PLAIN, Line::default()));
            if let Some(job) = &app.job {
                let mut status = format!("─ {} ", app.status);
                if !job.cancelled() {
                    let hint = "· Enter 打断并发送 ";
                    if columns(&status) + columns(hint) <= width {
                        status.push_str(hint);
                    }
                }
                let rule = "─".repeat(width.saturating_sub(columns(&status)));
                rows.push((AQUA, format!("{status}{rule}").into()));
            } else {
                rows.push((SOFT, "─".repeat(width).into()));
            }
            cursor = Some(((4 + cx) as u16, (rows.len() + cy - start) as u16));
            for (i, line) in lines.into_iter().skip(start).take(count).enumerate() {
                let prompt = if i == 0 { "  › " } else { "    " };
                if app.editor.text.is_empty() {
                    rows.push((SOFT, "  › 输入消息…".into()));
                } else {
                    rows.push((PLAIN, line.padded(prompt)));
                }
            }
        }
        rows.push((
            AQUA,
            footer(
                &app.config.model,
                app.config.effort,
                self.copy_notice.as_deref().unwrap_or(&app.session.title),
                &app.root.to_string_lossy(),
                width,
            )
            .into(),
        ));
        self.draw(rows, cursor, width)
    }

    fn draw(
        &mut self,
        mut rows: Vec<Row>,
        cursor: Option<(u16, u16)>,
        width: usize,
    ) -> io::Result<()> {
        let mut out = io::BufWriter::new(io::stdout().lock());
        queue!(out, Hide)?;
        if self.previous.len() != rows.len() {
            queue!(out, Clear(ClearType::All))?;
            self.reset();
        }
        for (i, row) in rows.iter_mut().enumerate() {
            if self.previous.get(i) == Some(row) {
                continue;
            }
            row.1.text = fit(&row.1.text, width);
            paint(&mut out, i, row.0, &row.1)?;
        }
        if let Some((x, y)) = cursor {
            queue!(out, MoveTo(x, y), Show)?;
        }
        self.previous = rows;
        out.flush()
    }
}

fn paint(out: &mut impl Write, row: usize, color: Color, line: &Line) -> io::Result<()> {
    queue!(
        out,
        MoveTo(0, row as u16),
        Clear(ClearType::CurrentLine),
        SetForegroundColor(color)
    )?;
    let range = line.highlight.clone();
    if range.is_empty() {
        queue!(out, Print(&line.text))?;
    } else {
        queue!(
            out,
            Print(&line.text[..range.start]),
            SetAttribute(Attribute::Reverse),
            Print(&line.text[range.clone()]),
            SetAttribute(Attribute::NoReverse),
            Print(&line.text[range.end..])
        )?;
    }
    queue!(out, ResetColor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skills_wrap_by_word_and_copy_without_decoration() {
        let description = "Migrate React components to Base UI，保留项目结构。";
        let path = ".agents/skills/migrate-radix-to-base/SKILL.md";
        let mut rows = vec![];
        skill_field(&mut rows, AQUA, "migrate", "  1. ", 22);
        skill_field(&mut rows, PLAIN, description, "     ", 22);
        skill_field(&mut rows, SOFT, path, "     ", 22);
        assert_eq!(rows[0].1.text, "  1. migrate");
        assert_eq!(rows[1].1.text.trim_end(), "     Migrate React");
        assert!(rows[2].1.text.starts_with("     components "));
        assert!(rows.iter().all(|(_, line)| columns(&line.text) <= 27));
        assert_eq!(
            selected_text(&rows, (0, 0), (rows.len() - 1, 28)),
            format!("migrate\n{description}\n{path}")
        );
    }

    #[test]
    fn skill_list_opens_at_top_and_scrolls_to_last_path() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut app = App::open(tmp.path().into())?;
        for name in ["first", "second"] {
            let dir = tmp.path().join(".agents/skills").join(name);
            std::fs::create_dir_all(&dir)?;
            std::fs::write(dir.join("SKILL.md"), "# No description")?;
        }
        app.command("/skills")?;
        let top = transcript(&mut app, 48, 5);
        assert_eq!(top[0].1.text, "  本地 Skills · 2 项");
        assert_eq!(top[2].0, AQUA);
        assert_eq!(top[2].1.text, "  1. first");
        assert_eq!(top[3].0, SOFT);
        assert_eq!(top[3].1.text, "     .agents/skills/first/SKILL.md");
        assert!(top[4].1.text.is_empty());
        app.scroll_by(5);
        let end = transcript(&mut app, 48, 5);
        assert_eq!(end[3].1.text, "     .agents/skills/second/SKILL.md");
        Ok(())
    }

    #[test]
    fn selection_preserves_code_and_joins_soft_wraps() {
        let mut rows = vec![];
        let code = "abcdefg\n  h\n\n结尾";
        bubble(&mut rows, &Kind::Assistant, code, 10);
        // A five-column body wraps the first line into abcde and fg.
        assert_eq!(selected_text(&rows, (1, 4), (5, 7)), code);
        assert_eq!(selected_text(&rows, (5, 7), (1, 4)), code);
        assert_eq!(selected_text(&rows, (1, 6), (2, 4)), "cdef");
        assert_eq!(selected_text(&rows, (3, 0), (3, 9)), "  h");
    }

    #[test]
    fn selection_uses_display_cells_and_ignores_clicks() {
        let rows = vec![(PLAIN, Line::from("a你e\u{301}b").padded("  › "))];
        assert_eq!(selected_text(&rows, (0, 6), (0, 7)), "你e\u{301}");
        assert_eq!(selected_text(&rows, (0, 0), (0, 5)), "a你");
        assert_eq!(selected_text(&rows, (0, 6), (0, 6)), "");
        assert_eq!(selected_text(&rows, (0, 9), (0, 50)), "");
        assert_eq!(selected_text(&rows, (0, 0), (0, 3)), "");
    }

    #[test]
    fn footer_aligns_mixed_width_fields() {
        let path = "/Users/example/开发/项目";
        let line = footer("gpt-5.6", Effort::High, "对话标题", path, 80);
        assert!(line.starts_with("  gpt-5.6 · high 🌞 · 对话标题  "));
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
            assert!(
                line.contains(" · medium") && line.contains(" · 很") && line.ends_with("/项目")
            );
        }
    }

    #[test]
    fn wide_input_and_terminal_controls() {
        assert_eq!(
            wrap("你好a", 4, 6),
            (
                vec![
                    "你好".into(),
                    Line {
                        continued: true,
                        .."a".into()
                    }
                ],
                (0, 1)
            )
        );
        assert_eq!(fit("好好", 3), "好");
        assert!(!fit("a\x1b[2J", 10).contains('\x1b'));
    }
}
