//! Búsqueda recursiva por nombre, en segundo plano y mientras se escribe.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::thread;
use std::time::Duration;

use ignore::{WalkBuilder, WalkState};

use crate::picker::Accept;
use crate::preview::clean;

/// Resultados que se conservan: siempre los mejores, no los primeros en llegar.
const MAX_HITS: usize = 5000;
const MAX_PER_TICK: usize = 100_000;
/// Sistemas virtuales: no contienen archivos del usuario y son enormes.
const SKIP: [&str; 4] = ["/proc", "/sys", "/dev", "/run/user"];

/// Menor es mejor: tipo de coincidencia y longitud de la ruta.
type Rank = (u8, usize);

pub struct Hit {
    pub path: PathBuf,
    /// Ruta relativa a la raíz de la búsqueda, lista para mostrar.
    pub label: String,
    pub is_dir: bool,
    rank: Rank,
}

pub struct Search {
    pub root: PathBuf,
    pub text: String,
    pub cursor: usize,
    pub hits: Vec<Hit>,
    pub selected: usize,
    pub offset: usize,
    pub total: usize,
    pub hidden: bool,
    accept: Accept,
    rx: Option<Receiver<Hit>>,
    stop: Arc<AtomicBool>,
}

struct Query {
    whole: String,
    words: Vec<String>,
}

impl Query {
    fn new(text: &str) -> Option<Self> {
        let whole = text.trim().to_lowercase();
        let words: Vec<_> = whole.split_whitespace().map(String::from).collect();
        (!words.is_empty()).then_some(Query { whole, words })
    }

    /// Deben aparecer todas las palabras; con «/» se compara la ruta entera.
    fn rank(&self, relative: &str) -> Option<Rank> {
        let path = relative.to_lowercase();
        let name = path.rsplit('/').next().unwrap_or(&path);
        let by_path = self.whole.contains('/');
        let hay = if by_path { path.as_str() } else { name };
        if !self.words.iter().all(|w| hay.contains(w.as_str())) {
            return None;
        }
        let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
        let tier = if name == self.whole || (by_path && path.ends_with(&self.whole)) {
            0
        } else if stem == self.whole {
            1
        } else if name.starts_with(&self.whole) {
            2
        } else {
            3
        };
        Some((tier, relative.len()))
    }
}

fn walk(
    root: &Path,
    hidden: bool,
    accept: &Accept,
    query: &Query,
    stop: &AtomicBool,
    tx: SyncSender<Hit>,
) {
    let walker = WalkBuilder::new(root)
        .standard_filters(false)
        .hidden(!hidden)
        .filter_entry(|e| e.depth() == 0 || !SKIP.iter().any(|s| e.path() == Path::new(s)))
        .build_parallel();
    walker.run(|| {
        let tx = tx.clone();
        Box::new(move |entry| {
            if stop.load(Ordering::Relaxed) {
                return WalkState::Quit;
            }
            // Lo que no se puede leer simplemente no aparece.
            let Ok(entry) = entry else { return WalkState::Continue };
            if entry.depth() == 0 {
                return WalkState::Continue;
            }
            let is_dir = entry.file_type().is_some_and(|t| t.is_dir());
            if !accept.allows(entry.file_name(), is_dir) {
                return WalkState::Continue;
            }
            let relative = entry.path().strip_prefix(root).unwrap_or(entry.path());
            let relative = relative.to_string_lossy();
            if let Some(rank) = query.rank(&relative) {
                let hit = Hit {
                    label: clean(&relative),
                    is_dir,
                    rank,
                    path: entry.path().to_path_buf(),
                };
                if tx.send(hit).is_err() {
                    return WalkState::Quit;
                }
            }
            WalkState::Continue
        })
    });
}

impl Search {
    pub fn new(root: PathBuf, hidden: bool, accept: Accept) -> Self {
        Search {
            root,
            text: String::new(),
            cursor: 0,
            hits: Vec::new(),
            selected: 0,
            offset: 0,
            total: 0,
            hidden,
            accept,
            rx: None,
            stop: Arc::default(),
        }
    }

    pub fn running(&self) -> bool {
        self.rx.is_some()
    }

    pub fn current(&self) -> Option<&Hit> {
        self.hits.get(self.selected)
    }

    /// Descarta la búsqueda anterior y empieza otra con el texto actual.
    pub fn restart(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.rx = None;
        self.hits.clear();
        (self.selected, self.offset, self.total) = (0, 0, 0);
        let Some(query) = Query::new(&self.text) else { return };
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = sync_channel(MAX_PER_TICK);
        self.stop = stop.clone();
        self.rx = Some(rx);
        let (root, hidden, accept) = (self.root.clone(), self.hidden, self.accept.clone());
        thread::spawn(move || {
            // Pausa breve para no recorrer el disco con cada letra.
            thread::sleep(Duration::from_millis(80));
            if !stop.load(Ordering::Relaxed) {
                walk(&root, hidden, &accept, &query, &stop, tx);
            }
        });
    }

    /// Incorpora los resultados recibidos hasta ahora.
    pub fn collect(&mut self) {
        let Some(rx) = &self.rx else { return };
        let worst = (self.hits.len() >= MAX_HITS).then(|| self.hits[MAX_HITS - 1].rank);
        let before = self.hits.len();
        // Si el usuario ya eligió uno, el cursor lo sigue aunque lleguen mejores.
        let chosen = (self.selected > 0).then(|| self.hits[self.selected].path.clone());
        let mut done = false;
        for _ in 0..MAX_PER_TICK {
            match rx.try_recv() {
                Ok(hit) => {
                    self.total += 1;
                    if worst.is_none_or(|w| hit.rank < w) {
                        self.hits.push(hit);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    done = true;
                    break;
                }
            }
        }
        if done {
            self.rx = None;
        }
        if self.hits.len() == before {
            return;
        }
        self.hits.sort_by(|a, b| a.rank.cmp(&b.rank).then_with(|| a.path.cmp(&b.path)));
        self.hits.truncate(MAX_HITS);
        if let Some(path) = chosen {
            self.selected = self.hits.iter().position(|h| h.path == path).unwrap_or(0);
        }
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_matches() {
        let q = |s| Query::new(s).unwrap();
        assert!(Query::new("  ").is_none());
        assert_eq!(q("NOTA.txt").rank("a/nota.txt").unwrap().0, 0);
        assert_eq!(q("nota").rank("a/nota.txt").unwrap().0, 1);
        assert_eq!(q("nota").rank("a/notas.txt").unwrap().0, 2);
        assert_eq!(q("txt mi").rank("a/mi nota.txt").unwrap().0, 3);
        // La carpeta solo cuenta si se escribe «/».
        assert!(q("docs").rank("docs/a.txt").is_none());
        assert_eq!(q("docs/a").rank("x/docs/a.txt").unwrap().0, 3);
    }

    #[test]
    fn keeps_the_best_hits() {
        let mut s = Search::new("/".into(), false, Accept::All);
        let (tx, rx) = sync_channel(MAX_PER_TICK);
        s.rx = Some(rx);
        for i in 0..MAX_HITS + 10 {
            // El mejor llega el último.
            let rank = (3, MAX_HITS + 10 - i);
            tx.send(Hit { path: i.to_string().into(), label: String::new(), is_dir: false, rank })
                .unwrap();
        }
        drop(tx);
        s.collect();
        assert_eq!((s.hits.len(), s.total, s.hits[0].rank.1), (MAX_HITS, MAX_HITS + 10, 1));
        assert!(!s.running());
    }
}
