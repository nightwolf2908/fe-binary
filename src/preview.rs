//! Contenido del panel derecho.

use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

const MAX_BYTES: u64 = 64 * 1024;
const MAX_ENTRIES: usize = 500;

pub enum Preview {
    Empty,
    /// Aviso breve: archivo binario, sin permiso, etc.
    Note(String),
    Text(Vec<String>),
    /// Nombre y si es carpeta.
    Dir(Vec<(String, bool)>),
}

/// Quita caracteres de control, que podrían alterar la terminal.
pub fn clean(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { '\u{fffd}' } else { c }).collect()
}

/// Lee el principio de un archivo normal; `None` si es binario.
fn read_text(path: &Path) -> std::io::Result<Option<String>> {
    let mut buf = Vec::new();
    File::open(path)?.take(MAX_BYTES).read_to_end(&mut buf)?;
    if buf.contains(&0) {
        return Ok(None);
    }
    match std::str::from_utf8(&buf) {
        Ok(s) => Ok(Some(s.to_string())),
        // Un carácter cortado por el límite de lectura no lo hace binario.
        Err(e) if e.error_len().is_none() => {
            Ok(Some(String::from_utf8_lossy(&buf[..e.valid_up_to()]).into_owned()))
        }
        // Texto en otra codificación (p. ej. Latin-1) frente a datos binarios.
        Err(_) => {
            let odd = buf.iter().filter(|b| **b < 32 && !b"\t\n\r\x0c\x1b".contains(b)).count();
            Ok((odd * 50 < buf.len()).then(|| String::from_utf8_lossy(&buf).into_owned()))
        }
    }
}

pub fn is_text(path: &Path) -> bool {
    // Solo archivos normales: abrir una tubería dejaría el programa bloqueado.
    fs::metadata(path).is_ok_and(|m| m.is_file()) && matches!(read_text(path), Ok(Some(_)))
}

pub fn load(path: &Path, show_hidden: bool) -> Preview {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(_) if path.is_symlink() => return Preview::Note("Broken link".into()),
        Err(e) => return Preview::Note(e.to_string()),
    };
    if meta.is_dir() {
        let entries = match fs::read_dir(path) {
            Ok(e) => e,
            Err(e) => return Preview::Note(e.to_string()),
        };
        let mut items: Vec<_> = entries
            .flatten()
            .map(|e| {
                let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
                (clean(&e.file_name().to_string_lossy()), is_dir)
            })
            .filter(|(name, _)| show_hidden || !name.starts_with('.'))
            .take(MAX_ENTRIES)
            .collect();
        if items.is_empty() {
            return Preview::Note("Empty folder".into());
        }
        items.sort_by_cached_key(|(name, dir)| (!dir, name.to_lowercase()));
        return Preview::Dir(items);
    }
    if !meta.is_file() {
        return Preview::Note("Special file".into());
    }
    match read_text(path) {
        Ok(Some(s)) if s.is_empty() => Preview::Note("Empty file".into()),
        Ok(Some(s)) => Preview::Text(s.lines().map(|l| clean(&l.replace('\t', "    "))).collect()),
        Ok(None) => Preview::Note("Binary file".into()),
        Err(e) => Preview::Note(e.to_string()),
    }
}
