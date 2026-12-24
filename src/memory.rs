//! Mediciones guardadas por par de archivos, en la carpeta de datos local del usuario.
use crate::lang::{self, Lang, Say, say};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender},
    thread::{self, JoinHandle},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const LIMIT: usize = 200;

/// Un archivo es el mismo si no cambiaron ruta, tamaño ni fecha de modificación.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Ident {
    path: String,
    size: u64,
    modified_ms: u64,
}
impl Ident {
    pub fn of(path: &Path) -> Option<Self> {
        let m = fs::metadata(path).ok()?;
        let path = std::path::absolute(path).ok()?;
        let path = path.to_string_lossy();
        Some(Self {
            // Windows no distingue mayúsculas en las rutas.
            path: if cfg!(windows) {
                path.to_lowercase()
            } else {
                path.into()
            },
            size: m.len(),
            modified_ms: millis(m.modified().ok()?),
        })
    }
}
fn millis(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}
pub type Point = (f64, f64, Option<f64>);
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Entry {
    pub files: [Ident; 2],
    pub tracks: [usize; 2],
    pub subs: [Option<usize>; 2],
    pub offset: f64,
    pub points: Vec<Point>,
    pub cuts: Option<Say>,
    #[serde(default)]
    pub film: Option<Film>,
}
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Fixed,
    Speed,
    Cuts,
    Unclear,
    /// No llegó a medir: los puntos son los de antes. No se guarda.
    Failed,
}
/// Veredicto de «Medir toda la película» sobre los puntos guardados.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Film {
    pub kind: Kind,
    pub sure: bool,
    /// El que se aplicó, si es fijo.
    pub offset: Option<f64>,
    pub text: Say,
}
/// Los dos idiomas, para que lo recuperado siga al activo. Un texto solo vale para ambos:
/// así se guardaba cuando no había inglés.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Texts {
    One(String),
    Both([String; 2]),
}
impl Serialize for Say {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let [es, en] = Lang::ALL.map(|l| lang::with(l, || self.to_string()));
        if es == en {
            Texts::One(es)
        } else {
            Texts::Both([es, en])
        }
        .serialize(s)
    }
}
impl<'de> Deserialize<'de> for Say {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match Texts::deserialize(d)? {
            Texts::One(s) => Say::of(|| s.clone()),
            Texts::Both([es, en]) => say!("{es}", "{en}"),
        })
    }
}
impl Entry {
    fn valid(&self) -> bool {
        self.offset.is_finite()
            && self
                .points
                .iter()
                .all(|p| p.0.is_finite() && p.1.is_finite())
    }
}

// Más reciente primero. Una entrada ilegible se descarta sin perder las demás.
fn load(file: &Path) -> Result<Vec<Entry>> {
    let mut tries = 0;
    let bytes = loop {
        match fs::read(file) {
            Ok(b) => break b,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(vec![]),
            // No poder leer no es estar vacío: escribir encima borraría lo guardado.
            Err(e) if tries == 5 => return Err(e.into()),
            Err(_) => tries += 1,
        }
        thread::sleep(Duration::from_millis(30));
    };
    let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
        // Apartar el archivo dañado: la próxima escritura empieza uno limpio.
        fs::rename(file, file.with_extension("dañado.json"))?;
        return Ok(vec![]);
    };
    Ok(v["pares"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| Entry::deserialize(x).ok())
        .filter(Entry::valid)
        .collect())
}
// Turno entre ventanas del programa: leer, cambiar y escribir sin perder lo de la otra.
fn edit(file: &Path, change: impl FnOnce(&mut Vec<Entry>)) -> Result<()> {
    fs::create_dir_all(
        file.parent()
            .with_context(|| say!("Sin carpeta", "No folder"))?,
    )?;
    let turn = fs::File::create(file.with_extension("lock"))?;
    let mut tries = 0;
    while turn.try_lock().is_err() {
        ensure!(
            tries < 100,
            say!("Otra ventana está guardando", "Another window is saving")
        );
        tries += 1;
        thread::sleep(Duration::from_millis(20));
    }
    let mut list = load(file)?;
    change(&mut list);
    store(file, &list)
}
// Escribir aparte y renombrar: nunca queda un archivo a medias.
fn store(file: &Path, list: &[Entry]) -> Result<()> {
    let dir = file
        .parent()
        .with_context(|| say!("Sin carpeta", "No folder"))?;
    let temp = dir.join("mediciones.tmp");
    let result = (|| -> Result<()> {
        let mut f = fs::File::create(&temp)?;
        serde_json::to_writer(&mut f, &serde_json::json!({"version": 1, "pares": list}))?;
        f.flush()?;
        f.sync_all()?;
        drop(f);
        // Un antivirus o un indexador puede tenerlo abierto un instante.
        for _ in 0..5 {
            if fs::rename(&temp, file).is_ok() {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(30));
        }
        Ok(fs::rename(&temp, file)?)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

enum Job {
    Find([Ident; 2], Sender<Option<Entry>>),
    Put(Entry),
    Forget([Ident; 2]),
}
/// Lee y escribe en su propio hilo y en orden: la ventana nunca espera al disco.
pub struct Store {
    tx: Option<Sender<Job>>,
    worker: Option<JoinHandle<()>>,
}
impl Store {
    pub fn open() -> Option<Self> {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share")))?;
        Some(Self::at(base.join("mkv-offset").join("mediciones.json")))
    }
    pub fn at(file: PathBuf) -> Self {
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            for job in rx {
                // Sin permiso de escritura el programa sigue midiendo, solo que no recuerda.
                let _ = match job {
                    Job::Find(key, reply) => {
                        let list = load(&file).unwrap_or_default();
                        let _ = reply.send(list.into_iter().find(|e| e.files == key));
                        continue;
                    }
                    Job::Put(e) => edit(&file, |list| {
                        list.retain(|x| x.files != e.files);
                        list.insert(0, e);
                        list.truncate(LIMIT);
                    }),
                    Job::Forget(key) => edit(&file, |list| list.retain(|x| x.files != key)),
                };
            }
        });
        Self {
            tx: Some(tx),
            worker: Some(worker),
        }
    }
    fn send(&self, job: Job) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(job);
        }
    }
    pub fn find(&self, files: [Ident; 2]) -> Receiver<Option<Entry>> {
        let (tx, rx) = mpsc::channel();
        self.send(Job::Find(files, tx));
        rx
    }
    pub fn put(&self, e: Entry) {
        self.send(Job::Put(e));
    }
    pub fn forget(&self, files: [Ident; 2]) {
        self.send(Job::Forget(files));
    }
}
impl Drop for Store {
    // Al cerrar se espera a que termine lo pendiente.
    fn drop(&mut self) {
        self.tx = None;
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    pub struct Dir(pub PathBuf);
    impl Dir {
        pub fn new(name: &str) -> Self {
            let d = std::env::temp_dir().join(format!("mkv-offset-{}-{name}", std::process::id()));
            fs::create_dir_all(&d).unwrap();
            Self(d)
        }
        pub fn file(&self) -> PathBuf {
            self.0.join("datos").join("mediciones.json")
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn entry(n: u64) -> Entry {
        let id = |k| Ident {
            path: format!("{k}{n}.mkv"),
            size: n,
            modified_ms: 5,
        };
        Entry {
            files: [id("a"), id("b")],
            tracks: [1, 0],
            subs: [None, Some(2)],
            offset: 2500.125,
            points: vec![(30., 2500., Some(0.9)), (900.5, 2501., None)],
            cuts: Some(say!("El offset cambia", "The offset changes")),
            film: Some(Film {
                kind: Kind::Fixed,
                sure: false,
                offset: Some(2500.125),
                text: say!("Parece offset fijo", "Looks like a fixed offset"),
            }),
        }
    }
    fn find(s: &Store, e: &Entry) -> Option<Entry> {
        s.find(e.files.clone()).recv().unwrap()
    }
    #[test]
    fn round_trip_limit_and_damage() {
        let dir = Dir::new("memoria");
        let file = dir.file();
        {
            let s = Store::at(file.clone());
            assert_eq!(find(&s, &entry(1)), None);
            for n in 0..LIMIT as u64 + 5 {
                s.put(entry(n));
            }
            // Volver a guardar un par lo renueva, no lo duplica.
            s.put(Entry {
                offset: -1.,
                ..entry(5)
            });
        }
        let list = load(&file).unwrap();
        assert_eq!(list.len(), LIMIT);
        assert_eq!((list[0].offset, &list[0].files), (-1., &entry(5).files));
        let s = Store::at(file.clone());
        assert_eq!(find(&s, &entry(204)), Some(entry(204)));
        assert_eq!(find(&s, &entry(3)), None);
        let mut other = entry(204);
        other.files[1].modified_ms += 1;
        assert_eq!(find(&s, &other), None);
        s.forget(entry(204).files);
        assert_eq!(find(&s, &entry(204)), None);
        // Una entrada rara se salta. Las demás se conservan, también las de versiones sin `film`.
        let mut good = serde_json::to_value(entry(7)).unwrap();
        good.as_object_mut().unwrap().remove("film");
        let v = serde_json::json!({"pares":[{"files":3},good,{"offset":null}]});
        fs::write(&file, v.to_string()).unwrap();
        let old = Entry {
            film: None,
            ..entry(7)
        };
        assert_eq!(find(&s, &entry(7)), Some(old));
        // Un archivo cortado a la mitad se aparta y se empieza de nuevo.
        fs::write(&file, &v.to_string()[..40]).unwrap();
        assert_eq!(find(&s, &entry(7)), None);
        s.put(entry(8));
        assert_eq!(find(&s, &entry(8)), Some(entry(8)));
        drop(s);
        let mut names: Vec<_> = fs::read_dir(file.parent().unwrap())
            .unwrap()
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "mediciones.dañado.json",
                "mediciones.json",
                "mediciones.lock"
            ]
        );
    }
    #[test]
    fn texts_follow_the_language() {
        let v = serde_json::to_value(entry(1)).unwrap();
        let e = Entry::deserialize(&v).unwrap();
        assert_eq!(e, entry(1));
        let film = e.film.unwrap();
        assert_eq!(&*film.text, "Parece offset fijo");
        lang::with(Lang::En, || {
            assert_eq!(&*film.text, "Looks like a fixed offset")
        });
        // Lo guardado antes de haber inglés: un solo texto.
        let old = Say::deserialize(serde_json::json!("El offset cambia")).unwrap();
        lang::with(Lang::En, || assert_eq!(&*old, "El offset cambia"));
        assert_eq!(serde_json::json!(old), "El offset cambia");
    }
    #[test]
    fn unreadable_is_kept_and_windows_take_turns() {
        let dir = Dir::new("turnos");
        let file = dir.file();
        // Una carpeta con ese nombre no se puede leer como archivo, pero existe.
        fs::create_dir_all(&file).unwrap();
        assert!(load(&file).is_err() && edit(&file, |l| l.push(entry(1))).is_err());
        assert!(file.is_dir());
        fs::remove_dir(&file).unwrap();
        // Dos ventanas guardando a la vez no se pisan.
        thread::scope(|s| {
            for k in 0..2 {
                let file = &file;
                s.spawn(move || {
                    for n in 0..20 {
                        edit(file, |l| l.push(entry(100 * k + n))).unwrap();
                    }
                });
            }
        });
        assert_eq!(load(&file).unwrap().len(), 40);
    }
    #[test]
    fn identity() {
        let dir = Dir::new("identidad");
        let path = dir.0.join("Uno.mkv");
        assert_eq!(Ident::of(&path), None);
        fs::write(&path, b"abc").unwrap();
        let first = Ident::of(&path).unwrap();
        assert_eq!(Ident::of(&path).unwrap(), first);
        #[cfg(windows)]
        assert_eq!(Ident::of(&dir.0.join("UNO.MKV")).unwrap(), first);
        fs::write(&path, b"abcd").unwrap();
        assert_ne!(Ident::of(&path).unwrap(), first);
    }
}
