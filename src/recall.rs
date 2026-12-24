// Recuperar y guardar la medición del par abierto.
use super::*;
use crate::{
    lang::{Say, say, t},
    memory::{Entry, Ident, Store},
};

#[derive(Default)]
pub(super) struct Recall {
    // Sin almacén no se guarda nada: así corren las pruebas.
    pub store: Option<Store>,
    // Par ya consultado. Cambiar de pista no vuelve a consultarlo.
    files: Option<[Ident; 2]>,
    search: Option<Receiver<Option<Entry>>>,
    saved: Option<Entry>,
    pub notice: Option<Say>,
    // Para que deshacer un Descartar devuelva también los puntos.
    discarded: Option<Entry>,
}
impl Recall {
    pub fn waiting(&self) -> bool {
        self.search.is_some()
    }
    // La medición en pantalla se borró: no es un cambio que haya que guardar.
    pub fn detach(&mut self) {
        self.search = None;
        self.notice = None;
        self.saved = None;
        self.discarded = None;
    }
}
// Mientras `memory` guarde un solo texto, se guarda el del idioma activo.
impl From<Say> for String {
    fn from(s: Say) -> Self {
        s.to_string()
    }
}
fn saved_text(e: &Entry) -> Option<Say> {
    e.cuts.as_ref().map(|c| Say::of(|| c.to_string()))
}
impl App {
    fn cut_text(&self) -> Option<&Say> {
        self.comparison.cuts.as_ref().or(self.cuts.text())
    }
    fn unchanged(&self, e: &Entry) -> bool {
        e.offset == self.offset
            && e.points == self.points
            && e.tracks == self.slots.each_ref().map(|s| s.index)
            && e.subs == self.slots.each_ref().map(|s| s.sub)
            && e.cuts.as_deref() == self.cut_text().map(|s| &**s)
            && e.film.as_ref() == self.saved_film()
    }
    /// Se llama en cada cuadro. `now` guarda sin esperar a que el offset se asiente.
    pub(super) fn sync_memory(&mut self, now: bool) {
        for s in &mut self.slots {
            if std::mem::take(&mut s.opened) {
                self.recall.files = None;
            }
        }
        let Some(store) = &self.recall.store else {
            return;
        };
        let [Some(a), Some(b)] = self.slots.each_ref().map(|s| s.ident.as_ref()) else {
            return;
        };
        if self
            .slots
            .iter()
            .any(|s| s.active.is_none() && s.job.is_some())
        {
            return;
        }
        if self
            .recall
            .files
            .as_ref()
            .is_none_or(|[x, y]| x != a || y != b)
        {
            let files = [a.clone(), b.clone()];
            self.recall.search = Some(store.find(files.clone()));
            self.recall.files = Some(files);
            self.recall.saved = None;
            self.recall.notice = None;
        }
        // Al cerrar con trabajo hecho no se espera la consulta: se guarda.
        let worked = self.offset != 0. || !self.points.is_empty();
        if now && worked {
            self.recall.search = None;
        }
        if let Some(rx) = &self.recall.search {
            match rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return,
                Ok(Some(e)) => self.restore(e),
                _ => {}
            }
            self.recall.search = None;
            return;
        }
        if !now && self.offset != self.history.settled {
            return;
        }
        match &self.recall.saved {
            Some(e) if self.unchanged(e) => return,
            // Un par recién abierto y sin medir no borra lo que hubiera guardado.
            None if self.offset == 0. && self.points.is_empty() => return,
            _ => {}
        }
        let e = Entry {
            files: self.recall.files.clone().unwrap(),
            tracks: self.slots.each_ref().map(|s| s.index),
            subs: self.slots.each_ref().map(|s| s.sub),
            offset: self.offset,
            points: self.points.clone(),
            cuts: self.cut_text().cloned().map(Into::into),
            film: self.saved_film().cloned(),
        };
        let store = self.recall.store.as_ref().unwrap();
        if e.offset == 0. && e.points.is_empty() {
            store.forget(e.files.clone());
        } else {
            store.put(e.clone());
        }
        self.recall.saved = Some(e);
    }
    fn restore(&mut self, e: Entry) {
        let fits = (0..2).all(|i| {
            let info = &self.slots[i].info;
            (e.tracks[i] < info.tracks.len() || info.tracks.is_empty())
                && e.subs[i].map_or(i == 0 || !info.tracks.is_empty(), |k| k < info.subs.len())
        });
        // Si ya se empezó a medir, manda lo que hace la persona.
        let fresh = self.offset == 0. && self.points.is_empty() && self.history.done.is_empty();
        if !fits || !fresh {
            return;
        }
        for i in [1, 0] {
            let s = &mut self.slots[i];
            if s.index != e.tracks[i] && !s.info.tracks.is_empty() {
                s.restore_audio(e.tracks[i]);
            }
            if s.sub != e.subs[i] {
                s.select_sub(e.subs[i]);
            }
        }
        // Un solo paso del historial: Ctrl+Z vuelve a 0 y Ctrl+Y lo repone.
        self.history.commit(self.offset);
        self.offset = e.offset;
        self.history.commit(self.offset);
        self.confidence = None;
        self.put_back(e.points.clone(), saved_text(&e), e.film.clone());
        let n = match e.points.len() {
            0 => Say::default(),
            1 => say!(" y 1 punto", " and 1 point"),
            n => say!(" y {n} puntos", " and {n} points"),
        };
        self.recall.notice = Some(say!(
            "Se recuperó la medición anterior: {:+.2} ms{n}",
            "Previous measurement restored: {:+.2} ms{n}",
            e.offset
        ));
        self.recall.saved = Some(e);
    }
    /// Usa lo que queda de la fila. Devuelve true si hay aviso.
    pub(super) fn recall_notice(&mut self, ui: &mut Ui) -> bool {
        let Some(text) = &self.recall.notice else {
            return false;
        };
        let [mut hide, mut discard] = [false; 2];
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            hide = ui
                .small_button(t!("Ocultar", "Hide"))
                .on_hover_text(t!(
                    "Conserva la medición y quita este aviso",
                    "Keeps the measurement and hides this notice"
                ))
                .clicked();
            discard = ui
                .small_button(t!("Descartar", "Discard"))
                .on_hover_text(t!(
                    "Vuelve a 0 ms sin puntos y borra lo guardado de este par",
                    "Goes back to 0 ms with no points and deletes what was saved for this pair"
                ))
                .clicked();
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let color = palette(ui).a;
                brief(ui, RichText::new(&**text).color(color))
            });
        });
        if hide {
            self.recall.notice = None;
        }
        if discard {
            self.discard_recovered();
        }
        true
    }
    fn put_back(
        &mut self,
        points: Vec<crate::memory::Point>,
        cuts: Option<Say>,
        film: Option<crate::memory::Film>,
    ) {
        self.points = points;
        self.restore_film(film);
        if self.sub_mode() {
            self.comparison.cuts = cuts;
        } else {
            self.cuts.recover(&self.points, cuts);
        }
    }
    /// Tras un paso del historial.
    pub(super) fn undo_discard(&mut self) {
        if self.points.is_empty()
            && let Some(e) = self.recall.discarded.take_if(|e| e.offset == self.offset)
        {
            let cuts = saved_text(&e);
            self.put_back(e.points, cuts, e.film);
        }
    }
    fn discard_recovered(&mut self) {
        self.recall.discarded = self.recall.saved.take().map(|e| Entry {
            offset: self.offset,
            points: self.points.clone(),
            cuts: self.cut_text().cloned().map(Into::into),
            film: self.saved_film().cloned(),
            ..e
        });
        self.history.commit(self.offset);
        self.offset = 0.;
        self.history.commit(0.);
        self.confidence = None;
        self.points.clear();
        self.comparison.cuts = None;
        self.cuts = Default::default();
        self.recall.notice = None;
        if let (Some(store), Some(files)) = (&self.recall.store, &self.recall.files) {
            store.forget(files.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::tests::Dir;
    use crate::probe::Sub;
    fn open(dir: &Dir) -> App {
        let mut app = App::default();
        app.recall.store = Some(Store::at(dir.file()));
        for (s, name) in app.slots.iter_mut().zip(["a.mkv", "b.mkv"]) {
            let path = dir.0.join(name);
            if !path.exists() {
                std::fs::write(&path, name).unwrap();
            }
            s.ident = Ident::of(&path);
            s.path = path;
            s.info.duration = 100.;
            for index in 0..2 {
                s.info.tracks.push(Track {
                    index,
                    ..Default::default()
                });
                s.info.subs.push(Sub::default());
            }
            s.audio = Some(Arc::new(Audio::empty(0., 100.)));
        }
        app
    }
    fn settle(app: &mut App) {
        app.sync_memory(false);
        let start = std::time::Instant::now();
        while app.recall.waiting() {
            assert!(start.elapsed().as_secs() < 10);
            app.sync_memory(false);
            thread::sleep(Duration::from_millis(1));
        }
    }
    #[test]
    fn recupera_deshace_y_descarta() {
        let dir = Dir::new("recuperar");
        let mut app = open(&dir);
        settle(&mut app);
        assert!(app.recall.notice.is_none());
        app.slots[1].index = 1;
        app.points = vec![(10., 1500., Some(0.8)), (70., 1500.5, None)];
        app.offset = 1500.;
        // Mientras el offset no se asienta no se escribe. Al cerrar, sí.
        app.sync_memory(false);
        assert!(app.recall.saved.is_none());
        app.sync_memory(true);
        assert!(app.recall.saved.is_some());
        drop(app);

        let mut app = open(&dir);
        settle(&mut app);
        assert_eq!((app.offset, app.slots[1].index), (1500., 1));
        assert_eq!(app.points.len(), 2);
        assert!(app.recall.notice.as_ref().unwrap().contains("2 puntos"));
        app.step_history(true);
        assert_eq!(app.offset, 0.);
        app.step_history(false);
        assert_eq!(app.offset, 1500.);
        // Elegir otra pista del mismo par no recupera otra vez ni borra lo guardado.
        app.reset();
        settle(&mut app);
        assert_eq!((app.offset, app.points.len()), (0., 0));
        drop(app);

        let mut app = open(&dir);
        settle(&mut app);
        assert_eq!(app.offset, 1500.);
        app.discard_recovered();
        assert_eq!((app.offset, app.points.len()), (0., 0));
        app.step_history(true);
        assert_eq!((app.offset, app.points.len()), (1500., 2));
        app.step_history(false);
        app.points.clear();
        app.sync_memory(true);
        drop(app);
        let mut app = open(&dir);
        settle(&mut app);
        assert_eq!(app.offset, 0.);
        assert!(app.recall.notice.is_none());
    }
    #[test]
    fn recuerda_si_el_veredicto_era_dudoso() {
        let dir = Dir::new("veredicto");
        let film = crate::memory::Film {
            kind: crate::memory::Kind::Fixed,
            sure: false,
            offset: Some(500.),
            text: say!("Parece offset fijo", "Looks like a fixed offset").into(),
        };
        {
            let mut app = open(&dir);
            settle(&mut app);
            app.offset = 500.;
            app.history.commit(500.);
            app.points = [20., 40., 60.].map(|t| (t, 500., Some(0.9))).to_vec();
            app.restore_film(Some(film.clone()));
            app.sync_memory(true);
        }
        let mut app = open(&dir);
        settle(&mut app);
        assert_eq!((app.offset, app.sweep_verdict()), (500., Some(&film)));
        assert!(app.verdict().doubts[0].contains("no es segura"));
        // Descartar se lo lleva y deshacerlo lo devuelve.
        app.discard_recovered();
        assert!(app.sweep_verdict().is_none());
        app.step_history(true);
        assert_eq!(app.sweep_verdict(), Some(&film));
    }
    #[test]
    fn recupera_subtitulos_y_respeta_cambios() {
        let dir = Dir::new("recuperar-subs");
        let mut app = open(&dir);
        settle(&mut app);
        app.slots[1].sub = Some(1);
        app.slots[0].sub = Some(0);
        app.offset = -300.;
        app.comparison.cuts = Some(say!("El offset cambia: …", "The offset changes: …"));
        app.sync_memory(true);
        drop(app);
        let mut app = open(&dir);
        settle(&mut app);
        assert_eq!(app.slots.each_ref().map(|s| s.sub), [Some(0), Some(1)]);
        assert_eq!(app.offset, -300.);
        assert!(app.comparison.cuts.is_some());
        drop(app);
        // Si se movió B antes de que llegue lo guardado, no se pisa.
        let mut app = open(&dir);
        app.offset = 40.;
        settle(&mut app);
        assert_eq!((app.offset, app.slots[1].sub), (40., None));
        drop(app);
        // Cerrar antes de que responda la consulta también guarda lo hecho.
        let mut app = open(&dir);
        app.offset = 77.;
        app.sync_memory(true);
        drop(app);
        let mut app = open(&dir);
        settle(&mut app);
        assert_eq!(app.offset, 77.);
        drop(app);
        // Otro contenido en la misma ruta es otro archivo.
        std::fs::write(dir.0.join("b.mkv"), "otro contenido").unwrap();
        let mut app = open(&dir);
        settle(&mut app);
        assert_eq!(app.offset, 0.);
    }
}
