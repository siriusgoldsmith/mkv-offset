//! Idioma de los textos: español o inglés.
//!
//! - `t!("es", "en")`: texto fijo en el idioma activo.
//! - `tf!("es {}", "en {}", x)`: lo mismo con formato.
//! - `say!("es {}", "en {}", x)`: para lo que se guarda (errores, avisos, resultados). Lleva
//!   los dos textos y se lee en el idioma que esté activo en ese momento.
use std::{
    cell::Cell,
    fmt,
    ops::Deref,
    sync::atomic::{AtomicBool, Ordering::Relaxed},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Lang {
    #[default]
    Es,
    En,
}
impl Lang {
    pub const ALL: [Self; 2] = [Self::Es, Self::En];
    /// Como se guarda en los ajustes y como lo entiende mkvmerge.
    pub fn code(self) -> &'static str {
        match self {
            Self::Es => "es",
            Self::En => "en",
        }
    }
    pub fn parse(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.code() == code)
    }
    /// Cada idioma se nombra en su propio idioma.
    pub fn name(self) -> &'static str {
        match self {
            Self::Es => "Español",
            Self::En => "English",
        }
    }
    /// El de Windows: español si lo está en cualquiera de sus variantes; si no, inglés.
    pub fn system() -> Self {
        const SPANISH: u16 = 0x0a;
        let id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
        // Los 10 bits bajos son el idioma y el resto, el país.
        if id & 0x3ff == SPANISH {
            Self::Es
        } else {
            Self::En
        }
    }
}

static ENGLISH: AtomicBool = AtomicBool::new(false);
thread_local!(static FORCED: Cell<Option<Lang>> = const { Cell::new(None) });

pub fn current() -> Lang {
    FORCED.get().unwrap_or(if ENGLISH.load(Relaxed) {
        Lang::En
    } else {
        Lang::Es
    })
}
/// Para todo el programa. En las pruebas, solo para su hilo: corren varias a la vez.
pub fn set(lang: Lang) {
    if cfg!(test) {
        FORCED.set(Some(lang))
    } else {
        ENGLISH.store(lang == Lang::En, Relaxed)
    }
}
/// Ejecuta `f` en ese idioma, solo en este hilo.
pub fn with<R>(lang: Lang, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<Lang>);
    impl Drop for Restore {
        fn drop(&mut self) {
            FORCED.set(self.0)
        }
    }
    let _restore = Restore(FORCED.replace(Some(lang)));
    f()
}

/// Un texto en los dos idiomas. Se lee en el activo.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Say([String; 2]);
impl Say {
    /// `f` se ejecuta una vez por idioma: sirve para textos que incluyen otros, como
    /// `Say::of(|| format!("{e:#}"))`.
    pub fn of(f: impl Fn() -> String) -> Self {
        Self(Lang::ALL.map(|l| with(l, &f)))
    }
    pub fn clear(&mut self) {
        *self = Self::default()
    }
}
impl Deref for Say {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0[current() as usize]
    }
}
impl fmt::Display for Say {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.pad(self)
    }
}
impl fmt::Debug for Say {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

macro_rules! t {
    ($es:literal, $en:literal $(,)?) => {
        match $crate::lang::current() {
            $crate::lang::Lang::Es => $es,
            $crate::lang::Lang::En => $en,
        }
    };
}
macro_rules! tf {
    ($es:literal, $en:literal $(, $($arg:tt)*)?) => {
        match $crate::lang::current() {
            $crate::lang::Lang::Es => format!($es $(, $($arg)*)?),
            $crate::lang::Lang::En => format!($en $(, $($arg)*)?),
        }
    };
}
macro_rules! say {
    ($($arg:tt)*) => {
        $crate::lang::Say::of(|| $crate::lang::tf!($($arg)*))
    };
}
pub(crate) use {say, t, tf};

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::{Context, Result, bail, ensure};

    #[test]
    fn los_textos_guardados_siguen_al_idioma() {
        fn inner(n: u32) -> Result<()> {
            ensure!(n > 2, say!("faltan {}", "{} missing", 2 - n));
            Ok(())
        }
        fn outer() -> Result<()> {
            if inner(3).is_err() {
                bail!(say!("nunca", "never"));
            }
            inner(1).with_context(|| say!("No se pudo", "Could not"))
        }
        let e = outer().unwrap_err();
        let kept = Say::of(|| format!("{e:#}"));
        let nested = say!("Falló: {kept}", "Failed: {kept}");
        assert_eq!(current(), Lang::Es);
        assert_eq!(&*nested, "Falló: No se pudo: faltan 1");
        with(Lang::En, || {
            assert_eq!(&*nested, "Failed: Could not: 1 missing");
            assert_eq!(format!("{e:#}"), "Could not: 1 missing");
            assert_eq!(t!("sí", "yes"), "yes");
            with(Lang::Es, || assert_eq!(t!("sí", "yes"), "sí"));
            assert_eq!(current(), Lang::En);
        });
        assert_eq!(current(), Lang::Es);
    }
    #[test]
    fn codigos() {
        for l in Lang::ALL {
            assert_eq!(Lang::parse(l.code()), Some(l));
        }
        assert_eq!(Lang::parse("fr"), None);
    }
}
