// Colores de los dos temas y el tema elegido, que se recuerda entre sesiones.
use super::*;
use crate::{
    lang::{Lang, t},
    settings::Settings,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Palette {
    dark: bool,
    /// Lo de A, el botón principal y lo que salió bien.
    pub a: Color32,
    /// Lo de B y los avisos.
    pub b: Color32,
    pub error: Color32,
    /// Texto sobre el botón principal, la etiqueta del cursor y los bloques de subtítulos.
    pub on_main: Color32,
    /// Fondo de los carriles y del recuadro de video sin imagen.
    pub lane: Color32,
    /// Líneas y cursor sobre el carril.
    pub ink: Color32,
    /// Texto sobre el carril.
    pub muted: Color32,
    /// Rayado del audio pendiente.
    pub stripes: [Color32; 2],
    /// Fuera de la pista, en el espectrograma.
    pub outside: Color32,
    /// Opacidad de los bloques de subtítulos.
    pub block: f32,
    // Del silencio a lo más fuerte.
    spectrum: [[f32; 3]; 8],
}
pub(super) const DARK: Palette = Palette {
    dark: true,
    a: Color32::from_rgb(101, 225, 215),
    b: Color32::from_rgb(255, 192, 109),
    error: Color32::LIGHT_RED,
    on_main: Color32::BLACK,
    lane: Color32::from_rgb(13, 14, 21),
    ink: Color32::WHITE,
    muted: Color32::LIGHT_GRAY,
    stripes: [Color32::from_rgb(65, 76, 94), Color32::from_rgb(25, 31, 44)],
    outside: Color32::BLACK,
    block: 0.78,
    // Magma.
    spectrum: [
        [6., 5., 18.],
        [38., 16., 78.],
        [95., 24., 126.],
        [155., 45., 120.],
        [214., 68., 87.],
        [250., 132., 65.],
        [254., 204., 101.],
        [252., 254., 193.],
    ],
};
pub(super) const LIGHT: Palette = Palette {
    dark: false,
    a: Color32::from_rgb(0, 115, 107),
    b: Color32::from_rgb(156, 82, 0),
    error: Color32::from_rgb(180, 30, 30),
    on_main: Color32::WHITE,
    lane: Color32::from_rgb(238, 240, 245),
    ink: Color32::BLACK,
    muted: Color32::from_rgb(80, 82, 92),
    stripes: [
        Color32::from_rgb(196, 204, 217),
        Color32::from_rgb(222, 227, 235),
    ],
    outside: Color32::from_rgb(238, 240, 245),
    block: 0.9,
    // En cada tramo algún canal baja más de un nivel por paso: nunca se repite un tono.
    spectrum: [
        [238., 240., 245.],
        [238., 216., 204.],
        [232., 178., 166.],
        [216., 140., 150.],
        [186., 100., 143.],
        [142., 62., 138.],
        [90., 34., 110.],
        [24., 8., 42.],
    ],
};
impl Palette {
    pub fn new(dark: bool) -> Self {
        if dark { DARK } else { LIGHT }
    }
    /// Color del carril A (0) o B (1).
    pub fn side(&self, i: usize) -> Color32 {
        if i == 0 { self.a } else { self.b }
    }
    /// `ink` translúcido.
    pub fn faint(&self, alpha: u8) -> Color32 {
        if self.dark {
            Color32::from_white_alpha(alpha)
        } else {
            Color32::from_black_alpha(alpha)
        }
    }
    pub fn level(&self, v: usize) -> Color32 {
        let stops = self.spectrum;
        let t = v as f32 * 7. / 255.;
        let j = (t as usize).min(6);
        let channel =
            |k: usize| (stops[j][k] + (stops[j + 1][k] - stops[j][k]) * (t - j as f32)) as u8;
        Color32::from_rgb(channel(0), channel(1), channel(2))
    }
}
/// La paleta del tema activo.
pub(super) fn palette(ui: &Ui) -> Palette {
    Palette::new(ui.visuals().dark_mode)
}

fn light() -> Visuals {
    let mut v = Visuals::light();
    // Los tonos de egui para esto no llegan a leerse bien sobre fondo claro.
    v.weak_text_color = Some(Color32::from_gray(100));
    v.hyperlink_color = Color32::from_rgb(0, 95, 170);
    // Sin borde, una casilla vacía o un campo de texto se pierden contra el fondo.
    v.widgets.inactive.bg_stroke = Stroke::new(1., Color32::from_gray(160));
    v
}
pub(super) fn install(ctx: &Context, dark: bool) {
    ctx.set_visuals_of(Theme::Light, light());
    ctx.set_theme(if dark { Theme::Dark } else { Theme::Light });
}

/// Ancho del botón: en él caben los dos textos.
pub(super) const WIDTH: f32 = 110.;

/// Tema e idioma elegidos.
#[derive(Default)]
pub(super) struct Choice {
    pub settings: Settings,
    // Tema que ya tiene la barra de título.
    native: Option<bool>,
}
impl Choice {
    pub fn open() -> Self {
        Self {
            settings: Settings::open(),
            native: None,
        }
    }
    fn toggle(&mut self, ctx: &Context) {
        self.settings.dark = !self.settings.dark;
        install(ctx, self.settings.dark);
        ctx.request_repaint();
        self.settings.save();
    }
    /// Pie del panel: idioma a la izquierda; a la derecha, la versión y GitHub.
    pub fn foot(&mut self, ui: &mut Ui) {
        let now = self.settings.lang;
        let mut lang = now;
        ComboBox::from_id_salt("idioma")
            .width(WIDTH)
            .selected_text(now.name())
            .show_ui(ui, |ui| {
                for l in Lang::ALL {
                    ui.selectable_value(&mut lang, l, l.name());
                }
            })
            .response
            .on_hover_text("Idioma / Language");
        if lang != now {
            self.settings.speak(lang);
            ui.ctx().request_repaint();
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            github(ui);
            ui.weak(RichText::new(VERSION).small());
        });
    }
    /// La barra de título sigue al tema. En oscuro el fondo es el de siempre.
    pub fn sync(&mut self, ui: &Ui) {
        if self.native != Some(self.settings.dark) {
            self.native = Some(self.settings.dark);
            let theme = if self.settings.dark {
                SystemTheme::Dark
            } else {
                SystemTheme::Light
            };
            ui.ctx().send_viewport_cmd(ViewportCommand::SetTheme(theme));
        }
        let v = ui.visuals();
        if !v.dark_mode {
            let all = ui.ctx().content_rect();
            ui.painter().rect_filled(all, 0., v.panel_fill);
        }
    }
    /// Dice a qué tema cambia.
    pub fn button(&mut self, ui: &mut Ui) {
        let name = if self.settings.dark {
            t!("Modo claro", "Light mode")
        } else {
            t!("Modo oscuro", "Dark mode")
        };
        if fixed(ui, WIDTH, Button::new(name)).clicked() {
            self.toggle(ui.ctx());
        }
    }
}

pub(super) const VERSION: &str = concat!("v", env!("CARGO_PKG_VERSION"));
const GITHUB: &str = "https://github.com/siriusgoldsmith";
fn github(ui: &mut Ui) {
    ui.hyperlink_to("GitHub", GITHUB).on_hover_text(GITHUB);
}
/// Abre en el navegador el link pulsado. La feature `links` de eframe haría lo mismo con 28
/// paquetes más.
pub(super) fn follow_links(ctx: &Context) {
    let mut urls = vec![];
    ctx.output_mut(|o| {
        o.commands.retain(|c| match c {
            OutputCommand::OpenUrl(u) => {
                urls.push(u.url.clone());
                false
            }
            _ => true,
        })
    });
    for url in urls {
        browse(&url);
    }
}
fn browse(url: &str) {
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        lang::{self, say},
        ui::tests::{opened, still, texts},
    };
    use eframe::egui::Event as Input;

    fn luminance(c: Color32) -> f32 {
        let [r, g, b] = [c.r(), c.g(), c.b()].map(|v| {
            let v = v as f32 / 255.;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }
    fn contrast(x: Color32, y: Color32) -> f32 {
        let (x, y) = (luminance(x), luminance(y));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }
    // Como mezcla egui: alfa premultiplicado, sin linealizar.
    fn over(top: Color32, back: Color32) -> Color32 {
        let rest = 1. - top.a() as f32 / 255.;
        let mix = |t: u8, b: u8| (t as f32 + b as f32 * rest).round().min(255.) as u8;
        Color32::from_rgb(
            mix(top.r(), back.r()),
            mix(top.g(), back.g()),
            mix(top.b(), back.b()),
        )
    }
    #[test]
    fn contraste() {
        for (p, v) in [(DARK, Visuals::dark()), (LIGHT, light())] {
            let check = |name: &str, text, back| {
                let c = contrast(text, back);
                assert!(c >= 4.5, "{name} {c:.2} oscuro={} {back:?}", p.dark);
            };
            // Bajo la columna izquierda egui deja un gris casi negro en oscuro.
            let window = if p.dark {
                Color32::from_gray(12)
            } else {
                v.panel_fill
            };
            let plain = [window, v.panel_fill, v.window_fill, p.lane];
            let striped = plain.map(|b| over(v.faint_bg_color, b));
            for back in plain.into_iter().chain(striped) {
                for (name, c) in [("a", p.a), ("b", p.b), ("error", p.error)] {
                    check(name, c, back);
                }
                check("muted", p.muted, back);
                check("link", v.hyperlink_color, back);
                if !p.dark {
                    check("weak", v.weak_text_color(), back);
                }
            }
            check("botón", p.on_main, p.a);
            // Los bloques de subtítulos van sobre el carril o sobre el espectrograma.
            for side in [p.a, p.b] {
                for back in [p.lane, p.level(0), p.level(128), p.level(255)] {
                    let block = over(side.gamma_multiply(p.block), back);
                    check("bloque", p.on_main, block);
                }
            }
        }
        // El carril se distingue del fondo de la ventana.
        assert_ne!(LIGHT.lane, light().panel_fill);
    }
    #[test]
    fn espectro() {
        assert_eq!(LIGHT.level(0), LIGHT.lane);
        for v in 1..256 {
            let (x, y) = (LIGHT.level(v - 1), LIGHT.level(v));
            assert!(luminance(y) < luminance(x), "{v} {x:?} {y:?}");
        }
        assert!(luminance(LIGHT.level(255)) < 0.01);
        // Magma, como antes de que hubiera dos temas.
        assert_eq!(DARK.level(0), Color32::from_rgb(6, 5, 18));
        assert_eq!(DARK.level(100), Color32::from_rgb(139, 39, 121));
        assert_eq!(DARK.level(255), Color32::from_rgb(252, 254, 193));
    }
    #[test]
    fn boton_barra_de_titulo_y_link() {
        let ctx = Context::default();
        let mut app = opened(["a.mkv", "b.mkv"]);
        install(&ctx, app.look.settings.dark);
        let mut frame = |events: Vec<Input>| {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100., 680.))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| app.body(ui));
            out.textures_delta.clear();
            // egui puede mandar también el suyo: da igual si coinciden.
            let mut bar: Vec<_> = out
                .viewport_output
                .values()
                .flat_map(|v| &v.commands)
                .filter_map(|c| match c {
                    ViewportCommand::SetTheme(t) => Some(*t),
                    _ => None,
                })
                .collect();
            bar.dedup();
            let links: Vec<_> = out
                .platform_output
                .commands
                .iter()
                .filter_map(|c| match c {
                    OutputCommand::OpenUrl(u) => Some(u.url.clone()),
                    _ => None,
                })
                .collect();
            (texts(&out), bar, links)
        };
        let button = |pos, pressed| Input::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        assert_eq!(frame(vec![]).1, [SystemTheme::Light]);
        let (all, bar, _) = frame(vec![]);
        assert!(bar.is_empty());
        let at = |name: &str| all.iter().find(|t| t.text == name).unwrap().rect.center();
        let (pos, link) = (at("Modo oscuro"), at("GitHub"));
        frame(vec![Input::PointerMoved(pos), button(pos, true)]);
        let mut bars = frame(vec![button(pos, false)]).1;
        let (all, bar, _) = frame(vec![]);
        bars.extend(bar);
        bars.dedup();
        assert_eq!(bars, [SystemTheme::Dark]);
        assert!(ctx.global_style().visuals.dark_mode);
        assert!(all.iter().any(|t| t.text == "Modo claro"));
        frame(vec![Input::PointerMoved(link), button(link, true)]);
        assert_eq!(frame(vec![button(link, false)]).2, [GITHUB]);
    }
    #[test]
    fn cambiar_de_idioma_no_mueve_nada() {
        // Restaura el idioma de este hilo al terminar.
        lang::with(Lang::Es, || {
            let size = vec2(1100., 680.);
            let ctx = Context::default();
            let mut app = opened(["a.mkv", "b.mkv"]);
            install(&ctx, false);
            app.message = say!("Sin coincidencia clara", "No clear match");
            let mut frame = |events: Vec<Input>| {
                let input = RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                    events,
                    ..Default::default()
                };
                let mut out = ctx.run_ui(input, |ui| app.body(ui));
                out.textures_delta.clear();
                texts(&out)
            };
            let button = |pos, pressed| Input::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            let mut choose = |now: Lang, next: Lang| {
                for name in [now.name(), next.name()] {
                    let mut all = vec![];
                    for _ in 0..4 {
                        all = frame(vec![]);
                    }
                    let pos = all.iter().find(|t| t.text == name).unwrap().rect.center();
                    frame(vec![Input::PointerMoved(pos), button(pos, true)]);
                    frame(vec![button(pos, false)]);
                }
                // El puntero fuera, y los cuadros que tarda en cerrarse la lista.
                frame(vec![Input::PointerGone]);
                let mut all = vec![];
                for _ in 0..30 {
                    all = frame(vec![]);
                }
                assert_eq!(lang::current(), next);
                let shown = |text: &str| all.iter().any(|t| t.text == text);
                assert_eq!(shown("Sin coincidencia clara"), next == Lang::Es);
                assert_eq!(shown("No clear match"), next == Lang::En);
                assert!(shown(next.name()) && !shown(now.name()));
                still(&all, size, next.name())
            };
            let english = choose(Lang::Es, Lang::En);
            let spanish = choose(Lang::En, Lang::Es);
            assert_eq!(english.len(), spanish.len());
            for ((name, a), (_, b)) in english.iter().zip(&spanish) {
                // Los rótulos se alinean a la izquierda y los botones, al centro.
                let moved = (a.left() - b.left())
                    .abs()
                    .min((a.center().x - b.center().x).abs());
                assert!(moved < 1. && a.y_range() == b.y_range(), "{name} {a} {b}");
            }
            assert_eq!(choose(Lang::Es, Lang::En), english);
        });
    }
    #[test]
    fn el_panel_se_desplaza_sin_mover_boton_ni_link() {
        let ctx = Context::default();
        let mut app = opened(["a.mkv", "b.mkv"]);
        install(&ctx, false);
        // Tan baja que el contenido del panel no cabe.
        let mut frame = |scroll: f32| {
            let mut events = vec![Input::PointerMoved(pos2(1000., 100.))];
            if scroll != 0. {
                events.push(Input::MouseWheel {
                    unit: MouseWheelUnit::Point,
                    delta: vec2(0., scroll),
                    source: MouseWheelSource::Wheel,
                    phase: TouchPhase::Move,
                    modifiers: Modifiers::NONE,
                });
            }
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100., 200.))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| app.body(ui));
            out.textures_delta.clear();
            let all = texts(&out);
            ["Video A", "Modo oscuro", "GitHub", "1 fot. »"]
                .map(|name| all.iter().find(|t| t.text == name).map(|t| t.rect))
        };
        frame(0.);
        let before = frame(0.);
        assert!(before[..3].iter().all(Option::is_some));
        for _ in 0..20 {
            frame(-20.);
        }
        let after = frame(0.);
        assert_eq!(before[..3], after[..3]);
        assert_ne!(before[3], after[3]);
    }
}
