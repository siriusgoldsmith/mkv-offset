use crate::lang::Lang;
use std::{
    env,
    ffi::{OsStr, OsString},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
};

pub fn data_base() -> Option<PathBuf> {
    base(env::var_os("XDG_DATA_HOME"), env::var_os("HOME"))
}
fn base(xdg: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    // La norma XDG manda ignorar las rutas relativas.
    let full = |v: Option<OsString>| v.map(PathBuf::from).filter(|p| p.is_absolute());
    full(xdg).or_else(|| Some(full(home)?.join(".local/share")))
}
pub fn language() -> Lang {
    spoken(["LC_ALL", "LC_MESSAGES", "LANG"].map(env::var_os))
}
/// Vale la primera que no esté vacía: «es» o «es_*» es español; lo demás, inglés.
fn spoken(vars: [Option<OsString>; 3]) -> Lang {
    let first = vars.into_iter().flatten().find(|v| !v.is_empty());
    let name = first.unwrap_or_default().to_string_lossy().into_owned();
    // Sin la codificación: es_CL.UTF-8.
    let name = name.split(['.', '@']).next().unwrap_or_default();
    if name == "es" || name.starts_with("es_") {
        Lang::Es
    } else {
        Lang::En
    }
}
pub fn browse(url: &str) {
    open(url.as_ref())
}
/// Abre la carpeta del archivo.
pub fn reveal(path: &Path) {
    if let Some(dir) = path.parent() {
        open(dir.as_os_str())
    }
}
fn open(what: &OsStr) {
    let mut c = Command::new("xdg-open");
    // En su propio grupo: Ctrl+C en la terminal no cierra lo que se abrió.
    c.arg(what)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    // Puede durar lo que dure el navegador: se espera aparte, y así no queda un proceso zombi.
    thread::spawn(move || c.status());
}
/// En Linux ningún programa abre una consola.
pub fn windowless(cmd: Command) -> Command {
    cmd
}
/// Las extensiones de un filtro de archivos: aquí distinguen mayúsculas.
pub fn extensions(list: &[&str]) -> Vec<String> {
    let upper = list.iter().map(|x| x.to_uppercase());
    list.iter().map(|x| x.to_string()).chain(upper).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idioma_segun_las_variables() {
        for (vars, lang) in [
            (["es", "en_US", "en_US"], Lang::Es),
            (["", "es_CL.UTF-8", "en_US.UTF-8"], Lang::Es),
            (["", "", "es_ES@euro"], Lang::Es),
            (["C", "es_ES", "es_ES"], Lang::En),
            (["en_US.UTF-8", "", "es_ES"], Lang::En),
            (["", "", "est_EE"], Lang::En),
            (["", "", ""], Lang::En),
        ] {
            assert_eq!(spoken(vars.map(|v| Some(v.into()))), lang, "{vars:?}");
        }
        assert_eq!(spoken([None, None, Some("es".into())]), Lang::Es);
        assert_eq!(spoken([None, None, None]), Lang::En);
    }
    #[test]
    fn carpeta_de_datos() {
        let dir =
            |xdg: Option<&str>, home: Option<&str>| base(xdg.map(Into::into), home.map(Into::into));
        let usual = Some(PathBuf::from("/home/ñ/.local/share"));
        assert_eq!(dir(Some("/datos"), Some("/home/ñ")), Some("/datos".into()));
        for xdg in [None, Some(""), Some("datos")] {
            assert_eq!(dir(xdg, Some("/home/ñ")), usual);
        }
        assert_eq!(dir(None, None), None);
        assert_eq!(dir(None, Some("")), None);
    }
    #[test]
    fn filtros_con_mayusculas() {
        assert_eq!(extensions(&["mkv", "srt"]), ["mkv", "srt", "MKV", "SRT"]);
    }
}
