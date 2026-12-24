//! Lo que se elige una vez y se recuerda: el tema y el idioma.
use crate::lang::{self, Lang};
use anyhow::Result;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

/// Sin archivo no se guarda nada: así corren las pruebas.
#[derive(Default)]
pub struct Settings {
    pub dark: bool,
    pub lang: Lang,
    file: Option<PathBuf>,
}
impl Settings {
    pub fn open() -> Self {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share")));
        let name = |b: PathBuf| b.join("mkv-offset").join("ajustes.json");
        base.map_or_else(
            || Self {
                lang: Lang::system(),
                ..Self::default()
            },
            |b| Self::at(name(b)),
        )
    }
    /// Mientras no se elija idioma, se usa el de Windows.
    pub fn at(file: PathBuf) -> Self {
        let value: serde_json::Value = fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let lang = value["idioma"].as_str().and_then(Lang::parse);
        Self {
            dark: value["oscuro"] == true,
            lang: lang.unwrap_or_else(Lang::system),
            file: Some(file),
        }
    }
    /// Si no se puede guardar, lo elegido vale igual para esta sesión.
    pub fn save(&self) {
        if let Some(file) = &self.file {
            let _ = store(file, self.dark, self.lang);
        }
    }
    pub fn speak(&mut self, lang: Lang) {
        self.lang = lang;
        lang::set(lang);
        self.save();
    }
}
// Escribir aparte y renombrar: nunca queda un archivo a medias.
fn store(file: &Path, dark: bool, lang: Lang) -> Result<()> {
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    // Otra ventana puede estar guardando a la vez.
    let temp = file.with_extension(format!("{}.tmp", std::process::id()));
    let text = serde_json::json!({ "oscuro": dark, "idioma": lang.code() }).to_string();
    let result = (|| -> Result<()> {
        let mut f = fs::File::create(&temp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        Ok(fs::rename(&temp, file)?)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::tests::Dir;

    #[test]
    fn se_guardan_juntos() {
        let dir = Dir::new("ajustes");
        let file = dir.0.join("datos").join("ajustes.json");
        let mut s = Settings::at(file.clone());
        assert!(!s.dark && s.lang == Lang::system() && !file.exists());
        for (dark, lang) in [(true, Lang::En), (false, Lang::Es), (true, Lang::Es)] {
            (s.dark, s.lang) = (dark, lang);
            s.save();
            let read = Settings::at(file.clone());
            assert_eq!((read.dark, read.lang), (dark, lang));
        }
        assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);
        // El archivo de cuando solo había tema.
        fs::write(&file, r#"{"oscuro":true}"#).unwrap();
        let read = Settings::at(file.clone());
        assert!(read.dark && read.lang == Lang::system());
        for bad in ["", "{\"oscuro\":tr", "[]", r#"{"oscuro":"sí","idioma":7}"#] {
            fs::write(&file, bad).unwrap();
            let read = Settings::at(file.clone());
            assert!(!read.dark && read.lang == Lang::system(), "{bad}");
        }
        // Donde no se puede escribir, no queda nada suelto.
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        s.save();
        assert!(file.is_dir());
        assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);
    }
}
