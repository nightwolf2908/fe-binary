//! Operaciones sobre archivos. Ninguna sobrescribe algo que ya exista.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

const CHUNK: u64 = 8 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    Copy,
    Move,
    Trash,
}

/// Avance compartido con la interfaz: bytes al copiar, elementos en la papelera.
#[derive(Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
}

impl Progress {
    fn advance(&self, n: u64) {
        self.done.fetch_add(n, Ordering::Relaxed);
    }

    fn expect(&self, n: u64) {
        self.total.fetch_add(n, Ordering::Relaxed);
    }
}

/// Bytes por copiar; lo ilegible cuenta cero y ya fallará al copiarlo.
fn tree_size(path: &Path) -> u64 {
    match path.symlink_metadata() {
        Ok(m) if m.is_file() => m.len(),
        Ok(m) if m.is_dir() => fs::read_dir(path)
            .map_or(0, |entries| entries.flatten().map(|e| tree_size(&e.path())).sum()),
        _ => 0,
    }
}

#[derive(Default)]
pub struct Report {
    pub done: usize,
    pub errors: Vec<String>,
    /// Último destino creado, para dejar el cursor sobre él.
    pub last: Option<PathBuf>,
}

/// Como `exists`, pero también cuenta los enlaces rotos.
pub fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

fn other(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

pub fn run(op: Op, sources: &[PathBuf], dest: &Path, progress: &Progress) -> Report {
    match op {
        Op::Copy => progress.expect(sources.iter().map(|s| tree_size(s)).sum()),
        Op::Trash => progress.expect(sources.len() as u64),
        // Mover suele ser instantáneo; el tamaño se calcula solo si hay que copiar.
        Op::Move => {}
    }
    let mut report = Report::default();
    for src in sources {
        let result = match op {
            Op::Copy => copy_into(src, dest, progress).map(Some),
            Op::Move => move_into(src, dest, progress),
            Op::Trash => {
                let result = trash(src);
                progress.advance(1);
                result.map(|_| None)
            }
        };
        match result {
            Ok(path) => {
                report.done += 1;
                if path.is_some() {
                    report.last = path;
                }
            }
            Err(e) => {
                let name = src.file_name().unwrap_or(src.as_os_str());
                report.errors.push(format!("{}: {e}", name.to_string_lossy()));
            }
        }
    }
    report
}

/// Ruta libre dentro de `dir`: `foto.jpg`, `foto (1).jpg`, `foto (2).jpg`...
/// `used` son nombres ya reservados aunque aún no existan.
pub fn free_path(dir: &Path, name: &OsStr, is_dir: bool, used: &[PathBuf]) -> PathBuf {
    let free = |p: &PathBuf| !exists(p) && !used.contains(p);
    let first = dir.join(name);
    if free(&first) {
        return first;
    }
    let as_path = Path::new(name);
    let (stem, ext) = match (is_dir, as_path.file_stem(), as_path.extension()) {
        (false, Some(stem), Some(ext)) => (stem, Some(ext)),
        _ => (name, None),
    };
    (1u32..)
        .map(|n| {
            let mut candidate = OsString::from(stem);
            candidate.push(format!(" ({n})"));
            if let Some(ext) = ext {
                candidate.push(".");
                candidate.push(ext);
            }
            dir.join(candidate)
        })
        .find(free)
        .expect("siempre hay un nombre libre")
}

/// Calcula el destino y rechaza meter una carpeta dentro de sí misma.
fn target_for(src: &Path, dest: &Path) -> io::Result<PathBuf> {
    let name = src.file_name().ok_or_else(|| other("invalid path"))?;
    let is_dir = src.symlink_metadata()?.is_dir();
    if is_dir && dest.canonicalize()?.starts_with(src.canonicalize()?) {
        return Err(other("can't put a folder inside itself"));
    }
    Ok(free_path(dest, name, is_dir, &[]))
}

fn copy_into(src: &Path, dest: &Path, progress: &Progress) -> io::Result<PathBuf> {
    let target = target_for(src, dest)?;
    copy_tree(src, &target, progress)?;
    Ok(target)
}

fn move_into(src: &Path, dest: &Path, progress: &Progress) -> io::Result<Option<PathBuf>> {
    // Mover a la misma carpeta no cambia nada.
    if let Some(parent) = src.parent()
        && parent.canonicalize()? == dest.canonicalize()?
    {
        src.symlink_metadata()?;
        return Ok(Some(src.to_path_buf()));
    }
    let target = target_for(src, dest)?;
    match fs::rename(src, &target) {
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
            // El original solo se borra cuando la copia está completa.
            progress.expect(tree_size(src));
            copy_tree(src, &target, progress)?;
            let removed = if src.symlink_metadata()?.is_dir() {
                fs::remove_dir_all(src)
            } else {
                fs::remove_file(src)
            };
            removed.map_err(|e| other(format!("copied, but the original couldn't be removed: {e}")))?;
        }
        result => result?,
    }
    Ok(Some(target))
}

/// Copia recursiva. Si falla, retira lo que ella misma creó.
fn copy_tree(src: &Path, dst: &Path, progress: &Progress) -> io::Result<()> {
    let meta = src.symlink_metadata()?;
    let kind = meta.file_type();
    if kind.is_symlink() {
        std::os::unix::fs::symlink(fs::read_link(src)?, dst)
    } else if kind.is_dir() {
        fs::create_dir(dst)?;
        let fill = || -> io::Result<()> {
            for entry in fs::read_dir(src)? {
                let entry = entry?;
                copy_tree(&entry.path(), &dst.join(entry.file_name()), progress)?;
            }
            let _ = File::open(dst).and_then(|d| d.set_modified(meta.modified()?));
            fs::set_permissions(dst, meta.permissions())
        };
        fill().inspect_err(|_| {
            let _ = fs::remove_dir_all(dst);
        })
    } else if kind.is_file() {
        let mut input = File::open(src)?;
        let mut output = OpenOptions::new().write(true).create_new(true).open(dst)?;
        let mut fill = || -> io::Result<()> {
            // Por trozos, para informar del avance en archivos grandes.
            loop {
                let n = io::copy(&mut input.by_ref().take(CHUNK), &mut output)?;
                if n == 0 {
                    break;
                }
                progress.advance(n);
            }
            let _ = output.set_modified(meta.modified()?);
            output.set_permissions(meta.permissions())
        };
        fill().inspect_err(|_| {
            let _ = fs::remove_file(dst);
        })
    } else {
        let name = src.file_name().unwrap_or_default().to_string_lossy();
        Err(other(format!("special files can't be copied ({name})")))
    }
}

fn trash(path: &Path) -> io::Result<()> {
    let out = Command::new("gio")
        .args(["trash", "--"])
        .arg(path)
        .env("LC_ALL", "C.UTF-8")
        .env_remove("LANGUAGE")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| other(format!("couldn't run gio: {e}")))?;
    if out.status.success() {
        return Ok(());
    }
    // gio responde «gio: URI: motivo»; basta con el motivo.
    let msg = String::from_utf8_lossy(&out.stderr);
    let reason = msg.trim().splitn(3, ": ").last().unwrap_or_default();
    Err(other(format!("trash isn't available here ({reason})")))
}

pub fn check_name(name: &str) -> io::Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) {
        return Err(other("invalid name"));
    }
    Ok(())
}

pub fn rename(src: &Path, name: &str) -> io::Result<PathBuf> {
    check_name(name)?;
    let dst = src.with_file_name(name);
    if dst == src {
        return Ok(dst);
    }
    if exists(&dst) {
        return Err(other(format!("\"{name}\" already exists")));
    }
    fs::rename(src, &dst)?;
    Ok(dst)
}

pub fn create(dir: &Path, name: &str, folder: bool) -> io::Result<PathBuf> {
    check_name(name)?;
    let path = dir.join(name);
    let result = if folder {
        fs::create_dir(&path)
    } else {
        OpenOptions::new().write(true).create_new(true).open(&path).map(drop)
    };
    match result {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            Err(other(format!("\"{name}\" already exists")))
        }
        result => result.map(|_| path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::atomic::{AtomicU32, Ordering};

    fn run(op: Op, sources: &[PathBuf], dest: &Path) -> Report {
        super::run(op, sources, dest, &Progress::default())
    }

    struct Tmp(PathBuf);
    impl Tmp {
        fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("fe-test-{}-{n}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            Tmp(dir)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn copy_never_overwrites() {
        let t = Tmp::new();
        let a = t.0.join("a.txt");
        fs::write(&a, "uno").unwrap();
        for _ in 0..2 {
            assert!(run(Op::Copy, std::slice::from_ref(&a), &t.0).errors.is_empty());
        }
        assert_eq!(fs::read_to_string(&a).unwrap(), "uno");
        assert!(t.0.join("a (1).txt").exists() && t.0.join("a (2).txt").exists());
    }

    #[test]
    fn copy_tree_keeps_links_and_modes() {
        let t = Tmp::new();
        let src = t.0.join("src");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("sub/run.sh"), "x").unwrap();
        fs::set_permissions(src.join("sub/run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        symlink("no-existe", src.join("roto")).unwrap();
        let dst = t.0.join("dst");
        fs::create_dir(&dst).unwrap();
        assert!(run(Op::Copy, &[src], &dst).errors.is_empty());
        let mode = fs::metadata(dst.join("src/sub/run.sh")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
        assert_eq!(fs::read_link(dst.join("src/roto")).unwrap(), Path::new("no-existe"));
    }

    #[test]
    fn progress_reaches_total() {
        let t = Tmp::new();
        let src = t.0.join("src");
        fs::create_dir_all(src.join("sub")).unwrap();
        let big = vec![7u8; CHUNK as usize * 2 + 5];
        fs::write(src.join("sub/big"), &big).unwrap();
        fs::write(src.join("small"), "abc").unwrap();
        let dst = t.0.join("dst");
        fs::create_dir(&dst).unwrap();
        let p = Progress::default();
        assert!(super::run(Op::Copy, &[src], &dst, &p).errors.is_empty());
        assert!(fs::read(dst.join("src/sub/big")).unwrap() == big);
        assert_eq!(p.total.load(Ordering::Relaxed), big.len() as u64 + 3);
        assert_eq!(p.done.load(Ordering::Relaxed), p.total.load(Ordering::Relaxed));
    }

    #[test]
    fn refuses_folder_into_itself() {
        let t = Tmp::new();
        let a = t.0.join("a");
        fs::create_dir_all(a.join("b")).unwrap();
        for op in [Op::Copy, Op::Move] {
            assert_eq!(run(op, std::slice::from_ref(&a), &a.join("b")).errors.len(), 1);
        }
        assert_eq!(fs::read_dir(a.join("b")).unwrap().count(), 0);
    }

    #[test]
    fn move_avoids_collisions() {
        let t = Tmp::new();
        let d = t.0.join("d");
        fs::create_dir(&d).unwrap();
        fs::write(t.0.join("f"), "nuevo").unwrap();
        fs::write(d.join("f"), "viejo").unwrap();
        assert_eq!(run(Op::Move, &[t.0.join("f")], &d).done, 1);
        assert_eq!(fs::read_to_string(d.join("f")).unwrap(), "viejo");
        assert_eq!(fs::read_to_string(d.join("f (1)")).unwrap(), "nuevo");
        assert!(!t.0.join("f").exists());
        // Mover a su propia carpeta la deja igual.
        run(Op::Move, &[d.join("f")], &d);
        assert_eq!(fs::read_dir(&d).unwrap().count(), 2);
    }

    #[test]
    fn rename_and_create_refuse_existing_and_bad_names() {
        let t = Tmp::new();
        let a = create(&t.0, "a", false).unwrap();
        create(&t.0, "b", true).unwrap();
        assert!(rename(&a, "b").is_err());
        assert!(create(&t.0, "a", false).is_err());
        for bad in ["", ".", "..", "x/y"] {
            assert!(rename(&a, bad).is_err() && create(&t.0, bad, false).is_err());
        }
        assert!(rename(&a, "c").unwrap().exists());
    }
}
