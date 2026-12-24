use super::*;
use crate::{
    lang::{Say, say, t},
    playback::{Backend, Loop, Movie, Output},
};
use std::time::Instant;

#[derive(Default)]
struct Screen {
    movie: Option<Movie>,
    // Posición de la línea de tiempo para la que está colocado `movie`.
    anchor: f64,
    // Abierto en pausa: su primer cuadro es la vista previa exacta del centro.
    fresh: bool,
    wanted: Option<(f64, Instant)>,
    policy: crate::playback::Presentation,
    picture: Option<(TextureHandle, f64)>,
    error: Option<Say>,
}
impl Screen {
    fn open(&mut self, slot: &Slot, v: &crate::probe::Video, at: f64, t: f64, width: usize) {
        self.movie = None;
        match Movie::open(&slot.path, v, at, width) {
            Ok(m) => {
                self.movie = Some(m);
                self.anchor = t;
                self.error = None;
            }
            Err(e) => self.error = Some(Say::of(|| format!("{e:#}"))),
        }
    }
    fn show(&mut self, ui: &mut Ui, f: crate::video::Frame) {
        let image = ColorImage::from_rgba_unmultiplied([f.w, f.h], &f.rgba);
        match &mut self.picture {
            Some((texture, pts)) if texture.size() == [f.w, f.h] => {
                texture.set(image, TextureOptions::LINEAR);
                *pts = f.pts;
            }
            _ => {
                self.picture = Some((
                    ui.ctx()
                        .load_texture("video", image, TextureOptions::LINEAR),
                    f.pts,
                ))
            }
        }
    }
}
pub(super) struct Transport {
    pub backend: Option<Box<dyn Backend>>,
    pub factory: fn(f64) -> Result<Box<dyn Backend>>,
    screens: [Screen; 2],
    mode: usize,
    volume: f32,
    pub loading: bool,
    pending: Option<Instant>,
    pub error: Say,
    // Duración del tramo que se repite y, mientras suena, dónde va el cabezal.
    pub seconds: f64,
    pub looping: Option<f64>,
}
impl Default for Transport {
    fn default() -> Self {
        Self {
            backend: None,
            factory: |t| Ok(Box::new(Output::open(t)?)),
            screens: Default::default(),
            mode: 0,
            volume: 0.65,
            loading: false,
            pending: None,
            error: Say::default(),
            seconds: 3.,
            looping: None,
        }
    }
}
impl Transport {
    // Pausar conserva el último cuadro y el decodificador: si no se mueve la
    // posición, Reproducir sigue con el mismo proceso de ffmpeg.
    pub fn stop(&mut self) {
        self.backend = None;
        for s in &mut self.screens {
            s.policy = Default::default();
            s.wanted = None;
            s.error = None;
        }
        self.pending = None;
        self.loading = false;
        self.looping = None;
    }
    pub fn playing(&self) -> bool {
        self.backend.is_some() && self.looping.is_none()
    }
    fn fail(&mut self, e: anyhow::Error) {
        self.stop();
        self.error = say!("No se pudo reproducir: {e:#}", "Could not play: {e:#}");
    }
    pub fn tick(&mut self, ctx: &Context, center: &mut f64) {
        if let Some(b) = &self.backend {
            match b.clock() {
                Ok((t, loading)) => {
                    // En bucle la vista queda quieta y se mueve el cabezal.
                    match &mut self.looping {
                        Some(head) => *head = t,
                        None => *center = t,
                    }
                    self.loading = loading;
                    ctx.request_repaint_after(Duration::from_millis(12));
                }
                Err(e) => self.fail(e),
            }
        }
    }
    pub fn preview(&mut self, ui: &mut Ui, i: usize, slot: &mut Slot, t: f64, hover: f64) {
        slot.picture_rect = None;
        let playing = self.playing();
        // El hover sobre los carriles sigue usando la captura exacta de siempre.
        if (!playing && hover != t) || slot.info.video.is_none() {
            slot.preview_at(ui, hover);
            return;
        }
        let v = slot.info.video.clone().unwrap();
        let fps = v.fps();
        let screen = &mut self.screens[i];
        let last = slot.info.duration - if fps > 0. { 1.5 / fps } else { 0. };
        let first = v.start_time.max(0.);
        if t < first || (slot.info.duration > 0. && t > last) {
            screen.movie = None;
            screen.picture = None;
            let text = outside(first, slot.info.duration);
            picture(ui, Some(&v), None, false, &text);
            return;
        }
        let width =
            (ui.available_width() * ui.ctx().pixels_per_point()).clamp(64., 1920.) as usize & !1;
        let waiting_b = i == 1 && self.pending.is_some();
        if screen.movie.as_ref().is_some_and(|m| m.width != width) {
            screen.movie = None;
        }
        if playing && !waiting_b && screen.error.is_none() {
            if screen.movie.is_none() {
                screen.open(slot, &v, t, t, width);
            }
            screen.fresh = false;
            screen.anchor = t;
            if let Some(m) = &mut screen.movie {
                let (frame, seek) = m.present(t, slot.info.duration, &mut screen.policy);
                let ended = m.ended;
                if let Some(f) = frame {
                    screen.show(ui, f);
                }
                if let Some(target) = seek {
                    screen.open(slot, &v, target, t, width);
                } else if ended && screen.picture.is_none() {
                    screen.error = Some(say!(
                        "ffmpeg no entregó cuadros de video",
                        "ffmpeg returned no video frames"
                    ));
                }
            }
        } else if !playing {
            if screen.anchor != t {
                screen.error = None;
            }
            // Un cuadro mostrado atrasado no representa la posición de pausa.
            let stale = screen
                .picture
                .as_ref()
                .is_some_and(|p| fps > 0. && (p.1 - t).abs() > 1.5 / fps);
            let placed = screen.movie.is_some() && screen.anchor == t && !(stale && !screen.fresh);
            if !placed && screen.error.is_none() {
                let since = match screen.wanted {
                    Some((w, at)) if w == t => at,
                    _ => {
                        let now = Instant::now();
                        screen.wanted = Some((t, now));
                        now
                    }
                };
                let delay = Duration::from_millis(120).saturating_sub(since.elapsed());
                if delay.is_zero() {
                    screen.open(slot, &v, t, t, width);
                    screen.fresh = true;
                    screen.wanted = None;
                } else {
                    ui.ctx().request_repaint_after(delay);
                }
            }
            if screen.fresh
                && let Some(m) = &mut screen.movie
            {
                if let Some(f) = m.prime() {
                    screen.show(ui, f);
                    screen.fresh = false;
                } else if m.ended {
                    screen.error = Some(say!(
                        "ffmpeg no entregó cuadros de video",
                        "ffmpeg returned no video frames"
                    ));
                } else {
                    ui.ctx().request_repaint_after(Duration::from_millis(15));
                }
            }
        }
        let image = screen.picture.as_ref().map(|(t, pts)| (t.id(), *pts));
        let (warn, note) = match &screen.error {
            Some(e) => (true, &**e),
            None if image.is_none() => (false, t!("Cargando…", "Loading…")),
            None => (false, ""),
        };
        slot.picture_rect = picture(ui, Some(&v), image, warn, note);
    }
}
impl App {
    fn start_audio(&mut self) -> Result<()> {
        self.play.stop();
        self.play.error.clear();
        // Solo se reutiliza un decodificador colocado exactamente donde arranca.
        for (i, s) in self.play.screens.iter_mut().enumerate() {
            if s.anchor != self.center - i as f64 * self.offset / 1000. {
                s.movie = None;
            }
        }
        anyhow::ensure!(
            !self.slots[0].info.tracks.is_empty()
                || (!self.sub_mode() && !self.slots[1].info.tracks.is_empty()),
            say!("Abre una pista de audio", "Open an audio track")
        );
        let mut backend = (self.play.factory)(self.center)?;
        backend.controls(
            if self.sub_mode() { 0 } else { self.play.mode },
            self.play.volume,
        );
        for (i, slot) in self.slots.iter().enumerate() {
            let track = slot
                .info
                .tracks
                .get(slot.index)
                .filter(|_| i == 0 || slot.sub.is_none());
            backend.replace(i, &slot.path, track, i as f64 * self.offset / 1000.)?;
        }
        self.play.backend = Some(backend);
        self.play.loading = true;
        Ok(())
    }
    fn start_loop(&mut self) -> Result<()> {
        self.play.stop();
        self.play.error.clear();
        anyhow::ensure!(
            self.audible().iter().any(Option::is_some),
            say!("Abre una pista de audio", "Open an audio track")
        );
        self.play.backend = Some((self.play.factory)(self.center)?);
        self.play.looping = Some(self.center - self.play.seconds / 2.);
        self.play.loading = true;
        self.sync_loop()
    }
    fn audible(&self) -> [Option<(&std::path::Path, &Track)>; 2] {
        [0, 1].map(|i| {
            let s = &self.slots[i];
            let t = s.info.tracks.get(s.index)?;
            (i == 0 || s.sub.is_none()).then_some((s.path.as_path(), t))
        })
    }
    fn sync_loop(&mut self) -> Result<()> {
        let mode = if self.sub_mode() { 0 } else { self.play.mode };
        let l = Loop {
            center: self.center,
            length: self.play.seconds,
            shift: self.offset / 1000.,
        };
        let Some(mut b) = self.play.backend.take() else {
            return Ok(());
        };
        b.controls(mode, self.play.volume);
        let result = b.repeat(&l, self.audible());
        self.play.backend = Some(b);
        result
    }
    fn toggle_loop(&mut self) {
        if self.play.looping.is_some() {
            self.play.stop()
        } else if let Err(e) = self.start_loop() {
            self.play.fail(e)
        }
    }
    fn toggle(&mut self) {
        if self.play.backend.is_some() {
            self.play.stop()
        } else if let Err(e) = self.start_audio() {
            self.play.fail(e)
        }
    }
    pub(super) fn transport_controls(&mut self, ui: &mut Ui) {
        let active = self.play.backend.is_some();
        let free = ui.memory(|m| m.focused().is_none());
        let key = free && ui.input(|i| i.key_pressed(Key::Space));
        let again = free && ui.input(|i| i.modifiers.is_none() && i.key_pressed(Key::R));
        line(ui, |ui| {
            let name = if active {
                t!("Pausa", "Pause")
            } else {
                t!("Reproducir", "Play")
            };
            if fixed(ui, 84., Button::new(name)).clicked() || key {
                self.toggle();
                ui.ctx().request_repaint();
            }
            let again_button = button(ui, say!("Repetir tramo", "Loop section"));
            if ui
                .add(again_button.selected(self.play.looping.is_some()))
                .on_hover_text(t!(
                    "Repite unos segundos alrededor del centro mientras ajustas B (R)",
                    "Repeats a few seconds around the center while you adjust B (R)"
                ))
                .clicked()
                || again
            {
                self.toggle_loop();
                ui.ctx().request_repaint();
            }
            let seconds = DragValue::new(&mut self.play.seconds).range(1.0..=10.);
            fixed(ui, 50., seconds.speed(0.05).max_decimals(1).suffix(" s")).on_hover_text(t!(
                "Duración del tramo que se repite",
                "Length of the looped section"
            ));
            tag(ui, say!("Suena", "Listen to"));
            let modes = [
                "A",
                "B",
                t!("A izq. + B der.", "A left + B right"),
                t!("Mezcla A+B", "Mix A+B"),
            ];
            let subs = self.sub_mode();
            cell(ui, 130., |ui| {
                ui.add_enabled_ui(!subs, |ui| {
                    ComboBox::from_id_salt("suena")
                        .width(130.)
                        .selected_text(modes[if subs { 0 } else { self.play.mode }])
                        .show_ui(ui, |ui| {
                            for (i, name) in modes.iter().enumerate() {
                                ui.selectable_value(&mut self.play.mode, i, *name);
                            }
                        });
                })
            });
            ui.add(
                Slider::new(&mut self.play.volume, 0.0..=1.0)
                    .text(t!("Volumen", "Volume"))
                    .show_value(false),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.history_buttons(ui)
            });
        });
    }
    pub(super) fn sync_transport(&mut self, old: (f64, f64, f64), now: Instant) {
        if !self.show_b {
            self.play.screens[1] = Screen::default()
        }
        if self.play.looping.is_some() {
            if let Err(e) = self.sync_loop() {
                self.play.fail(e)
            }
            return;
        }
        let Some(b) = &self.play.backend else { return };
        b.controls(
            if self.sub_mode() { 0 } else { self.play.mode },
            self.play.volume,
        );
        if old.0 != self.center || old.2 != self.span {
            if let Err(e) = self.start_audio() {
                self.play.fail(e)
            }
        } else if old.1 != self.offset {
            self.play.screens[1].movie = None;
            if self.sub_mode() {
                return;
            }
            b.hold_b();
            self.play.pending = Some(now + Duration::from_millis(150));
        } else if self.play.pending.is_some_and(|deadline| now >= deadline) {
            self.play.pending = None;
            let slot = &self.slots[1];
            if let Err(e) = self.play.backend.as_mut().unwrap().replace(
                1,
                &slot.path,
                slot.info.tracks.get(slot.index),
                self.offset / 1000.,
            ) {
                self.play.fail(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    static CALLS: Mutex<Vec<(usize, f64)>> = Mutex::new(Vec::new());
    struct Fake;
    impl Backend for Fake {
        fn clock(&self) -> Result<(f64, bool)> {
            Ok((30., false))
        }
        fn controls(&self, _: usize, _: f32) {}
        fn hold_b(&self) {}
        fn replace(
            &mut self,
            i: usize,
            _: &std::path::Path,
            _: Option<&Track>,
            shift: f64,
        ) -> Result<()> {
            CALLS.lock().unwrap().push((i, shift));
            Ok(())
        }
    }
    #[test]
    fn space_and_offset() {
        let mut app = App::default();
        app.play.factory = |_| Ok(Box::new(Fake));
        for slot in &mut app.slots {
            slot.info.tracks.push(Track::default());
        }
        let ctx = Context::default();
        let space = |app: &mut App, pressed| {
            let input = RawInput {
                events: vec![eframe::egui::Event::Key {
                    key: Key::Space,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: Default::default(),
                }],
                ..Default::default()
            };
            ctx.run_ui(input, |ui| app.transport_controls(ui))
                .textures_delta
                .clear();
        };
        space(&mut app, true);
        assert!(app.play.backend.is_some());
        space(&mut app, false);
        let now = Instant::now();
        app.offset = 500.;
        app.sync_transport((30., 0., 60.), now);
        assert_eq!(CALLS.lock().unwrap().len(), 2);
        app.sync_transport((30., 500., 60.), now + Duration::from_millis(151));
        assert_eq!(*CALLS.lock().unwrap(), [(0, 0.), (1, 0.), (1, 0.5)]);
        space(&mut app, true);
        assert!(app.play.backend.is_none());
    }
    #[test]
    fn solo_a_con_subtitulos() {
        struct SoloA;
        impl Backend for SoloA {
            fn controls(&self, mode: usize, _: f32) {
                assert_eq!(mode, 0);
            }
            fn clock(&self) -> Result<(f64, bool)> {
                Ok((30., false))
            }
            fn hold_b(&self) {
                panic!("No se debe detener A");
            }
            fn replace(
                &mut self,
                i: usize,
                _: &std::path::Path,
                t: Option<&Track>,
                _: f64,
            ) -> Result<()> {
                assert_eq!(t.is_some(), i == 0);
                Ok(())
            }
        }
        let mut app = App::default();
        app.play.mode = 3;
        app.play.factory = |_| Ok(Box::new(SoloA));
        for slot in &mut app.slots {
            slot.info.tracks.push(Track::default());
        }
        app.slots[1].sub = Some(0);
        app.start_audio().unwrap();
        app.play.factory = |_| panic!("No se debe reiniciar A");
        app.offset = 2500.;
        app.sync_transport((30., 0., 60.), Instant::now());
        assert!(app.play.pending.is_none());
        app.slots[1].select_sub(None);
        app.selection_changed(1);
        assert_eq!(app.play.mode, 3);
    }
    #[test]
    fn repetir_tramo() {
        static LOOPS: Mutex<Vec<(Loop, bool, bool)>> = Mutex::new(Vec::new());
        struct Tape;
        impl Backend for Tape {
            fn clock(&self) -> Result<(f64, bool)> {
                Ok((31.2, false))
            }
            fn controls(&self, _: usize, _: f32) {}
            fn hold_b(&self) {
                panic!("El bucle no se detiene al mover B")
            }
            fn replace(
                &mut self,
                _: usize,
                _: &std::path::Path,
                _: Option<&Track>,
                _: f64,
            ) -> Result<()> {
                panic!("El bucle no reabre ffmpeg")
            }
            fn repeat(
                &mut self,
                l: &Loop,
                f: [Option<(&std::path::Path, &Track)>; 2],
            ) -> Result<()> {
                LOOPS
                    .lock()
                    .unwrap()
                    .push((*l, f[0].is_some(), f[1].is_some()));
                Ok(())
            }
        }
        let mut app = App::default();
        app.play.factory = |_| Ok(Box::new(Tape));
        for slot in &mut app.slots {
            slot.info.tracks.push(Track::default());
        }
        let ctx = Context::default();
        let press = |app: &mut App, key| {
            let events = [true, false]
                .map(|pressed| eframe::egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: Default::default(),
                })
                .to_vec();
            let input = RawInput {
                events,
                ..Default::default()
            };
            ctx.run_ui(input, |ui| app.controls(ui))
                .textures_delta
                .clear();
        };
        press(&mut app, Key::R);
        assert!(app.play.looping.is_some() && !app.play.playing());
        // El cabezal se mueve, la vista no.
        app.play.tick(&ctx, &mut app.center);
        assert_eq!((app.play.looping, app.center), (Some(31.2), 30.));
        press(&mut app, Key::ArrowRight);
        app.offset += 499.;
        app.sync_transport((30., 0., 60.), Instant::now());
        let last = |n| LOOPS.lock().unwrap().last().copied() == n;
        let l = Loop {
            center: 30.,
            length: 3.,
            shift: 0.5,
        };
        assert!(last(Some((l, true, true))));
        assert!(app.play.pending.is_none());
        // Con subtítulos en B solo se pide A.
        app.slots[1].sub = Some(0);
        app.sync_transport((30., 500., 60.), Instant::now());
        assert!(last(Some((l, true, false))));
        press(&mut app, Key::Space);
        assert!(app.play.backend.is_none() && app.play.looping.is_none());
        press(&mut app, Key::R);
        press(&mut app, Key::R);
        assert!(app.play.backend.is_none());
    }
    // Pausa sin saltos y arranque reutilizando el decodificador cebado.
    #[test]
    #[ignore]
    fn pause_keeps_frame_and_reuses_decoder() {
        let path = std::path::PathBuf::from("testdata/V_timecode.mkv");
        let mut app = App::default();
        app.play.factory = |_| Ok(Box::new(Fake));
        app.slots[0].path = path.clone();
        app.slots[0].info = crate::probe::probe(&path).unwrap();
        app.center = 61.5;
        let ctx = Context::default();
        let frame = |app: &mut App, t: f64| {
            ctx.run_ui(Default::default(), |ui| {
                app.play.preview(ui, 0, &mut app.slots[0], t, t)
            })
            .textures_delta
            .clear();
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while app.play.screens[0].picture.is_none() {
            assert!(Instant::now() < deadline, "sin vista previa");
            frame(&mut app, 61.5);
            thread::sleep(Duration::from_millis(10));
        }
        let pts = app.play.screens[0].picture.as_ref().unwrap().1;
        assert!((pts - 61.52).abs() < 0.002, "{pts}");
        let pid = app.play.screens[0].movie.as_ref().unwrap().pid();
        app.start_audio().unwrap();
        assert_eq!(app.play.screens[0].movie.as_ref().unwrap().pid(), pid);
        let mut t = 61.5;
        for _ in 0..40 {
            t += 0.025;
            frame(&mut app, t);
            thread::sleep(Duration::from_millis(25));
        }
        let shown = app.play.screens[0].picture.as_ref().unwrap().1;
        assert!(shown > 62. && shown <= t, "{shown} {t}");
        app.play.stop();
        for _ in 0..20 {
            frame(&mut app, t);
            thread::sleep(Duration::from_millis(10));
        }
        let s = &app.play.screens[0];
        assert_eq!(s.picture.as_ref().unwrap().1, shown);
        assert_eq!(s.movie.as_ref().unwrap().pid(), pid);
    }
}
