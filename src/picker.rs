//! Modo selector: qué pide la aplicación y qué se le responde.

use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Kind {
    /// Explorador normal en ventana propia: no hay nada que elegir.
    #[default]
    Browse,
    File,
    Folder,
    /// Elegir carpeta y nombre para guardar un archivo.
    Save,
    /// Elegir la carpeta donde la aplicación guardará varios archivos.
    SaveMany,
}

const KINDS: [Kind; 5] = [Kind::Browse, Kind::File, Kind::Folder, Kind::Save, Kind::SaveMany];

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Filter {
    pub name: String,
    pub globs: Vec<String>,
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Request {
    pub kind: Kind,
    pub multiple: bool,
    pub title: String,
    pub dir: Option<PathBuf>,
    /// Nombre propuesto al guardar.
    pub name: Option<OsString>,
    pub filters: Vec<Filter>,
    /// Filtro inicial; `filters.len()` significa «todos los archivos».
    pub filter: usize,
}

#[derive(PartialEq, Debug)]
pub struct Reply {
    pub paths: Vec<PathBuf>,
    pub filter: usize,
}

// Los mensajes son campos separados por NUL, que no puede aparecer en rutas ni
// en textos de D-Bus, precedidos por su longitud total.

fn send(out: &mut impl Write, fields: &[Vec<u8>]) -> io::Result<()> {
    let mut body = Vec::new();
    for field in fields {
        body.extend(field.iter().filter(|b| **b != 0));
        body.push(0);
    }
    out.write_all(&(body.len() as u32).to_be_bytes())?;
    out.write_all(&body)?;
    out.flush()
}

fn receive(input: &mut impl Read) -> io::Result<std::vec::IntoIter<Vec<u8>>> {
    let mut len = [0; 4];
    input.read_exact(&mut len)?;
    let mut body = Vec::new();
    input.take(u32::from_be_bytes(len).into()).read_to_end(&mut body)?;
    if body.len() != u32::from_be_bytes(len) as usize || body.pop() != Some(0) {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(body.split(|b| *b == 0).map(<[u8]>::to_vec).collect::<Vec<_>>().into_iter())
}

fn text(field: Option<Vec<u8>>) -> String {
    String::from_utf8_lossy(&field.unwrap_or_default()).into_owned()
}

fn number(field: Option<Vec<u8>>) -> usize {
    text(field).parse().unwrap_or(0)
}

fn optional(field: Option<Vec<u8>>) -> Option<OsString> {
    field.filter(|f| !f.is_empty()).map(OsString::from_vec)
}

impl Request {
    pub fn send(&self, out: &mut impl Write) -> io::Result<()> {
        let kind = KINDS.iter().position(|k| *k == self.kind).unwrap_or(0);
        let mut fields = vec![
            kind.to_string().into_bytes(),
            (self.multiple as u8).to_string().into_bytes(),
            self.title.clone().into_bytes(),
            self.dir.as_ref().map_or(vec![], |d| d.as_os_str().as_bytes().to_vec()),
            self.name.as_ref().map_or(vec![], |n| n.as_bytes().to_vec()),
            self.filter.to_string().into_bytes(),
        ];
        for filter in &self.filters {
            fields.push(filter.name.clone().into_bytes());
            fields.push(filter.globs.len().to_string().into_bytes());
            fields.extend(filter.globs.iter().map(|g| g.clone().into_bytes()));
        }
        send(out, &fields)
    }

    pub fn receive(input: &mut impl Read) -> io::Result<Self> {
        let mut f = receive(input)?;
        let mut request = Request {
            kind: KINDS.get(number(f.next())).copied().unwrap_or_default(),
            multiple: number(f.next()) == 1,
            title: text(f.next()),
            dir: optional(f.next()).map(PathBuf::from),
            name: optional(f.next()),
            filter: number(f.next()),
            filters: Vec::new(),
        };
        while let Some(name) = f.next() {
            let count = number(f.next());
            let globs = f.by_ref().take(count).map(|g| text(Some(g))).collect();
            request.filters.push(Filter { name: text(Some(name)), globs });
        }
        Ok(request)
    }
}

impl Reply {
    pub fn send(&self, out: &mut impl Write) -> io::Result<()> {
        let mut fields = vec![self.filter.to_string().into_bytes()];
        fields.extend(self.paths.iter().map(|p| p.as_os_str().as_bytes().to_vec()));
        send(out, &fields)
    }

    pub fn receive(input: &mut impl Read) -> io::Result<Self> {
        let mut f = receive(input)?;
        let filter = number(f.next());
        Ok(Reply { filter, paths: f.map(|p| OsString::from_vec(p).into()).collect() })
    }
}

/// Qué archivos se muestran. Las carpetas se ven siempre, para poder navegar.
#[derive(Clone, Default)]
pub enum Accept {
    #[default]
    All,
    Folders,
    Globs(GlobSet),
}

impl Accept {
    pub fn allows(&self, name: &OsStr, is_dir: bool) -> bool {
        is_dir
            || match self {
                Accept::All => true,
                Accept::Folders => false,
                Accept::Globs(set) => set.is_match(Path::new(name)),
            }
    }
}

/// Selector en marcha dentro del explorador.
pub struct Picker {
    pub request: Request,
    pub filter: usize,
}

impl Picker {
    pub fn new(request: Request) -> Self {
        let filter = request.filter.min(request.filters.len());
        Picker { request, filter }
    }

    pub fn accept(&self) -> Accept {
        if matches!(self.request.kind, Kind::Folder | Kind::SaveMany) {
            return Accept::Folders;
        }
        let Some(filter) = self.request.filters.get(self.filter) else { return Accept::All };
        let mut set = GlobSetBuilder::new();
        for glob in &filter.globs {
            // Un patrón que no entendemos se ignora.
            if let Ok(glob) = GlobBuilder::new(glob).case_insensitive(true).build() {
                set.add(glob);
            }
        }
        match set.build() {
            Ok(set) if !set.is_empty() => Accept::Globs(set),
            _ => Accept::All,
        }
    }

    /// Pasa al siguiente filtro; tras el último, a todos los archivos.
    pub fn next_filter(&mut self) {
        self.filter = (self.filter + 1) % (self.request.filters.len() + 1);
    }

    pub fn filter_name(&self) -> &str {
        self.request.filters.get(self.filter).map_or("all files", |f| &f.name)
    }
}

/// Traduce tipos MIME a patrones con la base de datos del sistema.
pub struct MimeTypes {
    globs: String,
    subclasses: String,
}

impl MimeTypes {
    pub fn load() -> Self {
        let read = |name| {
            std::fs::read_to_string(Path::new("/usr/share/mime").join(name)).unwrap_or_default()
        };
        MimeTypes { globs: read("globs2"), subclasses: read("subclasses") }
    }

    pub fn globs(&self, mime: &str) -> Vec<String> {
        if matches!(mime, "*" | "*/*" | "application/octet-stream") {
            return vec!["*".into()];
        }
        let mut wanted = vec![mime.to_string()];
        // Un texto en Markdown, por ejemplo, también es text/plain.
        let mut i = 0;
        while i < wanted.len() {
            for line in self.subclasses.lines() {
                if let Some((child, parent)) = line.split_once(' ')
                    && parent == wanted[i]
                    && !wanted.iter().any(|w| w == child)
                {
                    wanted.push(child.to_string());
                }
            }
            i += 1;
        }
        let family = mime.strip_suffix('*').filter(|f| f.ends_with('/'));
        self.globs
            .lines()
            .filter_map(|line| {
                let mut parts = line.splitn(4, ':').skip(1);
                let (kind, glob) = (parts.next()?, parts.next()?);
                let hit = wanted.iter().any(|w| w == kind)
                    || family.is_some_and(|f| kind.starts_with(f));
                hit.then(|| glob.to_string())
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip() {
        let request = Request {
            kind: Kind::Save,
            multiple: true,
            title: "Guardar ñ".into(),
            dir: Some(OsString::from_vec(b"/raro\xff\n".to_vec()).into()),
            name: Some("a.txt".into()),
            filters: vec![
                Filter { name: "Img".into(), globs: vec!["*.png".into(), "*.jpg".into()] },
                Filter { name: String::new(), globs: vec![] },
            ],
            filter: 1,
        };
        let mut wire = Vec::new();
        request.send(&mut wire).unwrap();
        assert_eq!(Request::receive(&mut wire.as_slice()).unwrap(), request);
        assert!(Request::receive(&mut &wire[..wire.len() - 1]).is_err());

        let reply = Reply { paths: vec!["/a b".into(), "/c".into()], filter: 2 };
        let mut wire = Vec::new();
        reply.send(&mut wire).unwrap();
        assert_eq!(Reply::receive(&mut wire.as_slice()).unwrap(), reply);
    }

    #[test]
    fn filters_files_but_not_folders() {
        let mut p = Picker::new(Request {
            filters: vec![Filter { name: "Img".into(), globs: vec!["*.png".into()] }],
            ..Request::default()
        });
        let accept = p.accept();
        assert!(accept.allows("A.PNG".as_ref(), false) && accept.allows("dir".as_ref(), true));
        assert!(!accept.allows("a.txt".as_ref(), false));
        p.next_filter();
        assert!(p.accept().allows("a.txt".as_ref(), false));
    }

    #[test]
    fn resolves_mime_types() {
        let types = MimeTypes {
            globs: "50:image/png:*.png\n50:image/jpeg:*.jpg\n50:text/markdown:*.md\n50:text/plain:*.txt\n".into(),
            subclasses: "text/markdown text/plain\n".into(),
        };
        assert_eq!(types.globs("image/*"), ["*.png", "*.jpg"]);
        assert_eq!(types.globs("text/plain"), ["*.md", "*.txt"]);
        assert!(types.globs("x/nada").is_empty());
    }
}
