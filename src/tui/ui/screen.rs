use super::Tui;
use crate::{
    api::Effort,
    message::{Kind, Usage},
    skills,
};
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
const THINKING: Color = Color::AnsiValue(248);
const TOOL_COLORS: [Color; 5] = [BLUE, GREEN, GOLD, Color::AnsiValue(177), AQUA];
const PLAIN: Color = Color::Reset;
type Row = (Color, Line);
type Point = (usize, usize); // row, display column

/// 排版后的一行终端内容，记录文本、装饰区域、换行和选区信息，供绘制和复制使用。
#[derive(Clone, Debug, Default, PartialEq)]
struct Line {
    text: String,
    // The prompt and margins are UI decorations. Only hard breaks go on the clipboard.
    prefix: usize,
    suffix: usize,
    border: bool,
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
        let limit = self.text.len() - self.suffix;
        let mut col = columns(&self.text[..self.prefix]);
        let mut first = None;
        for (i, c) in self.text[self.prefix..limit].char_indices() {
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
        first.unwrap_or(limit)..limit
    }
}

fn selected_text(rows: &[Row], anchor: Point, tip: Point) -> String {
    let (start, end) = (anchor.min(tip), anchor.max(tip));
    let mut text = String::new();
    let mut first = true;
    for (i, (_, line)) in rows.iter().enumerate().take(end.0 + 1).skip(start.0) {
        if line.border {
            continue;
        }
        if !first && !line.continued {
            text.push('\n');
        }
        first = false;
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

fn format_tokens(total: u64) -> String {
    let (step, unit) = match total {
        0..=1_000 => return total.to_string(),
        // 四舍五入后达到 1000.0K 时直接显示 1.0M。
        1_001..=999_949 => (100, "K"),
        _ => (100_000, "M"),
    };
    let tenths = total / step + u64::from(total % step >= step / 2);
    format!("{}.{}{unit}", tenths / 10, tenths % 10)
}

fn footer(
    model: &str,
    effort: Effort,
    title: &str,
    path: &str,
    usage: Usage,
    width: usize,
) -> String {
    let rate = if usage.tracked_input == 0 {
        "—".to_owned()
    } else {
        format!(
            "{:.1}%",
            usage.cached as f64 * 100.0 / usage.tracked_input as f64
        )
    };
    let stats = format!("{} tok/{rate}", format_tokens(usage.total));
    let remaining = width.saturating_sub(columns(&stats) + 3);
    if remaining >= 28 {
        return format!(
            "{} · {stats}",
            session_info(model, effort, title, path, remaining)
        );
    }
    let space = width.saturating_sub(columns(&stats));
    let left = fit(model, space.saturating_sub(2));
    format!("{left}{}{stats}", " ".repeat(space - columns(&left)))
}

fn session_info(model: &str, effort: Effort, title: &str, path: &str, width: usize) -> String {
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

fn user_box(rows: &mut Vec<Row>, text: &str, width: usize) {
    let inner = width - 8;
    let rule = "─".repeat(inner + 2);
    let border = |text: String| Line {
        prefix: text.len(),
        text,
        border: true,
        ..Line::default()
    };
    rows.push((GOLD, border(format!("  ╭{rule}╮"))));
    for line in wrap(text, inner, usize::MAX).0 {
        let spaces = inner - columns(&line.text);
        let mut line = line.padded("  │ ");
        let suffix = format!("{} │", " ".repeat(spaces));
        line.suffix = suffix.len();
        line.text.push_str(&suffix);
        rows.push((GOLD, line));
    }
    rows.push((GOLD, border(format!("  ╰{rule}╯"))));
}

fn bubble(rows: &mut Vec<Row>, kind: &Kind, s: &str, width: usize) {
    let color = match kind {
        Kind::User => {
            user_box(rows, s, width);
            rows.push((PLAIN, Line::default()));
            return;
        }
        Kind::Reasoning | Kind::Summary => THINKING,
        Kind::Assistant => PLAIN,
        Kind::Tool => {
            let prefix = if s.starts_with('↳') { "  " } else { "  · " };
            rows.push((BLUE, Line::from(s).padded(prefix)));
            return;
        }
        Kind::Usage(_) => return,
        Kind::Notice => {
            rows.push((GOLD, "  提示".into()));
            GOLD
        }
    };
    for line in wrap(s, width - 4, usize::MAX).0 {
        rows.push((color, line.padded("  ")));
    }
    rows.push((PLAIN, Line::default()));
}

fn tool_color(calls: usize) -> Color {
    TOOL_COLORS[calls.saturating_sub(1) % TOOL_COLORS.len()]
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

// Walk only the visible suffix, even for long streaming responses.
fn thinking_tail(text: &str, mut width: usize) -> String {
    let mut tail = Vec::new();
    let mut space = false;
    for c in text.trim_end().chars().rev() {
        if c.is_whitespace() {
            space = true;
            continue;
        }
        let c = sanitize(c);
        let cost = c.width().unwrap_or(0) + usize::from(space);
        if cost > width {
            break;
        }
        if space {
            tail.push(' ');
            space = false;
        }
        tail.push(c);
        width -= cost;
    }
    tail.into_iter().rev().collect()
}

// Consume one turn backwards, leaving the user bubble for the next iteration.
fn compact_turn(app: &Tui, end: &mut usize, width: usize, active: bool) -> Vec<Row> {
    let history = &app.core.session.history;
    let stop = *end;
    while *end > 0 && history[*end - 1].kind != Kind::User {
        *end -= 1;
    }
    let last = history.range(*end..stop).next_back();
    let calls = history
        .range(*end..stop)
        .filter(|entry| entry.kind == Kind::Tool && !entry.text.starts_with('↳'))
        .count();
    let mut rows = Vec::new();
    let mut answer = None;
    let (color, mut line, elapsed) = if active {
        // Record and Done can arrive in separate frames.
        if app.core.partial.is_empty() {
            answer = last.filter(|e| e.kind == Kind::Assistant);
        }
        let mut status = app.status.clone();
        if status.starts_with("执行 ")
            && let Some(tool) = last
        {
            status = format!("执行 {}", tool.text.lines().next().unwrap_or("").trim());
        }
        let color = if status.starts_with("执行 ") {
            tool_color(calls)
        } else if status == "思考中" {
            THINKING
        } else {
            AQUA
        };
        (
            color,
            format!("  ● {status}"),
            Some(app.core.started.elapsed().as_secs()),
        )
    } else if let Some(entry) = last.filter(|e| e.kind == Kind::Assistant) {
        answer = Some(entry);
        (SOFT, "  ✓ 已完成".to_owned(), entry.elapsed_secs)
    } else if let Some(entry) = last.filter(|e| e.kind == Kind::Notice) {
        // A terminal error is the only result the user has for this turn.
        bubble(&mut rows, &entry.kind, &entry.text, width);
        return rows;
    } else {
        (GOLD, "  · 未完成".to_owned(), None)
    };
    let mut stats = String::new();
    if let Some(seconds) = elapsed {
        stats.push_str(&format!(" · {seconds}s"));
    }
    if calls > 0 {
        stats.push_str(&format!(" · {calls} 次工具调用"));
        if columns(&line) + columns(&stats) > width {
            stats = stats.replace(" 次工具调用", " 次调用");
        }
    }
    if active && app.status == "思考中" {
        let text = if app.summary.trim().is_empty() {
            &app.reasoning
        } else {
            &app.summary
        };
        let budget = width.saturating_sub(columns("  ● "));
        // Prioritize the latest words over counters on narrow terminals.
        if budget < columns(&stats) + 12 {
            stats.clear();
        }
        let tail = thinking_tail(text, budget.saturating_sub(columns(&stats)));
        if !tail.is_empty() {
            line = format!("  ● {tail}");
        }
    }
    let available = width.saturating_sub(columns(&stats)).max(8);
    if columns(&line) > available {
        line = format!("{}…", fit(&line, available - 1));
    }
    line.push_str(&stats);
    line = fit(&line, width);
    rows.push((color, line.into()));
    if let Some(entry) = answer {
        bubble(&mut rows, &entry.kind, &entry.text, width);
    }
    rows
}

fn transcript(app: &mut Tui, width: usize, height: usize) -> Vec<Row> {
    let mut rows = vec![];
    if app.core.session.history.is_empty() {
        rows.push((AQUA, "  开始新对话".into()));
        rows.push((
            SOFT,
            "  当前目录的文件由各对话共享，聊天记录独立保存。".into(),
        ));
        rows.push((PLAIN, Line::default()));
        rows.push((PLAIN, "  试试「看看这个项目，告诉我如何运行」".into()));
        rows.push((SOFT, "  输入 /help 查看命令与快捷键".into()));
    }
    if !app.compact {
        if !app.summary.trim().is_empty() {
            bubble(&mut rows, &Kind::Summary, &app.summary, width);
        } else if !app.reasoning.trim().is_empty() {
            bubble(&mut rows, &Kind::Reasoning, &app.reasoning, width);
        }
    }
    if !app.core.partial.is_empty() {
        bubble(&mut rows, &Kind::Assistant, &app.core.partial, width);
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
    let history = &app.core.session.history;
    // Count forwards so a result keeps its call's color when scrolling backwards.
    let mut calls = 0;
    let tool_colors: Vec<_> = history
        .iter()
        .take(if app.compact { 0 } else { history.len() })
        .map(|entry| {
            match entry.kind {
                Kind::User => calls = 0,
                Kind::Tool if !entry.text.starts_with('↳') => calls += 1,
                _ => {}
            }
            tool_color(calls)
        })
        .collect();
    let mut end = history.len();
    let mut active = app.compact && app.core.job.is_some();
    while end > 0 && len < height + scroll {
        let mut chunk = vec![];
        if app.compact && (active || history[end - 1].kind != Kind::User) {
            chunk = compact_turn(app, &mut end, width, active);
            active = false;
        } else {
            end -= 1;
            let entry = &history[end];
            bubble(&mut chunk, &entry.kind, &entry.text, width);
            if entry.kind == Kind::Tool {
                for (color, _) in &mut chunk {
                    *color = tool_colors[end];
                }
            }
        }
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

/// 管理终端显示与恢复，缓存上次绘制的内容，并处理鼠标选区和复制提示。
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

    pub fn render(&mut self, app: &mut Tui) -> io::Result<()> {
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
                let marker = if *path == app.core.session.path {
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
            let mode = if app.compact { "压缩" } else { "完整" };
            let mut status = format!("─ {mode} · Ctrl+O ");
            if let Some(job) = &app.core.job {
                if !app.compact {
                    status.push_str(&format!("· {} ", app.status));
                }
                let hint = "· Enter 打断并发送 ";
                if !job.cancelled() && columns(&status) + columns(hint) <= width {
                    status.push_str(hint);
                }
            }
            let rule = "─".repeat(width.saturating_sub(columns(&status)));
            let color = if app.core.job.is_some() { AQUA } else { SOFT };
            rows.push((color, format!("{status}{rule}").into()));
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
                &app.core.config.model,
                app.core.config.effort,
                self.copy_notice
                    .as_deref()
                    .unwrap_or(&app.core.session.title),
                &app.core.root.to_string_lossy(),
                app.core.session.usage,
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

    fn toggle_mode(app: &mut Tui) -> anyhow::Result<()> {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let key = KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL);
        assert!(!app.key(key, 10)?);
        Ok(())
    }

    #[test]
    fn compact_groups_turns_and_keeps_the_final_answer() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut app = Tui::open(tmp.path().into())?;
        app.clear_note();
        for (kind, text) in [
            (Kind::User, "问题一"),
            (Kind::Summary, "中间摘要"),
            (Kind::Assistant, "中间答复"),
            (Kind::Tool, "read  file"),
            (Kind::Tool, "↳ 返回 20 字节"),
            (Kind::Tool, "glob  *"),
            (Kind::Tool, "↳ 返回 10 字节"),
            (Kind::Reasoning, "中间思考"),
        ] {
            app.core.session.append(kind, text.into())?;
        }
        app.core
            .session
            .append_timed(Kind::Assistant, "答复一\n第二行".into(), Some(8))?;
        app.core.session.append(Kind::User, "问题二".into())?;
        app.core.session.append(Kind::Assistant, "答复二".into())?;
        drop(app);
        let mut app = Tui::open(tmp.path().into())?;
        app.clear_note();
        let rows = transcript(&mut app, 60, 64);
        let lines: Vec<_> = rows
            .iter()
            .filter(|(_, line)| !line.border)
            .map(|(_, line)| line.text[line.prefix..line.text.len() - line.suffix].trim())
            .filter(|s| !s.is_empty())
            .collect();
        assert_eq!(
            lines,
            [
                "问题一",
                "✓ 已完成 · 8s · 2 次工具调用",
                "答复一",
                "第二行",
                "问题二",
                "✓ 已完成",
                "答复二"
            ]
        );
        toggle_mode(&mut app)?;
        let full = transcript(&mut app, 60, 64);
        assert_eq!(
            full.iter().filter(|(_, l)| l.text.contains("中间")).count(),
            3
        );
        toggle_mode(&mut app)?;
        assert_eq!(transcript(&mut app, 60, 64), rows);
        Ok(())
    }

    #[test]
    fn compact_thinking_scrolls_to_the_latest_text() -> anyhow::Result<()> {
        assert_eq!(thinking_tail("旧字a新", 4), "a新");
        assert_eq!(thinking_tail("第一行\r\n  第二行\t", 13), "第一行 第二行");
        let tmp = tempfile::tempdir()?;
        let mut app = Tui::open(tmp.path().into())?;
        let (_listener, config) = crate::agent::mock::mock_endpoint()?;
        app.core.config = config;
        app.command("检查")?;
        app.core.session.append(Kind::Tool, "read  file".into())?;
        app.status = "思考中".into();
        app.reasoning = "最早的内容".repeat(30);
        app.reasoning.push_str("\n最新片段");
        for width in [28, 80] {
            let rows = transcript(&mut app, width, 20);
            assert_eq!(rows.len(), 5);
            let line = &rows[4].1.text;
            assert!(line.contains("最新片段"));
            assert!(!line.contains('\n'));
            assert!(columns(line) <= width);
        }
        app.reasoning.push_str("，接下来检查测试用例");
        let rows = transcript(&mut app, 28, 20);
        assert!(rows[4].1.text.ends_with("检查测试用例"));
        assert!(!rows[4].1.text.contains("最新片段"));
        app.summary = "摘要\n更新".into();
        let rows = transcript(&mut app, 80, 20);
        assert_eq!(rows[4].0, THINKING);
        assert!(rows[4].1.text.starts_with("  ● 摘要 更新"));
        assert!(rows[4].1.text.contains("1 次工具调用"));
        Ok(())
    }

    #[test]
    fn compact_streams_answer_below_one_progress_line() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut app = Tui::open(tmp.path().into())?;
        let (_listener, config) = crate::agent::mock::mock_endpoint()?;
        app.core.config = config;
        app.command("运行")?;
        app.editor.insert("草稿");
        assert_eq!(transcript(&mut app, 28, 20).len(), 5);
        app.core
            .session
            .append(Kind::Tool, format!("shell  {}\n下一行", "命令".repeat(40)))?;
        app.status = "执行 shell".into();
        let rows = transcript(&mut app, 28, 20);
        assert_eq!(rows.len(), 5);
        assert!(rows[4].1.text.contains("1 次调用"));
        assert!(columns(&rows[4].1.text) <= 28);
        app.summary = "摘要内容".into();
        app.core.partial = "正在输出".into();
        app.status = "生成中".into();
        let rows = transcript(&mut app, 28, 20);
        assert_eq!(rows.len(), 7);
        assert!(rows[4].1.text.contains("生成中"));
        assert_eq!(rows[5].0, PLAIN);
        assert_eq!(rows[5].1.text.trim(), "正在输出");
        assert!(!rows.iter().any(|(_, line)| line.text.contains("摘要内容")));
        app.core.partial.push_str("第二段");
        let rows = transcript(&mut app, 28, 20);
        assert_eq!(rows[5].1.text.trim(), "正在输出第二段");
        toggle_mode(&mut app)?;
        let full = transcript(&mut app, 28, 64);
        assert!(full.iter().any(|(_, l)| l.text.contains("摘要内容")));
        assert!(full.iter().any(|(_, l)| l.text.contains("正在输出")));
        assert_eq!(app.editor.text, "草稿");
        assert!(!app.core.job.as_ref().unwrap().cancelled());
        toggle_mode(&mut app)?;
        app.core
            .session
            .append(Kind::Assistant, std::mem::take(&mut app.core.partial))?;
        assert_eq!(transcript(&mut app, 28, 20), rows);
        app.core.session.append(Kind::Tool, "read  file".into())?;
        app.status = "执行 read".into();
        assert_eq!(transcript(&mut app, 28, 20).len(), 5);
        Ok(())
    }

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
        let mut app = Tui::open(tmp.path().into())?;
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
    fn user_box_wraps_without_copying_borders() {
        let text = "多行文本 abcdefghijklmnop\n\n  第二行  ";
        for width in [28, 29, 80] {
            let mut rows = vec![];
            user_box(&mut rows, text, width);
            assert!(rows.first().unwrap().1.text.starts_with("  ╭"));
            assert!(rows.last().unwrap().1.text.ends_with('╯'));
            assert!(rows.iter().all(|(_, l)| columns(&l.text) == width - 2));
            assert_eq!(selected_text(&rows, (0, 0), (rows.len() - 1, width)), text);
        }
    }

    #[test]
    fn tools_cycle_colors_in_pairs() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut app = Tui::open(tmp.path().into())?;
        app.clear_note();
        toggle_mode(&mut app)?;
        app.core.session.append(Kind::User, "检查".into())?;
        app.core
            .session
            .append(Kind::Reasoning, "正在检查".into())?;
        for _ in 0..=TOOL_COLORS.len() {
            app.core.session.append(Kind::Tool, "read  file".into())?;
            app.core
                .session
                .append(Kind::Tool, "↳ 返回 3 字节".into())?;
        }
        let rows = transcript(&mut app, 40, 60);
        assert_eq!(rows[4], (THINKING, Line::from("正在检查").padded("  ")));
        assert_eq!(rows.len(), 6 + 2 * (TOOL_COLORS.len() + 1));
        for (i, pair) in rows[6..].as_chunks::<2>().0.iter().enumerate() {
            assert_eq!(pair[0].0, TOOL_COLORS[i % TOOL_COLORS.len()]);
            assert_eq!(pair[1].0, pair[0].0);
        }
        assert_eq!(transcript(&mut app, 40, 3), rows[rows.len() - 3..]);
        Ok(())
    }

    #[test]
    fn selection_preserves_code_and_joins_soft_wraps() {
        let mut rows = vec![];
        let code = "abcdefg\n  h\n\n结尾";
        bubble(&mut rows, &Kind::Assistant, code, 9);
        // A five-column body wraps the first line into abcde and fg.
        assert_eq!(selected_text(&rows, (0, 2), (4, 5)), code);
        assert_eq!(selected_text(&rows, (4, 5), (0, 2)), code);
        assert_eq!(selected_text(&rows, (0, 4), (1, 2)), "cdef");
        assert_eq!(selected_text(&rows, (2, 0), (2, 8)), "  h");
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
    fn token_units_round_to_one_decimal() {
        for (total, expected) in [
            (999, "999"),
            (1_000, "1000"),
            (1_001, "1.0K"),
            (1_250, "1.3K"),
            (999_949, "999.9K"),
            (999_950, "1.0M"),
            (1_000_000, "1.0M"),
            (2_370_000, "2.4M"),
        ] {
            assert_eq!(format_tokens(total), expected);
        }
    }

    #[test]
    fn footer_shows_session_usage_at_all_widths() {
        let usage = Usage {
            total: 2427,
            tracked_input: 2415,
            cached: 2368,
        };
        for width in 28..120 {
            let line = footer(
                "deepseek-v4.1-flash-1214",
                Effort::Medium,
                "测试",
                "/开发/项目",
                usage,
                width,
            );
            assert_eq!(columns(&line), width);
            assert!(line.ends_with("2.4K tok/98.1%"));
        }
        assert!(footer("m", Effort::Low, "新对话", "/", Usage::default(), 80).ends_with("0 tok/—"));
    }

    #[test]
    fn footer_aligns_mixed_width_fields() {
        let path = "/Users/example/开发/项目";
        let line = session_info("gpt-5.6", Effort::High, "对话标题", path, 80);
        assert!(line.starts_with("  gpt-5.6 · high 🌞 · 对话标题  "));
        assert!(line.ends_with(path));
        assert_eq!(columns(&line), 80);
        for width in 28..80 {
            let line = session_info(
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
