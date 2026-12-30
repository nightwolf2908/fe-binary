mod app;
mod fsops;
mod picker;
mod portal;
mod preview;
mod search;
mod ui;
mod window;

use std::ffi::OsString;
use std::io::{self, IsTerminal, Read, stdout};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyEventKind,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::{DefaultTerminal, Terminal};

use app::{Action, App};
use picker::{Kind, Picker, Reply, Request};

const USAGE: &str = "\
fe: a file explorer for the terminal

Usage: fe [FOLDER]

Options:
      --cd-file FILE  when quitting with q, write the current folder to FILE
      --window        open in a new terminal window
      --portal        run the service that lets other apps use fe to pick files
  -h, --help          show this help
  -V, --version       show the version

Inside the program, press ? to see the keys.";

fn main() -> ExitCode {
    let mut dir: Option<PathBuf> = None;
    let mut cd_file: Option<PathBuf> = None;
    let mut connect: Option<PathBuf> = None;
    let mut in_window = false;
    let mut args = std::env::args_os().skip(1);
    let mut only_paths = false;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--") if !only_paths => only_paths = true,
            Some("-h" | "--help") if !only_paths => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            Some("-V" | "--version") if !only_paths => {
                println!("fe {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            Some("--cd-file") if !only_paths => match args.next() {
                Some(file) => cd_file = Some(file.into()),
                None => return fail("--cd-file needs a file"),
            },
            Some("--portal") if !only_paths => {
                return match portal::serve() {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(e) => fail(e),
                };
            }
            Some("--window") if !only_paths => in_window = true,
            // Uso interno: lo pasa `window::open` al programa que abre.
            Some("--connect") if !only_paths => match args.next() {
                Some(socket) => connect = Some(socket.into()),
                None => return fail("--connect needs a socket"),
            },
            Some(s) if !only_paths && s.starts_with('-') => {
                return fail(format!("unknown option: {s}"));
            }
            _ if dir.is_none() => dir = Some(arg.into()),
            _ => return fail("only one folder is allowed"),
        }
    }
    if in_window {
        let dir = match dir.unwrap_or_else(|| ".".into()).canonicalize() {
            Ok(dir) => dir,
            Err(e) => return fail(e),
        };
        let request = Request { dir: Some(dir), ..Request::default() };
        return match window::open(&request, &window::Cancel::default()) {
            Ok(_) => ExitCode::SUCCESS,
            Err(e) => fail(e),
        };
    }
    if !io::stdin().is_terminal() || !stdout().is_terminal() {
        return fail("must be run in a terminal");
    }
    let dir = dir.unwrap_or_else(|| ".".into());
    let mut stream = None;
    let app = match connect {
        None => dir.canonicalize().and_then(App::new),
        Some(socket) => connect_to(&socket).and_then(|(s, request)| {
            stream = Some(s);
            requested_app(request)
        }),
    };
    let app = match app {
        Ok(app) => app,
        Err(e) => return fail(format!("{}: {e}", dir.display())),
    };

    let mut terminal = ratatui::init();
    let _ = execute!(stdout(), EnableBracketedPaste);
    let result = run(&mut terminal, app);
    let _ = execute!(stdout(), DisableBracketedPaste);
    ratatui::restore();

    match result {
        Ok(Outcome::Chosen(reply)) => match stream.map(|mut s| reply.send(&mut s)) {
            Some(Err(e)) => fail(e),
            _ => ExitCode::SUCCESS,
        },
        Ok(Outcome::Quit(Some(last))) => match cd_file {
            Some(file) => match std::fs::write(&file, last.as_os_str().as_bytes()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => fail(format!("{}: {e}", file.display())),
            },
            None => ExitCode::SUCCESS,
        },
        Ok(Outcome::Quit(None)) => ExitCode::SUCCESS,
        Err(e) => fail(e),
    }
}

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("fe: {msg}");
    ExitCode::FAILURE
}

/// Se conecta a quien abrió esta ventana y lee qué necesita.
fn connect_to(socket: &Path) -> io::Result<(UnixStream, Request)> {
    let mut stream = UnixStream::connect(socket)?;
    let request = Request::receive(&mut stream)?;
    let mut watch = stream.try_clone()?;
    std::thread::spawn(move || {
        // No llega nada más: si la lectura acaba, la app canceló la petición.
        let _ = watch.read(&mut [0]);
        let _ = execute!(stdout(), DisableBracketedPaste);
        ratatui::restore();
        std::process::exit(1);
    });
    Ok((stream, request))
}

fn requested_app(request: Request) -> io::Result<App> {
    // La carpeta propuesta puede no existir ya.
    let home = std::env::home_dir().unwrap_or_else(|| "/".into());
    let wanted = request.dir.clone().unwrap_or_else(|| home.clone());
    let mut app = wanted
        .canonicalize()
        .and_then(App::new)
        .or_else(|_| App::new(home))
        .or_else(|_| App::new("/".into()))?;
    if request.kind != Kind::Browse {
        app.start_picker(Picker::new(request));
    }
    Ok(app)
}

enum Outcome {
    /// Carpeta final, o `None` si no hay que cambiar a ella.
    Quit(Option<PathBuf>),
    Chosen(Reply),
}

fn run(terminal: &mut DefaultTerminal, mut app: App) -> io::Result<Outcome> {
    loop {
        app.tick();
        app.refresh_preview();
        terminal.draw(|f| ui::draw(f, &mut app))?;
        let wait = if app.busy() { 50 } else { 1000 };
        if !event::poll(Duration::from_millis(wait))? {
            continue;
        }
        let action = match event::read()? {
            Event::Key(key) if key.kind != KeyEventKind::Release => app.key(key),
            Event::Paste(text) => {
                app.paste_text(&text);
                Action::None
            }
            _ => Action::None,
        };
        match action {
            Action::None => {}
            Action::Quit { cd } => return Ok(Outcome::Quit(cd.then_some(app.cwd))),
            Action::Choose(paths) => {
                let filter = app.picker.as_ref().map_or(0, |p| p.filter);
                return Ok(Outcome::Chosen(Reply { paths, filter }));
            }
            Action::Edit(path) => {
                if let Err(e) = edit(terminal, &path, &app.cwd)? {
                    app.error(format!("Couldn't open the editor: {e}"));
                }
                app.reload();
            }
            Action::OpenDefault(path) => {
                if let Err(e) = open_default(&path) {
                    app.error(format!("Couldn't run xdg-open: {e}"));
                }
            }
        }
    }
}

/// Cede la terminal al editor. El error externo es de la terminal; el interno, del editor.
fn edit(terminal: &mut DefaultTerminal, path: &Path, cwd: &Path) -> io::Result<io::Result<()>> {
    let editor = ["VISUAL", "EDITOR"]
        .iter()
        .filter_map(std::env::var_os)
        .find(|v| !v.is_empty())
        .or_else(|| ["vi", "vim", "nano"].iter().find(|e| window::in_path(e)).map(OsString::from))
        .unwrap_or_else(|| OsString::from("vi"));
    // Admite valores con argumentos, como «code --wait».
    let editor = editor.to_string_lossy().into_owned();
    let mut words = editor.split_whitespace();
    let program = words.next().unwrap_or("vi");

    execute!(stdout(), DisableBracketedPaste, LeaveAlternateScreen)?;
    disable_raw_mode()?;
    let _ = terminal.show_cursor();
    let result = Command::new(program).args(words).arg(path).current_dir(cwd).status();
    enable_raw_mode()?;
    execute!(stdout(), EnterAlternateScreen, EnableBracketedPaste)?;
    // Se recrea en vez de usar `clear()`, que consulta la posición del cursor y
    // fallaría en una terminal que no responda.
    *terminal = Terminal::new(CrosstermBackend::new(stdout()))?;
    terminal.backend_mut().clear()?;
    Ok(result.map(drop))
}

fn open_default(path: &Path) -> io::Result<()> {
    let mut child = Command::new("xdg-open")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    // Espera en otro hilo para no dejar procesos zombis.
    std::thread::spawn(move || child.wait());
    Ok(())
}
