//! Dibujo de la interfaz. Usa los colores ANSI para respetar tu tema.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Local};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{App, Ask, Confirm, Entry, Job, Mode};
use crate::fsops::Op;
use crate::picker::{Kind, Picker};
use crate::preview::{Preview, clean};
use crate::search::Search;

const HELP: &[(&str, &str)] = &[
    ("↑ ↓  j k", "move (wraps around)"),
    ("← h  Backspace", "parent folder"),
    ("→ l  Enter", "enter folder or open file"),
    ("g  G", "top, bottom"),
    ("~", "go to your home folder"),
    ("J  K", "scroll the preview"),
    ("f", "find files below this folder"),
    ("F", "find files from /"),
    ("/", "filter this folder"),
    ("", ""),
    ("e  o", "open in editor, in default app"),
    ("Space  a", "mark, mark all"),
    ("y  x  p", "copy, cut, paste"),
    ("d", "move to trash"),
    ("r", "rename"),
    ("n  N", "new file, new folder"),
    ("", ""),
    (".", "show or hide hidden files"),
    ("s  S", "change sort order, reverse it"),
    ("Esc", "clear marks or filter"),
    ("q", "quit and stay in this folder"),
    ("Q", "quit without changing folder"),
];

/// Recorta a `max` columnas añadiendo «…» si no cabe.
fn fit(s: &str, max: usize) -> String {
    if s.width() <= max {
        return s.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > max {
            break;
        }
        used += w;
        out.push(c);
    }
    if max > 0 {
        out.push('…');
    }
    out
}

/// Como `fit`, pero conserva el final: útil para rutas y texto que se escribe.
fn fit_end(s: &str, max: usize) -> String {
    if s.width() <= max {
        return s.to_string();
    }
    let reversed: String = s.chars().rev().collect();
    fit(&reversed, max).chars().rev().collect()
}

fn size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut n = bytes as f64;
    let mut unit = "";
    for u in ["K", "M", "G", "T", "P"] {
        n /= 1024.0;
        unit = u;
        if n < 1023.5 {
            break;
        }
    }
    if n < 9.95 { format!("{n:.1} {unit}") } else { format!("{n:.0} {unit}") }
}

fn date(t: SystemTime) -> String {
    DateTime::<Local>::from(t).format("%Y-%m-%d %H:%M").to_string()
}

fn permissions(mode: u32) -> String {
    (0..9).map(|i| if mode & (0o400 >> i) != 0 { b"rwxrwxrwx"[i] as char } else { '-' }).collect()
}

fn entry_style(e: &Entry) -> Style {
    if e.is_dir {
        Style::new().blue().bold()
    } else if e.is_link {
        Style::new().cyan()
    } else if e.mode & 0o111 != 0 {
        Style::new().green()
    } else {
        Style::new()
    }
}

fn panel() -> Block<'static> {
    Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().dark_gray())
}

pub fn draw(f: &mut Frame, app: &mut App) {
    // Las operaciones instantáneas no llegan a mostrar la barra.
    let job = app.job.as_ref().filter(|j| j.started.elapsed() > Duration::from_millis(200));
    let [top, body, bar, bottom] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(job.is_some() as u16),
        Constraint::Length(1),
    ])
    .areas(f.area());
    if let Some(job) = job {
        draw_progress(f, job, bar);
    }
    draw_header(f, app, top);
    // En terminales estrechas la lista necesita todo el ancho.
    if body.width >= 70 {
        let [left, right] =
            Layout::horizontal([Constraint::Percentage(55), Constraint::Percentage(45)]).areas(body);
        draw_list(f, app, left);
        draw_preview(f, app, right);
    } else {
        draw_list(f, app, body);
    }
    draw_footer(f, app, bottom);
    if matches!(app.mode, Mode::Help) {
        draw_help(f);
    }
}

fn draw_progress(f: &mut Frame, job: &Job, area: Rect) {
    let verb = match job.op {
        Op::Copy => "Copying",
        Op::Move => "Moving",
        Op::Trash => "Moving to trash",
    };
    let total = job.progress.total.load(Ordering::Relaxed);
    if total == 0 {
        // Aún se está midiendo, o es un movimiento que no necesita copiar.
        return f.render_widget(Line::from(format!(" {verb}…").yellow()), area);
    }
    let done = job.progress.done.load(Ordering::Relaxed).min(total);
    let ratio = done as f64 / total as f64;
    let numbers = if job.op == Op::Trash {
        format!("{done}/{total}")
    } else {
        let speed = done as f64 / job.started.elapsed().as_secs_f64();
        format!("{} / {}  {}/s", size(done), size(total), size(speed as u64))
    };
    let left = format!(" {verb} ");
    let right = format!(" {:>3.0}%  {numbers} ", (ratio * 100.0).floor());
    let room = (area.width as usize).saturating_sub(left.width() + right.width());
    let filled = (ratio * room as f64) as usize;
    let line = Line::from(vec![
        left.yellow(),
        "━".repeat(filled).yellow(),
        "─".repeat(room - filled).dark_gray(),
        right.into(),
    ]);
    f.render_widget(line, area);
}

/// Ruta para mostrar, con la carpeta personal abreviada.
fn pretty(path: &Path) -> String {
    if let Some(home) = std::env::home_dir()
        && let Ok(rest) = path.strip_prefix(&home)
    {
        return if rest.as_os_str().is_empty() {
            "~".into()
        } else {
            format!("~/{}", clean(&rest.to_string_lossy()))
        };
    }
    clean(&path.to_string_lossy())
}

fn draw_header(f: &mut Frame, app: &App, area: Rect) {
    let path = pretty(&app.cwd);
    let mut right = Vec::new();
    if !app.filter.is_empty() {
        right.push(format!("filter: {}", app.filter));
    }
    if !app.marked.is_empty() {
        right.push(format!("{} marked", app.marked.len()));
    }
    if let Some((op, items)) = &app.clipboard {
        let verb = if *op == Op::Copy { "copy" } else { "move" };
        right.push(format!("{} to {verb}", items.len()));
    }
    if let Some(p) = app.picker.as_ref().filter(|p| !p.request.filters.is_empty()) {
        right.push(format!("type: {}", clean(p.filter_name())));
    }
    let arrow = if app.reverse { " ↑" } else { "" };
    right.push(format!("sort: {}{arrow}", app.sort.label()));
    let width = area.width as usize;
    let right = fit(&format!("{} ", right.join("  ")), width / 2);
    let left = fit_end(&path, width.saturating_sub(right.width() + 2));
    f.render_widget(Line::from(vec![" ".into(), left.bold()]), area);
    f.render_widget(Line::from(right.yellow()).right_aligned(), area);
}

/// Desplaza lo justo para que el cursor quede a la vista.
fn scroll(offset: usize, cursor: usize, rows: usize, len: usize) -> usize {
    let lowest = (cursor + 1).saturating_sub(rows);
    offset.clamp(lowest, cursor.max(lowest)).min(len.saturating_sub(rows))
}

/// Resalta la fila del cursor; sin gris, que invertido se lee mal.
fn highlight(line: &mut Line) {
    for span in &mut line.spans {
        if span.style.fg == Some(Color::DarkGray) {
            span.style.fg = None;
        }
        span.style = span.style.add_modifier(Modifier::REVERSED);
    }
}

fn draw_hits(f: &mut Frame, s: &mut Search, area: Rect) -> usize {
    let position = if s.hits.is_empty() { 0 } else { s.selected + 1 };
    let state = if s.running() { " searching…" } else { "" };
    let count = Line::from(format!(" {position}/{}{state} ", s.total)).right_aligned();
    let block = panel().title(" Results ").title_bottom(count);
    let inner = block.inner(area);
    f.render_widget(block, area);
    let rows = inner.height as usize;
    s.offset = scroll(s.offset, s.selected, rows, s.hits.len());

    if s.hits.is_empty() {
        let msg = if s.text.trim().is_empty() {
            " Type part of a name"
        } else if s.running() {
            " Searching…"
        } else if s.hidden {
            " No matches"
        } else {
            " No matches (hidden files not included)"
        };
        f.render_widget(Line::from(msg.dark_gray()), inner);
        return rows;
    }
    let width = (inner.width as usize).saturating_sub(2);
    let lines: Vec<Line> = s
        .hits
        .iter()
        .enumerate()
        .skip(s.offset)
        .take(rows)
        .map(|(i, hit)| {
            let (dir, name) = hit.label.split_at(hit.label.rfind('/').map_or(0, |i| i + 1));
            let name = fit(&format!("{name}{}", if hit.is_dir { "/" } else { "" }), width);
            let dir = fit_end(dir, width - name.width());
            let pad = " ".repeat(width - name.width() - dir.width() + 1);
            let name = if hit.is_dir { name.blue().bold() } else { name.bold() };
            let mut line = Line::from(vec![" ".into(), dir.dark_gray(), name, pad.into()]);
            if i == s.selected {
                highlight(&mut line);
            }
            line
        })
        .collect();
    f.render_widget(Paragraph::new(lines), inner);
    rows
}

fn draw_list(f: &mut Frame, app: &mut App, area: Rect) {
    if let Mode::Search(search) = &mut app.mode {
        app.rows = draw_hits(f, search, area);
        return;
    }
    let position = if app.len() == 0 { 0 } else { app.cursor + 1 };
    let mut block =
        panel().title_bottom(Line::from(format!(" {position}/{} ", app.len())).right_aligned());
    if let Some(p) = &app.picker {
        let title = match p.request.kind {
            _ if !p.request.title.is_empty() => clean(&p.request.title),
            Kind::Folder | Kind::SaveMany => "Choose a folder".into(),
            Kind::Save => "Save file".into(),
            _ => "Choose a file".into(),
        };
        let title = fit(&title, area.width.saturating_sub(4) as usize);
        block = block.title(format!(" {title} ").yellow().bold());
    }
    let inner = block.inner(area);
    f.render_widget(block, area);

    let rows = inner.height as usize;
    app.rows = rows;
    app.offset = scroll(app.offset, app.cursor, rows, app.len());

    if app.len() == 0 {
        let msg = match &app.picker {
            _ if !app.filter.is_empty() => " No matches",
            Some(p) if matches!(p.request.kind, Kind::Folder | Kind::SaveMany) => " No folders here",
            Some(p) if p.filter < p.request.filters.len() => " No files of this type (t: change type)",
            _ => " Empty folder",
        };
        f.render_widget(Line::from(msg.dark_gray()), inner);
        return;
    }

    let width = inner.width as usize;
    let with_date = width >= 50;
    let info_width = if with_date { 26 } else { 8 };
    let name_width = width.saturating_sub(info_width + 2);
    // Solo se construyen las filas visibles, así una carpeta enorme va igual de rápida.
    let lines: Vec<Line> = (app.offset..app.len().min(app.offset + rows))
        .filter_map(|row| app.get(row).map(|e| (row, e)))
        .map(|(row, e)| {
            let marked = app.marked.contains(&e.name);
            let mut label = e.label.clone();
            if e.is_dir {
                label.push('/');
            }
            let label = fit(&label, name_width);
            let pad = " ".repeat(name_width.saturating_sub(label.width()));
            let bytes = if e.is_dir { "-".into() } else { size(e.size) };
            let mut info = format!("{bytes:>7}");
            if with_date {
                let when = e.modified.map(date).unwrap_or_default();
                info.push_str(&format!("  {when:<16}"));
            }
            info.push(' ');
            let name_style = if marked { Style::new().yellow().bold() } else { entry_style(e) };
            let mut line = Line::from(vec![
                Span::styled(if marked { "● " } else { "  " }, Style::new().yellow()),
                Span::styled(label, name_style),
                pad.into(),
                info.dark_gray(),
            ]);
            if row == app.cursor {
                highlight(&mut line);
            }
            line
        })
        .collect();
    f.render_widget(Paragraph::new(lines), inner);
}

fn draw_preview(f: &mut Frame, app: &App, area: Rect) {
    let mut block = panel();
    if let Some((name, mode)) = &app.preview_info {
        let title = fit(name, area.width.saturating_sub(4) as usize);
        block = block
            .title(format!(" {title} "))
            .title_bottom(format!(" {} ", permissions(*mode)));
    }
    let inner = block.inner(area);
    f.render_widget(block, area);
    let rows = inner.height as usize;
    let lines: Vec<Line> = match &app.preview {
        Preview::Empty => vec![],
        Preview::Note(msg) => vec![Line::from(format!(" {msg}").dark_gray())],
        Preview::Text(text) => text
            .iter()
            .skip(app.preview_scroll)
            .take(rows)
            .map(|l| Line::from(format!(" {l}")))
            .collect(),
        Preview::Dir(items) => items
            .iter()
            .skip(app.preview_scroll)
            .take(rows)
            .map(|(name, is_dir)| {
                if *is_dir {
                    Line::from(format!(" {name}/").blue().bold())
                } else {
                    Line::from(format!(" {name}"))
                }
            })
            .collect(),
    };
    f.render_widget(Paragraph::new(lines), inner);
}

/// Línea editable con el cursor de la terminal en su sitio.
fn input_line(f: &mut Frame, area: Rect, prompt: String, text: &str, cursor: usize) -> Line<'static> {
    let prompt = fit_end(&prompt, area.width as usize / 2);
    let room = (area.width as usize).saturating_sub(prompt.width() + 1);
    let before: String = text.chars().take(cursor).collect();
    let after: String = text.chars().skip(cursor).collect();
    let before = fit_end(&before, room);
    let x = area.x + (prompt.width() + before.width()) as u16;
    f.set_cursor_position(Position::new(x.min(area.right().saturating_sub(1)), area.y));
    Line::from(vec![prompt.yellow().bold(), before.into(), after.into()])
}

fn draw_footer(f: &mut Frame, app: &App, area: Rect) {
    let width = area.width as usize;
    let line = match &app.mode {
        Mode::Input { ask, text, cursor } => {
            let prompt = match ask {
                Ask::Filter => " Filter: ",
                Ask::NewFile => " New file: ",
                Ask::NewDir => " New folder: ",
                Ask::Rename(_) => " Rename: ",
                Ask::SaveAs => " Save as: ",
            };
            let mut line = input_line(f, area, prompt.into(), text, *cursor);
            if let Some((msg, true)) = &app.status {
                line.push_span(format!("   {msg}").red());
            }
            line
        }
        Mode::Search(s) => {
            let mut line =
                input_line(f, area, format!(" Find in {}: ", pretty(&s.root)), &s.text, s.cursor);
            let hint = "Enter go to file  Esc cancel ";
            if line.width() + hint.width() + 2 <= width {
                line.push_span(" ".repeat(width - line.width() - hint.width()));
                line.push_span(hint.dark_gray());
            }
            line
        }
        Mode::Confirm(what) => {
            let question = match what {
                Confirm::Trash(paths) if paths.len() == 1 => {
                    let name = paths[0].file_name().unwrap_or_default().to_string_lossy();
                    let name = fit(&clean(&name), width.saturating_sub(38));
                    format!("Move \"{name}\" to trash?")
                }
                Confirm::Trash(paths) => format!("Move {} items to trash?", paths.len()),
                Confirm::Overwrite(path) => {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    format!("\"{}\" exists. Replace it?", fit(&clean(&name), width.saturating_sub(30)))
                }
                Confirm::Quit { .. } => "An operation is still running. Quit and interrupt it?".into(),
            };
            Line::from(vec![format!(" {question} ").yellow().bold(), "y/n".into()])
        }
        _ => {
            if let Some((msg, is_error)) = &app.status {
                let msg = fit(&format!(" {msg}"), width);
                Line::from(if *is_error { msg.red() } else { msg.green() })
            } else if let Some(p) = &app.picker {
                Line::from(picker_hint(p).yellow())
            } else {
                Line::from(
                    " ? help  Enter open  f find  / filter  Space mark  y copy  x cut  p paste  d trash  q quit"
                        .dark_gray(),
                )
            }
        }
    };
    f.render_widget(line, area);
}

fn picker_hint(p: &Picker) -> &'static str {
    match (p.request.kind, p.request.multiple) {
        (Kind::File, false) => " Enter choose  f find here  F find in /  / filter  t type  ? help  q cancel",
        (Kind::File, true) => {
            " Enter choose  Space mark several  f find here  F find in /  t type  ? help  q cancel"
        }
        (Kind::Folder, _) => " c choose this one  C choose current folder  Enter open  f find  q cancel",
        (Kind::Save, _) => " c save here  Enter open folder or replace file  N new folder  q cancel",
        (Kind::SaveMany, _) => " c save here  Enter open folder  N new folder  f find  q cancel",
        (Kind::Browse, _) => "",
    }
}

fn draw_help(f: &mut Frame) {
    let area = f.area();
    let (w, h) = (54.min(area.width), (HELP.len() as u16 + 2).min(area.height));
    let rect = Rect::new((area.width - w) / 2, (area.height - h) / 2, w, h);
    let lines: Vec<Line> = HELP
        .iter()
        .map(|(keys, what)| Line::from(vec![format!(" {keys:<17}").yellow(), (*what).into()]))
        .collect();
    f.render_widget(Clear, rect);
    f.render_widget(Paragraph::new(lines).block(panel().title(" Keys ")), rect);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_wide_text() {
        assert_eq!(fit("hola", 4), "hola");
        assert_eq!(fit("holas", 4), "hol…");
        assert!(fit("日本語日本語", 5).width() <= 5);
        assert_eq!(fit_end("/a/b/c", 4), "…b/c");
        assert_eq!(fit("abc", 0), "");
    }

    #[test]
    fn scrolls_only_when_needed() {
        assert_eq!(scroll(0, 5, 10, 100), 0);
        assert_eq!(scroll(0, 99, 10, 100), 90);
        assert_eq!(scroll(90, 0, 10, 100), 0);
        assert_eq!(scroll(5, 0, 10, 3), 0);
        assert_eq!(scroll(0, 3, 0, 5), 4);
    }

    #[test]
    fn formats_sizes() {
        assert_eq!(size(1023), "1023 B");
        assert_eq!(size(1536), "1.5 K");
        assert_eq!(size(1024 * 1024 - 1), "1.0 M");
    }
}
