use crate::lang::Lang;
use std::{
    env,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
};
use windows_sys::Win32::{
    Globalization::GetUserDefaultUILanguage,
    UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
};

pub fn data_base() -> Option<PathBuf> {
    env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(env::var_os("HOME")?).join(".local/share")))
}
/// Español si lo está en cualquiera de sus variantes; si no, inglés.
pub fn language() -> Lang {
    const SPANISH: u16 = 0x0a;
    let id = unsafe { GetUserDefaultUILanguage() };
    // Los 10 bits bajos son el idioma y el resto, el país.
    if id & 0x3ff == SPANISH {
        Lang::Es
    } else {
        Lang::En
    }
}
pub fn browse(url: &str) {
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (open, url) = (wide("open"), wide(url));
    let none = std::ptr::null();
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            open.as_ptr(),
            url.as_ptr(),
            none,
            none,
            SW_SHOWNORMAL,
        )
    };
}
/// Abre la carpeta con el archivo seleccionado.
pub fn reveal(path: &Path) {
    let _ = Command::new("explorer.exe")
        // Explorer no entiende el entrecomillado habitual de los argumentos.
        .raw_arg(format!("/select,\"{}\"", path.display()))
        .spawn();
}
/// Para que un programa de consola no abra una ventana.
pub fn windowless(mut cmd: Command) -> Command {
    cmd.creation_flags(0x08000000);
    cmd
}
/// Las extensiones de un filtro de archivos.
pub fn extensions(list: &[&str]) -> Vec<String> {
    list.iter().map(|x| x.to_string()).collect()
}
