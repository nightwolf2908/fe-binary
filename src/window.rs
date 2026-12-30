//! Abre `fe` en una ventana de terminal y recoge la respuesta por un socket.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::picker::{Reply, Request};

const START_TIMEOUT: Duration = Duration::from_secs(20);

/// Permite cancelar desde otro hilo una ventana abierta.
#[derive(Clone, Default)]
pub struct Cancel(Arc<(AtomicBool, Mutex<Option<UnixStream>>)>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.0.store(true, Ordering::SeqCst);
        if let Some(stream) = &*self.0.1.lock().unwrap() {
            // Al cortarse la conexión, `fe` se cierra.
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }

    fn cancelled(&self) -> bool {
        self.0.0.load(Ordering::SeqCst)
    }
}

pub fn in_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|d| d.join(program).is_file()))
}

/// Orden para abrir una ventana nueva, en un proceso propio que se pueda cerrar.
fn terminal(id: &str, title: &str) -> io::Result<Vec<OsString>> {
    // FE_TERMINAL permite usar otra: «foot», «alacritty -e»...
    if let Some(custom) = std::env::var("FE_TERMINAL").ok().filter(|t| !t.trim().is_empty()) {
        return Ok(custom.split_whitespace().map(OsString::from).collect());
    }
    // kgx no cierra la ventana cuando acaba el programa. Con un identificador
    // propio no se une a la instancia del usuario y podemos cerrarla nosotros.
    let app_id = format!("--gapplication-app-id=org.fe.Window.{id}");
    let known: &[&[&str]] = &[
        &["kgx", &app_id, "-T", title, "--"],
        &["ghostty", "--gtk-single-instance=false", "-e"],
        &["kitty"],
        &["foot"],
        &["alacritty", "-e"],
        &["wezterm", "start", "--always-new-process", "--"],
        &["konsole", "-e"],
        &["gnome-terminal", "--wait", "--"],
        &["xterm", "-e"],
    ];
    known
        .iter()
        .find(|t| in_path(t[0]))
        .map(|t| t.iter().map(OsString::from).collect())
        .ok_or_else(|| io::Error::other("no terminal found; set FE_TERMINAL"))
}

struct Window {
    child: Child,
    socket: PathBuf,
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.socket);
    }
}

/// Muestra la ventana y espera. `None` si se cerró sin elegir nada.
pub fn open(request: &Request, cancel: &Cancel) -> io::Result<Option<Reply>> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let id = format!("p{}n{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
    // Carpeta privada del usuario: nadie más puede conectarse.
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .ok_or_else(|| io::Error::other("XDG_RUNTIME_DIR is not set"))?;
    let socket = PathBuf::from(dir).join(format!("fe-{id}.sock"));
    let title = if request.title.is_empty() { "fe" } else { &request.title };
    let command = terminal(&id, title)?;
    let listener = UnixListener::bind(&socket)?;
    listener.set_nonblocking(true)?;
    let child = Command::new(&command[0])
        .args(&command[1..])
        .args([std::env::current_exe()?.as_os_str(), OsStr::new("--connect"), socket.as_os_str()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let mut window = match child {
        Ok(child) => Window { child, socket },
        Err(e) => {
            let _ = fs::remove_file(&socket);
            return Err(e);
        }
    };

    let started = Instant::now();
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e),
        }
        if cancel.cancelled() {
            return Ok(None);
        }
        // Algunas terminales delegan en otro proceso y acaban bien enseguida.
        if window.child.try_wait()?.is_some_and(|s| !s.success()) {
            return Err(io::Error::other("the terminal failed to start"));
        }
        if started.elapsed() > START_TIMEOUT {
            return Err(io::Error::other("the terminal took too long to start"));
        }
        thread::sleep(Duration::from_millis(20));
    };
    stream.set_nonblocking(false)?;
    *cancel.0.1.lock().unwrap() = Some(stream.try_clone()?);
    if cancel.cancelled() {
        return Ok(None);
    }
    request.send(&mut stream)?;
    // Si `fe` termina sin responder, la lectura falla: es una cancelación.
    Ok(Reply::receive(&mut stream).ok())
}
