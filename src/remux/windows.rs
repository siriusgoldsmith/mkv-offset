//! Lo de crear el MKV que depende de Windows. `linux.rs` tiene las mismas funciones.
use super::retry;
use crate::lang::{self, say};
use anyhow::{Context, Result, ensure};
use std::{
    env,
    fs::{self, File, OpenOptions},
    io,
    os::windows::{
        ffi::OsStrExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command},
    time::Instant,
};
use windows_sys::Win32::{
    Foundation::*,
    Storage::FileSystem::*,
    System::{Console::SetConsoleCtrlHandler, JobObjects::*, Threading::*},
};

/// Volumen y número de archivo.
pub type Id = (u32, u32, u32);

/// Dónde buscar mkvmerge después de la carpeta del programa.
pub fn folders() -> Vec<PathBuf> {
    let path = env::var_os("PATH").unwrap_or_default();
    let cwd = fs::canonicalize(".").ok();
    let dirs =
        env::split_paths(&path).filter(|p| p.is_absolute() && fs::canonicalize(p).ok() != cwd);
    let installed = ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(env::var_os)
        .map(|p| PathBuf::from(p).join("MKVToolNix"));
    dirs.chain(installed).collect()
}
/// mkvmerge en el idioma del programa.
pub fn mkvmerge(tool: &Path) -> Command {
    let mut c = Command::new(tool);
    c.args(["--ui-language", lang::current().code()]);
    c
}

/// Lo que mide un nombre para el límite de 255.
pub fn length(name: &str) -> usize {
    name.encode_utf16().count()
}
pub fn check_name(path: &str) -> Result<()> {
    let name = path.rsplit(['\\', '/']).next().unwrap_or_default();
    ensure!(
        !name.is_empty()
            && !name.ends_with(['.', ' '])
            && !name
                .chars()
                .any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c)),
        say!("Nombre de archivo inválido", "Invalid file name")
    );
    let base = name
        .split('.')
        .next()
        .unwrap()
        .trim_end()
        .to_ascii_uppercase();
    ensure!(
        !matches!(
            base.as_str(),
            "CON" | "AUX" | "NUL" | "PRN" | "CONIN$" | "CONOUT$"
        ) && !["COM", "LPT"]
            .iter()
            .any(|p| base
                .strip_prefix(p)
                .is_some_and(|n| n.chars().count() == 1 && "123456789¹²³".contains(n))),
        say!("Nombre reservado", "Reserved name")
    );
    Ok(())
}

pub fn identity(f: &File) -> io::Result<Id> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ))
}
/// El archivo que tiene ese nombre, sin seguir enlaces.
pub fn identity_at(path: &Path) -> io::Result<Id> {
    OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .and_then(|f| identity(&f))
}
fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}
pub fn free(dir: &Path) -> Option<u64> {
    let mut available = 0;
    (unsafe {
        GetDiskFreeSpaceExW(
            wide(dir).as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } != 0)
        .then_some(available)
}

/// Impide sustituir el temporal mientras mkvmerge lo tiene por nombre.
pub fn create(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(path)
}
/// Lo mismo, soltando el permiso de escritura: mkvmerge lo necesita.
pub fn hold(file: &mut Option<File>, path: &Path) -> io::Result<()> {
    *file = Some(
        OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(path)?,
    );
    Ok(())
}
/// Hay que soltarlo para poder cambiarle el nombre.
pub fn release(file: &mut Option<File>) {
    *file = None
}
/// Da su nombre definitivo al temporal sin reemplazar nada: `AlreadyExists` si está ocupado.
/// Devuelve si el temporal sigue con el nombre anterior, que aquí nunca pasa.
pub fn publish(temp: &Path, to: &Path) -> io::Result<bool> {
    if unsafe { MoveFileExW(wide(temp).as_ptr(), wide(to).as_ptr(), 0) } != 0 {
        return Ok(false);
    }
    let e = io::Error::last_os_error();
    if code(&e) == Some(ERROR_ACCESS_DENIED) && fs::symlink_metadata(to).is_ok() {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    Err(e)
}
fn code(e: &io::Error) -> Option<u32> {
    e.raw_os_error().map(|i| i as u32)
}
/// Otro programa lo tiene abierto: conviene esperar.
pub fn busy(e: &io::Error) -> bool {
    matches!(code(e), Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION))
}
/// Borra el temporal. Devuelve false si no se pudo y sigue en el disco.
pub fn delete(path: &Path, ours: Option<Id>) -> bool {
    let start = Instant::now();
    loop {
        if let Ok(f) = OpenOptions::new()
            .access_mode(DELETE | FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
        {
            // Si otro archivo ocupa ese nombre, no es nuestro.
            let id = identity(&f).ok();
            if id.is_some() && ours.is_some() && id != ours {
                return true;
            }
            let info = FILE_DISPOSITION_INFO { DeleteFile: true };
            if unsafe {
                SetFileInformationByHandle(
                    f.as_raw_handle(),
                    FileDispositionInfo,
                    (&info as *const FILE_DISPOSITION_INFO).cast(),
                    size_of_val(&info) as u32,
                )
            } != 0
            {
                return true;
            }
        } else if fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
            return true;
        }
        if !retry(start) {
            return false;
        }
    }
}

/// Mientras exista, mkvmerge vive; si el programa muere, Windows la cierra y mkvmerge también.
pub type Group = OwnedHandle;
fn group() -> io::Result<Group> {
    unsafe {
        let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if h.is_null() {
            return Err(io::Error::last_os_error());
        }
        let group = OwnedHandle::from_raw_handle(h);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            h,
            JobObjectExtendedLimitInformation,
            (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of_val(&info) as u32,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(group)
    }
}
/// Inicia mkvmerge atado a este programa. `low`: con prioridad baja.
pub fn spawn(cmd: &mut Command, low: bool) -> Result<(Child, Group)> {
    let group = group()?;
    let priority = if low {
        BELOW_NORMAL_PRIORITY_CLASS
    } else {
        NORMAL_PRIORITY_CLASS
    };
    let mut child = cmd
        .creation_flags(CREATE_NO_WINDOW | priority)
        .spawn()
        .with_context(|| say!("No se pudo iniciar mkvmerge", "Could not start mkvmerge"))?;
    if unsafe { AssignProcessToJobObject(group.as_raw_handle(), child.as_raw_handle()) } == 0 {
        let e = io::Error::last_os_error();
        let _ = child.kill();
        let _ = child.wait();
        return Err(e)
            .with_context(|| say!("No se pudo proteger mkvmerge", "Could not protect mkvmerge"));
    }
    Ok((child, group))
}
pub fn kill(child: &mut Child) {
    // Con el equipo ocupado, un proceso de prioridad baja tarda muchos segundos hasta en morir.
    unsafe { SetPriorityClass(child.as_raw_handle(), ABOVE_NORMAL_PRIORITY_CLASS) };
    let _ = child.kill();
}

unsafe extern "system" fn close_console(_: u32) -> i32 {
    super::cancel_all();
    0
}
/// Cancela lo que haya en curso si se cierra la consola.
pub fn watch_end() -> bool {
    unsafe { SetConsoleCtrlHandler(Some(close_console), 1) != 0 }
}
/// En la línea de comandos, tras una cancelación. Windows ya termina el proceso por su cuenta.
pub fn wait_for_end() {}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Un proceso ajeno, para saber si terminó.
    pub struct Watched(OwnedHandle);
    impl Watched {
        pub fn new(pid: u32) -> Self {
            let h = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
            assert!(!h.is_null(), "No se pudo comprobar el proceso");
            Self(unsafe { OwnedHandle::from_raw_handle(h) })
        }
        pub fn ended(&self) -> bool {
            unsafe { WaitForSingleObject(self.0.as_raw_handle(), 0) == WAIT_OBJECT_0 }
        }
    }
    #[test]
    fn el_temporal_no_se_puede_sustituir() -> Result<()> {
        let d = super::super::tests::Dir::new();
        let t = super::super::Temp::new(&d.0)?;
        assert!(
            OpenOptions::new()
                .access_mode(DELETE)
                .open(&t.path)
                .is_err()
        );
        Ok(())
    }
}
