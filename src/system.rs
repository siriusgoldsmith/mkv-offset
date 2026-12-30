//! Lo que se le pide al escritorio y cambia con el sistema: carpeta de datos, idioma, abrir
//! enlaces y carpetas, y los filtros de los diálogos.
#[cfg_attr(windows, path = "system/windows.rs")]
#[cfg_attr(target_os = "linux", path = "system/linux.rs")]
mod sys;
use std::path::PathBuf;
pub use sys::{browse, extensions, language, reveal, windowless};

/// Final de los nombres de los ejecutables, para los textos: «.exe» en Windows.
pub use std::env::consts::EXE_SUFFIX as EXE;

/// Carpeta del programa dentro de los datos locales del usuario.
pub fn data_dir() -> Option<PathBuf> {
    Some(sys::data_base()?.join("mkv-offset"))
}
