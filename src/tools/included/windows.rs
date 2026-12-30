use super::Pack;
use crate::lang::Say;
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    sync::OnceLock,
};

static IN_USE: OnceLock<File> = OnceLock::new();

pub fn prepare(pack: &Pack) -> Result<PathBuf, Say> {
    let bases: Vec<_> = crate::system::data_dir()
        .into_iter()
        .chain([std::env::temp_dir().join("mkv-offset")])
        .collect();
    let dir = pack.unpack_first(&bases, std::process::id())?;
    // Con un archivo abierto, Windows no deja renombrar la carpeta: así otra versión no la borra
    // mientras este programa siga abierto.
    if let Ok(file) = File::open(dir.join(pack.files[0].0)) {
        let _ = IN_USE.set(file);
    }
    Ok(dir)
}
pub fn create(path: &Path) -> io::Result<File> {
    File::create(path)
}
/// Cambia el nombre de la carpeta de otra versión si ningún programa abierto la usa.
pub fn retire(_: &Path, _: &str, dir: &Path, old: &Path) -> bool {
    fs::rename(dir, old).is_ok()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::{os::windows::fs::OpenOptionsExt, time::SystemTime};

    /// Como otra versión abierta.
    pub fn in_use(base: &Path, id: &str) -> File {
        File::open(base.join(format!("ffmpeg-{id}")).join("algo")).unwrap()
    }
    pub fn set_age(dir: &Path, modified: SystemTime) {
        // Una carpeta no se abre para cambiarle la fecha sin este permiso.
        let dir = fs::OpenOptions::new()
            .write(true)
            .custom_flags(0x02000000) // FILE_FLAG_BACKUP_SEMANTICS
            .open(dir);
        dir.unwrap().set_modified(modified).unwrap();
    }
}
