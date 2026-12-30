//! Estado del explorador y respuesta a las teclas.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::fsops::{self, Op, Progress, Report};
use crate::picker::{Accept, Kind, Picker};
use crate::preview::{self, Preview, clean};
use crate::search::Search;

pub struct Entry {
    pub name: OsString,
    /// Nombre listo para mostrar.
    pub label: String,
    key: String,
    pub is_dir: bool,
    pub is_link: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub mode: u32,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Sort {
    Name,
    Size,
    Date,
}

impl Sort {
    pub fn label(self) -> &'static str {
        match self {
            Sort::Name => "name",
            Sort::Size => "size",
            Sort::Date => "date",
        }
    }
}

#[derive(Clone, PartialEq)]
pub enum Ask {
    Filter,
    NewFile,
    NewDir,
    Rename(PathBuf),
    SaveAs,
}

pub enum Confirm {
    Trash(Vec<PathBuf>),
    /// Guardar sobre un archivo que ya existe.
    Overwrite(PathBuf),
    Quit { cd: bool },
}

pub enum Mode {
    Normal,
    Help,
    /// `cursor` cuenta caracteres, no bytes.
    Input { ask: Ask, text: String, cursor: usize },
    Confirm(Confirm),
    Search(Box<Search>),
}

pub struct Job {
    pub op: Op,
    pub progress: Arc<Progress>,
    pub started: Instant,
    rx: Receiver<Report>,
}

/// Lo que el bucle principal debe hacer fuera del estado.
pub enum Action {
    None,
    Edit(PathBuf),
    OpenDefault(PathBuf),
    Quit { cd: bool },
    /// Respuesta para la app que pidió archivos.
    Choose(Vec<PathBuf>),
}

pub struct App {
    pub cwd: PathBuf,
    entries: Vec<Entry>,
    visible: Vec<usize>,
    pub cursor: usize,
    pub offset: usize,
    /// Filas de la lista; lo actualiza la interfaz al dibujar.
    pub rows: usize,
    pub marked: HashSet<OsString>,
    pub filter: String,
    pub show_hidden: bool,
    pub sort: Sort,
    pub reverse: bool,
    pub clipboard: Option<(Op, Vec<PathBuf>)>,
    pub mode: Mode,
    /// Mensaje y si es un error.
    pub status: Option<(String, bool)>,
    pub preview: Preview,
    /// Nombre y permisos de lo que muestra la vista previa.
    pub preview_info: Option<(String, u32)>,
    pub preview_scroll: usize,
    preview_key: Option<(PathBuf, Option<SystemTime>, u64)>,
    remembered: HashMap<PathBuf, OsString>,
    dir_mtime: Option<SystemTime>,
    last_check: Instant,
    pub job: Option<Job>,
    /// Presente cuando otra app pidió elegir archivos.
    pub picker: Option<Picker>,
    accept: Accept,
}

fn read_entries(dir: &Path, show_hidden: bool) -> io::Result<Vec<Entry>> {
    use std::os::unix::fs::MetadataExt;
    let mut out = Vec::new();
    for item in fs::read_dir(dir)?.flatten() {
        let name = item.file_name();
        let label = clean(&name.to_string_lossy());
        if !show_hidden && label.starts_with('.') {
            continue;
        }
        let own = item.metadata().ok();
        let is_link = own.as_ref().is_some_and(|m| m.is_symlink());
        let meta = if is_link { fs::metadata(item.path()).ok().or(own) } else { own };
        out.push(Entry {
            key: label.to_lowercase(),
            is_dir: meta.as_ref().is_some_and(|m| m.is_dir()),
            is_link,
            size: meta.as_ref().map_or(0, |m| m.len()),
            modified: meta.as_ref().and_then(|m| m.modified().ok()),
            mode: meta.as_ref().map_or(0, |m| m.mode()),
            name,
            label,
        });
    }
    Ok(out)
}

fn mtime(dir: &Path) -> Option<SystemTime> {
    fs::metadata(dir).and_then(|m| m.modified()).ok()
}

fn byte_at(text: &str, chars: usize) -> usize {
    text.char_indices().nth(chars).map_or(text.len(), |(i, _)| i)
}

/// Mueve una posición y, al pasarse de un extremo, sigue por el otro.
fn wrap(at: usize, delta: isize, len: usize) -> usize {
    if len == 0 { 0 } else { (at as isize + delta).rem_euclid(len as isize) as usize }
}

fn clamp(at: usize, delta: isize, len: usize) -> usize {
    at.saturating_add_signed(delta).min(len.saturating_sub(1))
}

/// Edición de una línea de texto; `cursor` cuenta caracteres.
fn edit_text(code: KeyCode, ctrl: bool, text: &mut String, cursor: &mut usize) {
    let len = text.chars().count();
    match code {
        KeyCode::Left => *cursor = cursor.saturating_sub(1),
        KeyCode::Right => *cursor = (*cursor + 1).min(len),
        KeyCode::Home => *cursor = 0,
        KeyCode::End => *cursor = len,
        KeyCode::Backspace if *cursor > 0 => {
            *cursor -= 1;
            text.remove(byte_at(text, *cursor));
        }
        KeyCode::Delete if *cursor < len => {
            text.remove(byte_at(text, *cursor));
        }
        KeyCode::Char('u') if ctrl => {
            text.clear();
            *cursor = 0;
        }
        KeyCode::Char(c) if !ctrl => {
            text.insert(byte_at(text, *cursor), c);
            *cursor += 1;
        }
        _ => {}
    }
}

impl App {
    pub fn new(cwd: PathBuf) -> io::Result<Self> {
        let mut app = App {
            cwd: PathBuf::new(),
            entries: Vec::new(),
            visible: Vec::new(),
            cursor: 0,
            offset: 0,
            rows: 1,
            marked: HashSet::new(),
            filter: String::new(),
            show_hidden: false,
            sort: Sort::Name,
            reverse: false,
            clipboard: None,
            mode: Mode::Normal,
            status: None,
            preview: Preview::Empty,
            preview_info: None,
            preview_scroll: 0,
            preview_key: None,
            remembered: HashMap::new(),
            dir_mtime: None,
            last_check: Instant::now(),
            job: None,
            picker: None,
            accept: Accept::All,
        };
        app.enter(cwd)?;
        Ok(app)
    }

    pub fn start_picker(&mut self, picker: Picker) {
        self.accept = picker.accept();
        self.picker = Some(picker);
        self.rearrange();
    }

    pub fn len(&self) -> usize {
        self.visible.len()
    }

    pub fn get(&self, row: usize) -> Option<&Entry> {
        self.visible.get(row).map(|&i| &self.entries[i])
    }

    pub fn current(&self) -> Option<&Entry> {
        self.get(self.cursor)
    }

    fn current_path(&self) -> Option<PathBuf> {
        self.current().map(|e| self.cwd.join(&e.name))
    }

    /// Hay trabajo en segundo plano y conviene redibujar a menudo.
    pub fn busy(&self) -> bool {
        self.job.is_some() || matches!(&self.mode, Mode::Search(s) if s.running())
    }

    fn info(&mut self, msg: impl Into<String>) {
        self.status = Some((msg.into(), false));
    }

    pub fn error(&mut self, msg: impl std::fmt::Display) {
        self.status = Some((clean(&msg.to_string()), true));
    }

    // --- Listado ---

    fn enter(&mut self, dir: PathBuf) -> io::Result<()> {
        // Se lee antes de cambiar nada: si falla, seguimos donde estábamos.
        let stamp = mtime(&dir);
        let entries = read_entries(&dir, self.show_hidden)?;
        if let Some(name) = self.current().map(|e| e.name.clone()) {
            self.remembered.insert(self.cwd.clone(), name);
        }
        self.cwd = dir;
        self.entries = entries;
        self.dir_mtime = stamp;
        self.marked.clear();
        self.filter.clear();
        self.offset = 0;
        self.arrange(self.remembered.get(&self.cwd).cloned());
        Ok(())
    }

    fn go(&mut self, dir: PathBuf) {
        if let Err(e) = self.enter(dir) {
            self.error(e);
        }
    }

    fn go_up(&mut self) {
        let Some(parent) = self.cwd.parent().map(Path::to_path_buf) else { return };
        if let Some(name) = self.cwd.file_name() {
            self.remembered.insert(parent.clone(), name.to_os_string());
        }
        self.go(parent);
    }

    /// Va a la carpeta de `path` y deja el cursor sobre él.
    fn reveal(&mut self, path: &Path) {
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else { return };
        if !fsops::exists(path) {
            return self.error("That file no longer exists");
        }
        match self.enter(dir.to_path_buf()) {
            Ok(()) => self.arrange(Some(name.to_os_string())),
            Err(e) => self.error(e),
        }
    }

    pub fn reload(&mut self) {
        self.reload_at(None);
    }

    fn reload_at(&mut self, select: Option<OsString>) {
        let stamp = mtime(&self.cwd);
        match read_entries(&self.cwd, self.show_hidden) {
            Ok(entries) => {
                let keep = select.or_else(|| self.current().map(|e| e.name.clone()));
                self.entries = entries;
                self.dir_mtime = stamp;
                let names: HashSet<_> = self.entries.iter().map(|e| &e.name).collect();
                self.marked.retain(|m| names.contains(m));
                self.arrange(keep);
            }
            Err(e) => {
                // La carpeta desapareció: subir a la primera que siga ahí.
                self.error(e);
                let alive = self.cwd.ancestors().skip(1).find(|p| fs::read_dir(p).is_ok());
                if let Some(dir) = alive.map(Path::to_path_buf) {
                    let _ = self.enter(dir);
                }
            }
        }
    }

    /// Ordena, filtra y coloca el cursor sobre `select` si está visible.
    fn arrange(&mut self, select: Option<OsString>) {
        let (sort, reverse) = (self.sort, self.reverse);
        self.entries.sort_by(|a, b| {
            let by_name = || a.key.cmp(&b.key).then_with(|| a.name.cmp(&b.name));
            let order = match sort {
                Sort::Name => by_name(),
                Sort::Size => b.size.cmp(&a.size).then_with(by_name),
                Sort::Date => b.modified.cmp(&a.modified).then_with(by_name),
            };
            let order = if reverse { order.reverse() } else { order };
            b.is_dir.cmp(&a.is_dir).then(order)
        });
        let needle = self.filter.to_lowercase();
        self.visible = (0..self.entries.len())
            .filter(|&i| {
                let e = &self.entries[i];
                e.key.contains(&needle) && self.accept.allows(&e.name, e.is_dir)
            })
            .collect();
        let found = select
            .and_then(|name| self.visible.iter().position(|&i| self.entries[i].name == name));
        self.cursor = found.unwrap_or(self.cursor).min(self.visible.len().saturating_sub(1));
        if found.is_none() && self.offset == 0 && self.cursor >= self.visible.len() {
            self.cursor = 0;
        }
    }

    fn rearrange(&mut self) {
        let keep = self.current().map(|e| e.name.clone());
        self.arrange(keep);
    }

    pub fn refresh_preview(&mut self) {
        use std::os::unix::fs::MetadataExt;
        let (key, info) = match &self.mode {
            Mode::Search(s) => match s.current() {
                Some(hit) => {
                    let meta = fs::metadata(&hit.path).or_else(|_| hit.path.symlink_metadata()).ok();
                    let name = hit.path.file_name().unwrap_or_default().to_string_lossy();
                    let modified = meta.as_ref().and_then(|m| m.modified().ok());
                    let size = meta.as_ref().map_or(0, |m| m.len());
                    let mode = meta.as_ref().map_or(0, |m| m.mode());
                    (Some((hit.path.clone(), modified, size)), Some((clean(&name), mode)))
                }
                None => (None, None),
            },
            _ => match self.current() {
                Some(e) => (
                    Some((self.cwd.join(&e.name), e.modified, e.size)),
                    Some((e.label.clone(), e.mode)),
                ),
                None => (None, None),
            },
        };
        self.preview_info = info;
        if key == self.preview_key {
            return;
        }
        self.preview = match &key {
            Some((path, ..)) => preview::load(path, self.show_hidden),
            None => Preview::Empty,
        };
        self.preview_scroll = 0;
        self.preview_key = key;
    }

    /// Trabajo periódico: resultados en segundo plano y cambios en disco.
    pub fn tick(&mut self) {
        if let Mode::Search(search) = &mut self.mode {
            search.collect();
        }
        let finished = match &self.job {
            Some(job) => match job.rx.try_recv() {
                Ok(report) => Some((job.op, report)),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some((
                    job.op,
                    Report { errors: vec!["the operation was interrupted".into()], ..Report::default() },
                )),
            },
            None => None,
        };
        if let Some((op, report)) = finished {
            self.job = None;
            self.finish(op, report);
        } else if self.last_check.elapsed() >= Duration::from_millis(900) {
            self.last_check = Instant::now();
            if mtime(&self.cwd) != self.dir_mtime {
                self.reload();
            }
        }
    }

    fn finish(&mut self, op: Op, report: Report) {
        let verb = match op {
            Op::Copy => "Copied",
            Op::Move => "Moved",
            Op::Trash => "Moved to trash",
        };
        // Si el usuario ya cambió de carpeta, no movemos su cursor.
        let select = report
            .last
            .filter(|p| p.parent() == Some(self.cwd.as_path()))
            .and_then(|p| p.file_name().map(OsString::from));
        self.reload_at(select);
        match report.errors.first() {
            None => self.info(format!("{verb}: {}", report.done)),
            Some(first) => {
                self.error(format!("{verb}: {}. Failed: {}. {first}", report.done, report.errors.len()))
            }
        }
    }

    // --- Operaciones ---

    /// Los marcados o, si no hay, el que está bajo el cursor.
    fn targets(&self) -> Vec<PathBuf> {
        if self.marked.is_empty() {
            return self.current_path().into_iter().collect();
        }
        self.entries
            .iter()
            .filter(|e| self.marked.contains(&e.name))
            .map(|e| self.cwd.join(&e.name))
            .collect()
    }

    fn start(&mut self, op: Op, sources: Vec<PathBuf>) {
        if self.job.is_some() {
            return self.error("Another operation is running; wait for it to finish");
        }
        let (tx, rx) = channel();
        let dest = self.cwd.clone();
        let progress = Arc::new(Progress::default());
        let shared = progress.clone();
        thread::spawn(move || {
            let _ = tx.send(fsops::run(op, &sources, &dest, &shared));
        });
        self.job = Some(Job { op, progress, started: Instant::now(), rx });
        self.status = None;
    }

    fn take(&mut self, op: Op) {
        let targets = self.targets();
        if targets.is_empty() {
            return;
        }
        let verb = if op == Op::Copy { "copy" } else { "move" };
        self.info(format!("{} ready to {verb}. Press p to paste", targets.len()));
        self.clipboard = Some((op, targets));
        self.marked.clear();
    }

    fn paste(&mut self) {
        let Some((op, sources)) = self.clipboard.clone() else {
            return self.info("Nothing to paste");
        };
        if self.job.is_none() && op == Op::Move {
            self.clipboard = None;
        }
        self.start(op, sources);
    }

    fn submit(&mut self, ask: Ask, text: String) -> Action {
        let result = match &ask {
            Ask::Filter => return Action::None,
            Ask::SaveAs => {
                let path = self.cwd.join(&text);
                match fsops::check_name(&text) {
                    Ok(()) if path.is_dir() => Err(io::Error::other("that's a folder")),
                    Ok(()) if fsops::exists(&path) => {
                        self.mode = Mode::Confirm(Confirm::Overwrite(path));
                        return Action::None;
                    }
                    Ok(()) => return Action::Choose(vec![path]),
                    Err(e) => Err(e),
                }
            }
            Ask::NewFile => fsops::create(&self.cwd, &text, false),
            Ask::NewDir => fsops::create(&self.cwd, &text, true),
            Ask::Rename(src) => fsops::rename(src, &text),
        };
        match result {
            Ok(path) => {
                self.filter.clear();
                self.reload_at(path.file_name().map(OsString::from));
                if text.starts_with('.') && !self.show_hidden {
                    self.info("Done. It's hidden: press . to show it");
                }
            }
            Err(e) => {
                self.error(e);
                // Se conserva lo escrito para poder corregirlo.
                let cursor = text.chars().count();
                self.mode = Mode::Input { ask, text, cursor };
            }
        }
        Action::None
    }

    /// Abre el campo del nombre con el cursor antes de la extensión.
    fn ask_name(&mut self, ask: Ask, name: String, is_dir: bool) {
        let cut = match name.rfind('.') {
            Some(i) if i > 0 && !is_dir => i,
            _ => name.len(),
        };
        let cursor = name[..cut].chars().count();
        self.ask(ask, name, cursor);
    }

    /// Entrega lo elegido, si encaja con lo que pidió la app.
    fn choose(&mut self, kind: Kind, multiple: bool, paths: Vec<PathBuf>) -> Action {
        let problem = if paths.is_empty() {
            "Nothing to choose here"
        } else if paths.len() > 1 && !multiple {
            "This app accepts only one item"
        } else if kind == Kind::File && paths.iter().any(|p| p.is_dir()) {
            "This app wants files, not folders"
        } else if kind == Kind::Folder && paths.iter().any(|p| !p.is_dir()) {
            "This app wants a folder"
        } else {
            return Action::Choose(paths);
        };
        self.error(problem);
        Action::None
    }

    /// Teclas propias del selector; `None` si la tecla hace lo de siempre.
    fn picker_key(&mut self, code: KeyCode) -> Option<Action> {
        let request = &self.picker.as_ref()?.request;
        let (kind, multiple) = (request.kind, request.multiple);
        let suggested = request.name.clone();
        let on_dir = self.current().is_some_and(|e| e.is_dir);
        match (code, kind) {
            (KeyCode::Char('t'), Kind::File | Kind::Save) => {
                let picker = self.picker.as_mut()?;
                picker.next_filter();
                self.accept = picker.accept();
                self.rearrange();
            }
            (KeyCode::Char('c'), Kind::Save) => {
                let name = suggested.unwrap_or_default().to_string_lossy().into_owned();
                self.ask_name(Ask::SaveAs, name, false);
            }
            (KeyCode::Char('c'), Kind::SaveMany) | (KeyCode::Char('C'), Kind::Folder) => {
                return Some(Action::Choose(vec![self.cwd.clone()]));
            }
            (KeyCode::Char('c'), _) => {
                let targets = self.targets();
                return Some(self.choose(kind, multiple, targets));
            }
            (KeyCode::Enter, Kind::File | Kind::Folder) if !self.marked.is_empty() => {
                let targets = self.targets();
                return Some(self.choose(kind, multiple, targets));
            }
            (KeyCode::Enter, Kind::File) if !on_dir => {
                let targets = self.targets();
                return Some(self.choose(kind, multiple, targets));
            }
            // Guardar sobre un archivo: se propone su nombre.
            (KeyCode::Enter, Kind::Save) if !on_dir => {
                let name = self.current().map(|e| e.name.to_string_lossy().into_owned());
                let name = name.or(suggested.map(|n| n.to_string_lossy().into_owned()));
                self.ask_name(Ask::SaveAs, name.unwrap_or_default(), false);
            }
            // La flecha derecha solo entra en carpetas: no elige sin querer.
            (KeyCode::Right | KeyCode::Char('l'), _) if !on_dir => {}
            _ => return None,
        }
        Some(Action::None)
    }

    fn quit(&mut self, cd: bool) -> Action {
        if self.job.is_some() {
            self.mode = Mode::Confirm(Confirm::Quit { cd });
            return Action::None;
        }
        Action::Quit { cd }
    }

    // --- Teclado ---

    pub fn paste_text(&mut self, pasted: &str) {
        let pasted: String = pasted.chars().filter(|c| !c.is_control()).collect();
        let insert = |text: &mut String, cursor: &mut usize| {
            text.insert_str(byte_at(text, *cursor), &pasted);
            *cursor += pasted.chars().count();
        };
        match &mut self.mode {
            Mode::Input { text, cursor, .. } => {
                insert(text, cursor);
                self.live_filter();
            }
            Mode::Search(s) => {
                insert(&mut s.text, &mut s.cursor);
                s.restart();
            }
            _ => {}
        }
    }

    fn live_filter(&mut self) {
        if let Mode::Input { ask: Ask::Filter, text, .. } = &self.mode {
            self.filter = text.clone();
            self.rearrange();
        }
    }

    pub fn key(&mut self, key: KeyEvent) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            return self.quit(false);
        }
        match std::mem::replace(&mut self.mode, Mode::Normal) {
            Mode::Normal => return self.normal_key(key.code, ctrl),
            Mode::Help => {}
            Mode::Confirm(what) => {
                if matches!(key.code, KeyCode::Char('y' | 'Y')) {
                    match what {
                        Confirm::Trash(paths) => {
                            self.marked.clear();
                            self.start(Op::Trash, paths);
                        }
                        Confirm::Overwrite(path) => return Action::Choose(vec![path]),
                        Confirm::Quit { cd } => return Action::Quit { cd },
                    }
                }
            }
            Mode::Search(search) => self.search_key(key.code, ctrl, search),
            Mode::Input { ask, text, cursor } => {
                return self.input_key(key.code, ctrl, ask, text, cursor);
            }
        }
        Action::None
    }

    fn input_key(
        &mut self,
        code: KeyCode,
        ctrl: bool,
        ask: Ask,
        mut text: String,
        mut cursor: usize,
    ) -> Action {
        match code {
            KeyCode::Esc => {
                if ask == Ask::Filter {
                    self.filter.clear();
                    self.rearrange();
                }
                return Action::None;
            }
            KeyCode::Enter => return self.submit(ask, text),
            _ => edit_text(code, ctrl, &mut text, &mut cursor),
        }
        self.mode = Mode::Input { ask, text, cursor };
        self.live_filter();
        Action::None
    }

    fn search_key(&mut self, code: KeyCode, ctrl: bool, mut search: Box<Search>) {
        let page = self.rows.max(1) as isize;
        let (at, len) = (search.selected, search.hits.len());
        match code {
            KeyCode::Esc => return,
            KeyCode::Enter => {
                if let Some(hit) = search.current() {
                    return self.reveal(&hit.path);
                }
            }
            KeyCode::Up => search.selected = wrap(at, -1, len),
            KeyCode::Down => search.selected = wrap(at, 1, len),
            KeyCode::PageUp => search.selected = clamp(at, -page, len),
            KeyCode::PageDown => search.selected = clamp(at, page, len),
            _ => {
                let before = search.text.clone();
                let s = &mut *search;
                edit_text(code, ctrl, &mut s.text, &mut s.cursor);
                if s.text != before {
                    s.restart();
                }
            }
        }
        self.mode = Mode::Search(search);
    }

    fn find(&mut self, root: PathBuf) {
        self.mode = Mode::Search(Box::new(Search::new(root, self.show_hidden, self.accept.clone())));
    }

    fn step(&mut self, delta: isize) {
        self.cursor = clamp(self.cursor, delta, self.visible.len());
    }

    fn ask(&mut self, ask: Ask, text: String, cursor: usize) {
        self.mode = Mode::Input { ask, text, cursor };
    }

    fn normal_key(&mut self, code: KeyCode, ctrl: bool) -> Action {
        self.status = None;
        let page = self.rows.max(1) as isize;
        if ctrl {
            match code {
                KeyCode::Char('d') => self.step(page / 2),
                KeyCode::Char('u') => self.step(-page / 2),
                _ => {}
            }
            return Action::None;
        }
        if let Some(action) = self.picker_key(code) {
            return action;
        }
        match code {
            KeyCode::Char('q') => return self.quit(true),
            KeyCode::Char('Q') => return self.quit(false),
            KeyCode::Char('?') => self.mode = Mode::Help,

            KeyCode::Down | KeyCode::Char('j') => {
                self.cursor = wrap(self.cursor, 1, self.visible.len())
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.cursor = wrap(self.cursor, -1, self.visible.len())
            }
            KeyCode::PageDown => self.step(page),
            KeyCode::PageUp => self.step(-page),
            KeyCode::Home | KeyCode::Char('g') => self.cursor = 0,
            KeyCode::End | KeyCode::Char('G') => self.step(isize::MAX),
            KeyCode::Char('J') => {
                let lines = match &self.preview {
                    Preview::Text(l) => l.len(),
                    Preview::Dir(l) => l.len(),
                    _ => 0,
                };
                self.preview_scroll = (self.preview_scroll + 5).min(lines.saturating_sub(1));
            }
            KeyCode::Char('K') => self.preview_scroll = self.preview_scroll.saturating_sub(5),

            KeyCode::Left | KeyCode::Backspace | KeyCode::Char('h') => self.go_up(),
            KeyCode::Right | KeyCode::Enter | KeyCode::Char('l') => {
                if let Some(path) = self.current_path() {
                    if self.current().is_some_and(|e| e.is_dir) {
                        self.go(path);
                    } else if preview::is_text(&path) {
                        return Action::Edit(path);
                    } else {
                        return Action::OpenDefault(path);
                    }
                }
            }
            KeyCode::Char('~') => {
                if let Some(home) = std::env::home_dir() {
                    self.go(home);
                }
            }
            KeyCode::Char('e') => match self.current_path() {
                Some(_) if self.current().is_some_and(|e| e.is_dir) => {
                    self.info("That's a folder: press Enter to open it")
                }
                Some(path) => return Action::Edit(path),
                None => {}
            },
            KeyCode::Char('o') => {
                if let Some(path) = self.current_path() {
                    return Action::OpenDefault(path);
                }
            }

            KeyCode::Char(' ') => {
                if let Some(name) = self.current().map(|e| e.name.clone()) {
                    if !self.marked.remove(&name) {
                        self.marked.insert(name);
                    }
                    self.step(1);
                }
            }
            KeyCode::Char('a') => {
                let names: Vec<_> =
                    self.visible.iter().map(|&i| self.entries[i].name.clone()).collect();
                if names.iter().all(|n| self.marked.contains(n)) {
                    self.marked.clear();
                } else {
                    self.marked.extend(names);
                }
            }
            KeyCode::Esc => {
                // Primero suelta las marcas; después, el filtro.
                if self.marked.is_empty() {
                    self.filter.clear();
                    self.rearrange();
                } else {
                    self.marked.clear();
                }
            }

            KeyCode::Char('y') => self.take(Op::Copy),
            KeyCode::Char('x') => self.take(Op::Move),
            KeyCode::Char('p') => self.paste(),
            KeyCode::Char('d') | KeyCode::Delete => {
                let targets = self.targets();
                if !targets.is_empty() {
                    self.mode = Mode::Confirm(Confirm::Trash(targets));
                }
            }
            KeyCode::Char('n') => self.ask(Ask::NewFile, String::new(), 0),
            KeyCode::Char('N') => self.ask(Ask::NewDir, String::new(), 0),
            KeyCode::Char('r') | KeyCode::F(2) => {
                if let Some(path) = self.current_path() {
                    let is_dir = self.current().is_some_and(|e| e.is_dir);
                    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    self.ask_name(Ask::Rename(path), name, is_dir);
                }
            }

            KeyCode::Char('f') => self.find(self.cwd.clone()),
            KeyCode::Char('F') => self.find(PathBuf::from("/")),
            KeyCode::Char('/') => {
                let text = self.filter.clone();
                let cursor = text.chars().count();
                self.ask(Ask::Filter, text, cursor);
            }
            KeyCode::Char('.') => {
                self.show_hidden = !self.show_hidden;
                self.preview_key = None;
                self.reload();
            }
            KeyCode::Char('s') => {
                self.sort = match self.sort {
                    Sort::Name => Sort::Size,
                    Sort::Size => Sort::Date,
                    Sort::Date => Sort::Name,
                };
                self.rearrange();
            }
            KeyCode::Char('S') => {
                self.reverse = !self.reverse;
                self.rearrange();
            }
            KeyCode::F(5) => self.reload(),
            _ => {}
        }
        Action::None
    }
}
