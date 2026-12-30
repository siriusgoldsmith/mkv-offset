use super::Pack;
use crate::lang::{Say, say};
use std::{
    fs::{self, File},
    io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::OnceLock,
};

static IN_USE: OnceLock<File> = OnceLock::new();

/// Solo en la carpeta de datos: en la temporal, que es de todos, otro usuario podría dejar un
/// programa suyo con el mismo tamaño.
pub fn prepare(pack: &Pack) -> Result<PathBuf, Say> {
    let base = crate::system::data_dir().ok_or_else(|| {
        say!(
            "No se pudo preparar ffmpeg: falta la variable HOME",
            "Could not prepare ffmpeg: the HOME variable is missing"
        )
    })?;
    // Antes de mirar si ya está: así otra versión no la borra justo después. Si no se puede,
    // tampoco podrá ella, que no borra sin su bloqueo; y si es por el disco, lo dirá `unpack`.
    if let Ok(file) = turn(&base, pack.id)
        && file.lock_shared().is_ok()
    {
        let _ = IN_USE.set(file);
    }
    pack.unpack_first(&[base], std::process::id())
}
/// El archivo que se bloquea: compartido mientras el programa está abierto, exclusivo para
/// borrar. No se borra nunca, o dos programas podrían bloquear archivos distintos.
fn turn(base: &Path, id: &str) -> io::Result<File> {
    fs::create_dir_all(base)?;
    // Sin vaciarlo: solo sirve para el bloqueo.
    File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(base.join(format!("ffmpeg-{id}.lock")))
}
pub fn create(path: &Path) -> io::Result<File> {
    let file = File::create(path)?;
    // ffmpeg y ffprobe; la licencia no.
    if path.extension().is_none() {
        file.set_permissions(fs::Permissions::from_mode(0o755))?;
    }
    Ok(file)
}
/// Cambia el nombre de la carpeta de otra versión si ningún programa abierto la usa. Con el
/// bloqueo basta hasta ahí: quien la necesite después la encuentra entera o no la encuentra.
pub fn retire(base: &Path, id: &str, dir: &Path, old: &Path) -> bool {
    turn(base, id).is_ok_and(|file| file.try_lock().is_ok() && fs::rename(dir, old).is_ok())
}

#[cfg(test)]
pub mod tests {
    use super::{
        super::tests::{ID, data, small},
        *,
    };
    use crate::memory::tests::Dir;
    use std::time::SystemTime;

    /// Como otra versión abierta.
    pub fn in_use(base: &Path, id: &str) -> File {
        let file = turn(base, id).unwrap();
        file.lock_shared().unwrap();
        file
    }
    pub fn set_age(dir: &Path, modified: SystemTime) {
        File::open(dir).unwrap().set_modified(modified).unwrap();
    }
    #[test]
    fn quedan_ejecutables() {
        let tmp = Dir::new("incluidos-permisos");
        let path = tmp.0.join("ffmpeg");
        create(&path).unwrap();
        let mode = fs::metadata(path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
    }
    #[test]
    fn dos_versiones_a_la_vez() {
        let tmp = Dir::new("incluidos-versiones");
        let base = &tmp.0;
        let data = data();
        let mine = small(&data);
        let other = Pack {
            id: "00000000000000dd",
            ..small(&data)
        };
        // Dos ventanas de una versión, y se abre otra.
        let windows = [in_use(base, ID), in_use(base, ID)];
        let dir = mine.unpack(base, 1).unwrap();
        let in_other = in_use(base, other.id);
        let dir2 = other.unpack(base, 2).unwrap();
        assert!(dir.exists() && dir2.exists());
        // Mientras quede una de las ventanas, la carpeta sigue.
        let [first, second] = windows;
        drop(first);
        other.unpack(base, 2).unwrap();
        assert!(dir.exists());
        drop(second);
        other.unpack(base, 2).unwrap();
        assert!(!dir.exists() && dir2.exists());
        // Al volver, la primera se rehace sin tocar la otra, que sigue abierta.
        let _back = in_use(base, ID);
        mine.unpack(base, 1).unwrap();
        assert!(dir.exists() && dir2.exists());
        drop(in_other);
    }
}
