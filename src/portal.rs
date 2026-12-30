//! Servicio de D-Bus que xdg-desktop-portal usa cuando una app pide archivos.

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use zbus::object_server::ObjectServer;
use zbus::{ObjectPath, OwnedVariant, Variant, connection, interface};

use crate::fsops;
use crate::picker::{Filter, Kind, MimeTypes, Request};
use crate::window::{self, Cancel};

const NAME: &str = "org.freedesktop.impl.portal.desktop.fe";
const PATH: &str = "/org/freedesktop/portal/desktop";

type Options = HashMap<String, OwnedVariant>;
type Results = HashMap<&'static str, Variant<'static>>;
/// Nombre y reglas: 0 es un patrón, 1 un tipo MIME.
type RawFilter = (String, Vec<(u32, String)>);
type Choice = (String, String, Vec<(String, String)>, String);

const CANCELLED: u32 = 1;
const FAILED: u32 = 2;

/// Objeto con el que el portal puede cerrar la ventana.
struct Handle(Cancel);

#[interface(name = "org.freedesktop.impl.portal.Request")]
impl Handle {
    fn close(&self) {
        self.0.cancel();
    }
}

struct FileChooser;

fn get<T: TryFrom<OwnedVariant>>(options: &Options, key: &str) -> Option<T> {
    options.get(key)?.try_clone().ok()?.try_into().ok()
}

/// Las rutas llegan como bytes acabados en NUL.
fn bytes(mut raw: Vec<u8>) -> Option<OsString> {
    if let Some(end) = raw.iter().position(|b| *b == 0) {
        raw.truncate(end);
    }
    (!raw.is_empty()).then(|| OsString::from_vec(raw))
}

fn uri(path: &Path) -> String {
    let mut out = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn filters(options: &Options) -> (Vec<RawFilter>, usize) {
    let mut list: Vec<RawFilter> = get(options, "filters").unwrap_or_default();
    let current: Option<RawFilter> = get(options, "current_filter");
    let index = match current {
        Some(c) => list.iter().position(|f| *f == c).unwrap_or_else(|| {
            list.push(c);
            list.len() - 1
        }),
        None => 0,
    };
    (list, index)
}

fn to_globs((name, rules): &RawFilter, types: &MimeTypes) -> Filter {
    let globs = rules.iter().flat_map(|(kind, rule)| match kind {
        0 => vec![rule.clone()],
        _ => types.globs(rule),
    });
    Filter { name: name.clone(), globs: globs.collect() }
}

/// Opciones extra de la app: `fe` no las muestra y devuelve su valor inicial.
fn default_choices(options: &Options) -> Vec<(String, String)> {
    let choices: Vec<Choice> = get(options, "choices").unwrap_or_default();
    choices
        .into_iter()
        .map(|(id, _, values, initial)| {
            let value = match (initial.is_empty(), values.first()) {
                (false, _) => initial,
                (true, Some((first, _))) => first.clone(),
                (true, None) => "false".into(),
            };
            (id, value)
        })
        .collect()
}

async fn choose(
    server: &ObjectServer,
    handle: ObjectPath<'_>,
    title: String,
    options: Options,
    mut request: Request,
    files: Vec<Vec<u8>>,
) -> (u32, Results) {
    let (raw, current) = filters(&options);
    if !raw.is_empty() {
        let types = MimeTypes::load();
        request.filters = raw.iter().map(|f| to_globs(f, &types)).collect();
    }
    request.filter = current;
    request.title = title;
    if request.dir.is_none() {
        request.dir = get(&options, "current_folder").and_then(bytes).map(PathBuf::from);
    }

    let many = request.kind == Kind::SaveMany;
    let cancel = Cancel::default();
    let _ = server.at(&handle, Handle(cancel.clone())).await;
    // La espera va en otro hilo para poder atender más peticiones.
    let answer = blocking::unblock(move || window::open(&request, &cancel)).await;
    let _ = server.remove::<Handle, _>(&handle).await;

    let reply = match answer {
        Ok(Some(reply)) => reply,
        Ok(None) => return (CANCELLED, Results::new()),
        Err(e) => {
            eprintln!("fe: {e}");
            return (FAILED, Results::new());
        }
    };
    let uris: Vec<String> = match reply.paths.first() {
        Some(dir) if many => save_uris(dir, files),
        _ => reply.paths.iter().map(|p| uri(p)).collect(),
    };
    let mut results = Results::from([
        ("uris", Variant::from(uris)),
        ("choices", Variant::from(default_choices(&options))),
        ("writable", Variant::from(true)),
    ]);
    if let Some(filter) = raw.get(reply.filter) {
        results.insert("current_filter", Variant::from(filter.clone()));
    }
    (0, results)
}

#[interface(name = "org.freedesktop.impl.portal.FileChooser")]
impl FileChooser {
    async fn open_file(
        &self,
        #[zbus(object_server)] server: &ObjectServer,
        handle: ObjectPath<'_>,
        _app_id: String,
        _parent_window: String,
        title: String,
        options: Options,
    ) -> (u32, Results) {
        let folder = get(&options, "directory").unwrap_or(false);
        let request = Request {
            kind: if folder { Kind::Folder } else { Kind::File },
            multiple: get(&options, "multiple").unwrap_or(false),
            ..Request::default()
        };
        choose(server, handle, title, options, request, Vec::new()).await
    }

    async fn save_file(
        &self,
        #[zbus(object_server)] server: &ObjectServer,
        handle: ObjectPath<'_>,
        _app_id: String,
        _parent_window: String,
        title: String,
        options: Options,
    ) -> (u32, Results) {
        let file = get(&options, "current_file").and_then(bytes).map(PathBuf::from);
        let name: Option<String> = get(&options, "current_name");
        let from_file = file.as_ref().and_then(|f| f.file_name()).map(OsString::from);
        let request = Request {
            kind: Kind::Save,
            name: name.filter(|n| !n.is_empty()).map(OsString::from).or(from_file),
            dir: file.as_ref().and_then(|f| f.parent()).map(PathBuf::from),
            ..Request::default()
        };
        choose(server, handle, title, options, request, Vec::new()).await
    }

    async fn save_files(
        &self,
        #[zbus(object_server)] server: &ObjectServer,
        handle: ObjectPath<'_>,
        _app_id: String,
        _parent_window: String,
        title: String,
        options: Options,
    ) -> (u32, Results) {
        let files: Vec<Vec<u8>> = get(&options, "files").unwrap_or_default();
        let request = Request { kind: Kind::SaveMany, ..Request::default() };
        choose(server, handle, title, options, request, files).await
    }
}

/// Un destino por archivo, en el mismo orden y sin pisar nada.
fn save_uris(dir: &Path, files: Vec<Vec<u8>>) -> Vec<String> {
    let mut used: Vec<PathBuf> = Vec::new();
    for name in files {
        // Solo el nombre: una app no debe poder salirse de la carpeta elegida.
        let name = bytes(name).and_then(|n| Path::new(&n).file_name().map(OsString::from));
        let path = fsops::free_path(dir, &name.unwrap_or_else(|| "file".into()), false, &used);
        used.push(path);
    }
    used.iter().map(|p| uri(p)).collect()
}

pub fn serve() -> zbus::Result<()> {
    zbus::block_on(async {
        let connection = connection::Builder::session()
            .serve_at(PATH, FileChooser)
            .name(NAME)
            .build()
            .await?;
        // Al cerrarse la sesión no queda nadie a quien atender.
        connection.closed().await;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_uris() {
        let path = PathBuf::from(OsString::from_vec(b"/a b/\xc3\xb1#%\xff.txt".to_vec()));
        assert_eq!(uri(&path), "file:///a%20b/%C3%B1%23%25%FF.txt");
    }

    #[test]
    fn saved_names_stay_in_the_folder() {
        let dir = Path::new("/no-existe");
        let uris = save_uris(dir, vec![b"a.txt\0".to_vec(), b"a.txt\0".to_vec(), b"../x\0".to_vec()]);
        assert_eq!(
            uris,
            ["file:///no-existe/a.txt", "file:///no-existe/a%20%281%29.txt", "file:///no-existe/x"]
        );
    }
}
