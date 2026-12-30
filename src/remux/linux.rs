//! Lo de crear el MKV que depende de Linux. `windows.rs` tiene las mismas funciones.
use crate::lang::{self, say};
use anyhow::{Context, Result, ensure};
use signal_hook::{
    consts::{SIGHUP, SIGINT, SIGTERM},
    iterator::Signals,
    low_level::emulate_default_handler,
};
use std::{
    env,
    ffi::{CStr, CString},
    fs::{self, File, OpenOptions},
    io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{self, Child, Command, Stdio},
    thread,
};

/// Dispositivo e inodo.
pub type Id = (u64, u64);

/// Dónde buscar mkvmerge después de la carpeta del programa.
pub fn folders() -> Vec<PathBuf> {
    let path = env::var_os("PATH").unwrap_or_default();
    env::split_paths(&path)
        .filter(|p| p.is_absolute())
        .collect()
}
/// mkvmerge en el idioma del programa.
pub fn mkvmerge(tool: &Path) -> Command {
    let mut c = plain(tool);
    // Los códigos cambian entre versiones (es, es_ES) y uno que no esté en su lista es un error:
    // sin el nuestro, se queda con el que elija él.
    let list = plain(tool)
        .args(["--ui-language", "list"])
        .stdin(Stdio::null())
        .output();
    if let Ok(list) = list
        && let Some(code) = translation(&String::from_utf8_lossy(&list.stdout))
    {
        c.args(["--ui-language", code]);
    }
    c
}
fn translation(list: &str) -> Option<&str> {
    list.lines()
        .filter_map(|l| l.split_whitespace().next())
        .find(|code| code.split('_').next() == Some(lang::current().code()))
}
fn plain(tool: &Path) -> Command {
    let mut c = Command::new(tool);
    // Con LANG=C o sin definir, mkvmerge corta los nombres en la primera tilde.
    if !utf8() {
        c.env("LC_ALL", "C.UTF-8");
    }
    c
}
/// Si la configuración regional del usuario existe y es UTF-8.
fn utf8() -> bool {
    unsafe {
        let locale = libc::newlocale(libc::LC_CTYPE_MASK, c"".as_ptr(), std::ptr::null_mut());
        if locale.is_null() {
            return false;
        }
        let charset = CStr::from_ptr(libc::nl_langinfo_l(libc::CODESET, locale));
        let yes = charset == c"UTF-8";
        libc::freelocale(locale);
        yes
    }
}

/// Lo que mide un nombre para el límite de 255.
pub fn length(name: &str) -> usize {
    name.len()
}
pub fn check_name(path: &str) -> Result<()> {
    let name = path.rsplit('/').next().unwrap_or_default();
    ensure!(
        !matches!(name, "" | "." | "..") && !name.chars().any(char::is_control),
        say!("Nombre de archivo inválido", "Invalid file name")
    );
    Ok(())
}

fn id(m: fs::Metadata) -> Id {
    (m.dev(), m.ino())
}
pub fn identity(f: &File) -> io::Result<Id> {
    f.metadata().map(id)
}
/// El archivo que tiene ese nombre, sin seguir enlaces.
pub fn identity_at(path: &Path) -> io::Result<Id> {
    fs::symlink_metadata(path).map(id)
}
fn c_path(path: &Path) -> io::Result<CString> {
    Ok(CString::new(path.as_os_str().as_bytes())?)
}
pub fn free(dir: &Path) -> Option<u64> {
    let dir = c_path(dir).ok()?;
    let mut s = unsafe { std::mem::zeroed::<libc::statvfs64>() };
    // Algunos sistemas de archivos virtuales dicen medir 0: no se sabe cuánto queda.
    (unsafe { libc::statvfs64(dir.as_ptr(), &mut s) } == 0 && s.f_blocks > 0)
        .then(|| s.f_bavail.saturating_mul(s.f_frsize))
}

/// Con los permisos normales: los que deje umask.
pub fn create(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}
/// Sigue abierto hasta el final: así ningún archivo nuevo puede recibir su mismo inodo.
pub fn hold(_: &mut Option<File>, _: &Path) -> io::Result<()> {
    Ok(())
}
pub fn release(_: &mut Option<File>) {}
/// Da su nombre definitivo al temporal sin reemplazar nada: `AlreadyExists` si está ocupado.
/// Devuelve si el temporal sigue también con el nombre anterior.
pub fn publish(temp: &Path, to: &Path) -> io::Result<bool> {
    match rename(temp, to) {
        Ok(()) => Ok(false),
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(libc::EINVAL | libc::ENOSYS | libc::ENOTSUP)
            ) =>
        {
            link(temp, to).map_err(|e2| unable(e, e2))
        }
        Err(e) => Err(e),
    }
}
fn rename(temp: &Path, to: &Path) -> io::Result<()> {
    let (temp, to) = (c_path(temp)?, c_path(to)?);
    // Por número: la función de la biblioteca de C falta en algunas versiones.
    let done = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            temp.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if done == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
/// Para los sistemas de archivos sin RENAME_NOREPLACE. Tampoco reemplaza.
fn link(temp: &Path, to: &Path) -> io::Result<bool> {
    fs::hard_link(temp, to).map(|()| true)
}
fn unable(rename: io::Error, link: io::Error) -> io::Error {
    if link.kind() == io::ErrorKind::AlreadyExists {
        return link;
    }
    io::Error::other(say!(
        "La carpeta de destino no permite guardar sin riesgo de reemplazar otro archivo, o no admite ese nombre. Elige otra carpeta ({rename}; {link})",
        "The destination folder cannot save without the risk of replacing another file, or does not accept that name. Choose another folder ({rename}; {link})"
    ))
}
/// En Linux nadie bloquea un cambio de nombre.
pub fn busy(_: &io::Error) -> bool {
    false
}
/// Borra el temporal. Devuelve false si no se pudo y sigue en el disco.
pub fn delete(path: &Path, ours: Option<Id>) -> bool {
    let gone = |e: io::Error| e.kind() == io::ErrorKind::NotFound;
    match identity_at(path) {
        // Si otro archivo ocupa ese nombre, no es nuestro.
        Ok(id) if ours.is_some_and(|x| x != id) => true,
        Ok(_) => fs::remove_file(path).map_or_else(gone, |()| true),
        Err(e) => gone(e),
    }
}

pub type Group = ();
/// Inicia mkvmerge atado a este programa. `low`: con prioridad baja.
///
/// El sistema lo mata al terminar el hilo que lo inició, no solo el programa entero: quien
/// llama debe esperarlo en ese mismo hilo.
pub fn spawn(cmd: &mut Command, low: bool) -> Result<(Child, Group)> {
    let parent = process::id() as libc::pid_t;
    // En su propio grupo: Ctrl+C llega solo a este programa, que cancela con orden.
    cmd.process_group(0);
    // Entre fork y exec: solo llamadas al sistema, sin reservar memoria.
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(io::Error::last_os_error());
            }
            // Si el programa murió antes de prctl, la señal ya no llegará.
            if libc::getppid() != parent {
                return Err(io::Error::from_raw_os_error(libc::ESRCH));
            }
            if low {
                libc::setpriority(libc::PRIO_PROCESS, 0, 10);
            }
            Ok(())
        });
    }
    let child = cmd
        .spawn()
        .with_context(|| say!("No se pudo iniciar mkvmerge", "Could not start mkvmerge"))?;
    Ok((child, ()))
}
pub fn kill(child: &mut Child) {
    let _ = child.kill();
}

/// Con SIGINT, SIGTERM o SIGHUP cancela lo que haya en curso y luego termina el proceso con esa
/// señal. El manejador solo avisa a este hilo, que es el que hace el trabajo.
pub fn watch_end() -> bool {
    // nohup y «&» en un guion las dejan ignoradas a propósito: así siguen.
    let watched = [SIGINT, SIGTERM, SIGHUP];
    let Ok(mut signals) = Signals::new(watched.into_iter().filter(|s| !ignored(*s))) else {
        return false;
    };
    let watch = move || {
        for signal in signals.forever() {
            super::cancel_all();
            let _ = emulate_default_handler(signal);
        }
    };
    thread::Builder::new().spawn(watch).is_ok()
}
fn ignored(signal: i32) -> bool {
    unsafe {
        let mut now = std::mem::zeroed::<libc::sigaction>();
        libc::sigaction(signal, std::ptr::null(), &mut now) == 0
            && now.sa_sigaction == libc::SIG_IGN
    }
}
/// En la línea de comandos solo cancela una señal: con ella termina el proceso, no con un error.
pub fn wait_for_end() {
    loop {
        thread::park()
    }
}

#[cfg(test)]
pub mod tests {
    use super::{
        super::{
            Control, Temp,
            tests::{Dir, real},
        },
        *,
    };
    use std::{
        os::unix::{
            fs::{PermissionsExt, symlink},
            process::ExitStatusExt,
        },
        time::{Duration, Instant},
    };

    /// Un proceso ajeno, para saber si terminó.
    pub struct Watched(u32);
    impl Watched {
        pub fn new(pid: u32) -> Self {
            Self(pid)
        }
        pub fn ended(&self) -> bool {
            // «Z» es un proceso muerto que su padre aún no recoge.
            fs::read_to_string(format!("/proc/{}/stat", self.0)).map_or(true, |s| {
                s.rsplit(") ").next().is_some_and(|s| s.starts_with('Z'))
            })
        }
    }
    fn names(d: &Dir) -> Vec<String> {
        let mut all: Vec<_> = fs::read_dir(&d.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        all.sort();
        all
    }

    #[test]
    fn publicar_no_reemplaza() -> Result<()> {
        type Publish = fn(&Path, &Path) -> io::Result<bool>;
        for publish in [publish as Publish, link] {
            let d = Dir::new();
            let (temp, out) = (d.0.join("temp"), d.0.join("salida.mkv"));
            fs::write(&temp, "nuevo")?;
            fs::write(&out, "antes")?;
            let e = publish(&temp, &out).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
            // Un enlace roto también ocupa el nombre.
            let broken = d.0.join("roto.mkv");
            symlink("no-existe", &broken)?;
            let e = publish(&temp, &broken).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(fs::read_to_string(&out)?, "antes");
            assert_eq!(fs::read_to_string(&temp)?, "nuevo");
            let free = d.0.join("libre.mkv");
            assert_eq!(publish(&temp, &free)?, temp.exists());
            assert_eq!(fs::read_to_string(&free)?, "nuevo");
        }
        Ok(())
    }
    #[test]
    fn sin_forma_segura_es_un_error() {
        let error = |code| io::Error::from_raw_os_error(code);
        let e = unable(error(libc::EINVAL), error(libc::EPERM)).to_string();
        assert!(
            e.contains("Elige otra carpeta") && e.contains("os error 1"),
            "{e}"
        );
        let e = unable(error(libc::EINVAL), error(libc::EEXIST));
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
    }
    #[test]
    fn un_temporal_cambiado_no_se_toca() -> Result<()> {
        let d = Dir::new();
        let out = d.0.join("salida.mkv");
        let other = d.0.join("ajeno");
        fs::write(&other, "ajeno")?;
        for by_link in [false, true] {
            let mut t = Temp::new(&d.0)?;
            let path = t.path.clone();
            fs::remove_file(&path)?;
            if by_link {
                symlink(&other, &path)?;
            } else {
                fs::write(&path, "ajeno")?;
            }
            let e = t.publish(&out, &Control::new()).unwrap_err();
            assert!(e.to_string().contains("Cambió el temporal"), "{e:#}");
            assert!(t.discard());
            drop(t);
            assert_eq!(fs::read_to_string(&path)?, "ajeno");
            assert_eq!(fs::symlink_metadata(&path)?.is_symlink(), by_link);
            assert!(!out.exists());
            fs::remove_file(path)?;
        }
        // El mismo archivo a través de un enlace tampoco vale.
        let mut t = Temp::new(&d.0)?;
        let (path, moved) = (t.path.clone(), d.0.join("movido"));
        fs::rename(&path, &moved)?;
        symlink(&moved, &path)?;
        assert!(t.publish(&out, &Control::new()).is_err());
        drop(t);
        assert_eq!(names(&d).len(), 3);
        Ok(())
    }
    #[test]
    fn idiomas_de_mkvmerge() {
        let new =
            "Available translations:\n  en_US (English)\n  eu_ES (Basque)\n  es_ES (Spanish)\n";
        assert_eq!(translation(new), Some("es_ES"));
        lang::with(lang::Lang::En, || {
            assert_eq!(translation(new), Some("en_US"));
            assert_eq!(translation("x:\n  en (English)\n"), Some("en"));
        });
        assert_eq!(
            translation("Available translations:\n  en_US (English)\n"),
            None
        );
    }

    /// Esta misma prueba, en otro proceso al que se puede matar.
    fn child(test: &str, dir: &Dir) -> Child {
        let mut c = Command::new(env::current_exe().unwrap());
        c.args(["--exact", "--ignored", "--nocapture"])
            .arg(format!("remux::sys::tests::{test}"))
            .env("MKV_OFFSET_CARPETA", &dir.0)
            .stdout(Stdio::null());
        // Con «&» en un guion, SIGINT llega ignorada y el programa lo respeta.
        unsafe {
            c.pre_exec(|| {
                for signal in [SIGTERM, SIGINT, SIGHUP] {
                    libc::signal(signal, libc::SIG_DFL);
                }
                Ok(())
            });
        }
        c.spawn().unwrap()
    }
    /// En ese otro proceso: crea el MKV una y otra vez hasta que lo maten.
    fn copying() {
        let Some(dir) = env::var_os("MKV_OFFSET_CARPETA") else {
            return;
        };
        let (tool, mut p) = real(Path::new(&dir)).unwrap();
        for n in 0..20 {
            p.output.set_file_name(format!("nuevo {n}.mkv"));
            let job = super::super::start(&tool, p.clone()).unwrap();
            while job.busy() {
                thread::sleep(Duration::from_millis(1));
            }
            if job.state() == super::super::State::Cancelled {
                wait_for_end();
            }
        }
    }
    /// mkvmerge en plena copia: ya escribió algo en el temporal.
    fn writing(parent: u32, dir: &Dir) -> u32 {
        let start = Instant::now();
        loop {
            assert!(start.elapsed() < Duration::from_secs(60), "No empezó");
            let grown = fs::read_dir(&dir.0).unwrap().flatten().any(|e| {
                e.path().extension().is_some_and(|x| x == "tmp")
                    && e.metadata().is_ok_and(|m| m.len() > 1_000_000)
            });
            let running = fs::read_dir("/proc").unwrap().flatten().find_map(|e| {
                let pid = e.file_name().to_str()?.parse().ok()?;
                let stat = fs::read_to_string(e.path().join("stat")).ok()?;
                let (name, rest) = stat.rsplit_once(") ")?;
                (name.ends_with("(mkvmerge") && rest.split(' ').nth(1) == Some(&parent.to_string()))
                    .then_some(pid)
            });
            if let Some(pid) = running
                && grown
            {
                return pid;
            }
            thread::sleep(Duration::from_millis(1));
        }
    }
    fn wait(what: &str, limit: u64, mut ready: impl FnMut() -> bool) {
        let start = Instant::now();
        while !ready() {
            assert!(start.elapsed() < Duration::from_secs(limit), "{what}");
            thread::sleep(Duration::from_millis(5));
        }
    }
    /// mkvmerge también moriría al escribir su avance a nadie: este no escribe.
    #[test]
    #[ignore = "Mata a otro proceso"]
    fn un_proceso_callado_tambien_muere() {
        if let Some(dir) = env::var_os("MKV_OFFSET_CARPETA") {
            let (child, ()) = spawn(Command::new("sleep").arg("60"), true).unwrap();
            fs::write(Path::new(&dir).join("pid"), format!("{} ", child.id())).unwrap();
            wait_for_end();
        }
        let d = Dir::new();
        let mut main = child("un_proceso_callado_tambien_muere", &d);
        let mut pid = None;
        wait("No empezó", 60, || {
            let text = fs::read_to_string(d.0.join("pid")).unwrap_or_default();
            pid = text.strip_suffix(' ').map(|p| p.parse().unwrap());
            pid.is_some()
        });
        let pid: u32 = pid.unwrap();
        let sleep = Watched::new(pid);
        assert!(!sleep.ended());
        // Prioridad baja, como en Windows.
        let nice = unsafe { libc::getpriority(libc::PRIO_PROCESS, pid) };
        assert_eq!(nice, 10);
        main.kill().unwrap();
        main.wait().unwrap();
        wait("Sobrevivió", 5, || sleep.ended());
    }
    #[test]
    #[ignore = "Requiere mkvmerge y testdata"]
    fn morir_de_golpe() {
        copying();
        let d = Dir::new();
        let mut main = child("morir_de_golpe", &d);
        let merge = Watched::new(writing(main.id(), &d));
        main.kill().unwrap();
        main.wait().unwrap();
        wait("mkvmerge sobrevivió", 5, || merge.ended());
    }
    #[test]
    #[ignore = "Requiere mkvmerge y testdata"]
    fn las_senales_cancelan() {
        copying();
        for signal in [SIGTERM, SIGINT, SIGHUP] {
            let d = Dir::new();
            let mut main = child("las_senales_cancelan", &d);
            let merge = Watched::new(writing(main.id(), &d));
            assert_eq!(unsafe { libc::kill(main.id() as i32, signal) }, 0);
            let mut status = None;
            wait("No terminó", 10, || {
                status = main.try_wait().unwrap();
                status.is_some()
            });
            assert_eq!(status.unwrap().signal(), Some(signal));
            wait("mkvmerge sobrevivió", 1, || merge.ended());
            let left = names(&d);
            assert!(left.iter().all(|n| n.ends_with(".mkv")), "{left:?}");
        }
    }
    #[test]
    #[ignore = "Requiere mkvmerge y testdata"]
    fn permisos_normales() -> Result<()> {
        let d = Dir::new();
        let (tool, p) = real(&d.0)?;
        let job = super::super::start(&tool, p)?;
        wait("No terminó", 60, || !job.busy());
        let super::super::State::Done { path, .. } = job.state() else {
            panic!("{:?}", job.state())
        };
        // Los de cualquier archivo nuevo, con el umask que haya.
        let usual = d.0.join("comun");
        fs::write(&usual, "")?;
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), mode(&usual));
        Ok(())
    }
}
