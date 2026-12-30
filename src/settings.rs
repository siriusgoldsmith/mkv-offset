//! Lo que se elige una vez y se recuerda: el tema y el idioma. También qué avisos ya sobran.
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
    /// Si ya se arrastró cada carril: su aviso no vuelve a salir.
    pub learned: [bool; 2],
    file: Option<PathBuf>,
}
impl Settings {
    pub fn open() -> Self {
        crate::system::data_dir().map_or_else(
            || Self {
                lang: Lang::system(),
                ..Self::default()
            },
            |d| Self::at(d.join("ajustes.json")),
        )
    }
    /// Mientras no se elija idioma, se usa el del sistema.
    pub fn at(file: PathBuf) -> Self {
        let value: serde_json::Value = fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let lang = value["idioma"].as_str().and_then(Lang::parse);
        Self {
            dark: value["oscuro"] == true,
            lang: lang.unwrap_or_else(Lang::system),
            learned: [0, 1].map(|i| value["arrastrado"][i] == true),
            file: Some(file),
        }
    }
    /// Si no se puede guardar, lo elegido vale igual para esta sesión.
    pub fn save(&self) {
        if let Some(file) = &self.file {
            let _ = self.store(file);
        }
    }
    pub fn speak(&mut self, lang: Lang) {
        self.lang = lang;
        lang::set(lang);
        self.save();
    }
    pub fn learn(&mut self, lane: usize) {
        if !std::mem::replace(&mut self.learned[lane], true) {
            self.save();
        }
    }
    // Escribir aparte y renombrar: nunca queda un archivo a medias.
    fn store(&self, file: &Path) -> Result<()> {
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir)?;
        }
        // Otra ventana puede estar guardando a la vez.
        let temp = file.with_extension(format!("{}.tmp", std::process::id()));
        let text = serde_json::json!({
            "oscuro": self.dark,
            "idioma": self.lang.code(),
            "arrastrado": self.learned,
        })
        .to_string();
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
        for lane in [1, 0] {
            s.learn(lane);
            assert_eq!(Settings::at(file.clone()).learned, s.learned);
        }
        assert_eq!(s.learned, [true; 2]);
        // El archivo de cuando solo había tema.
        fs::write(&file, r#"{"oscuro":true}"#).unwrap();
        let read = Settings::at(file.clone());
        assert!(read.dark && read.lang == Lang::system() && read.learned == [false; 2]);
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
