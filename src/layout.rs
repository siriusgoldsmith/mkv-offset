// Medidas y celdas de la ventana. Ninguna medida depende del estado: así los controles no
// cambian de lugar.
use super::*;
use crate::lang::{self, Lang, Say, t, tf};

pub(super) const ROW: f32 = 22.;
pub(super) const GAP: f32 = 4.;
pub(super) const MARGIN: f32 = 10.;
pub(super) const VERDICT: f32 = 62.;
pub(super) const RESULTS: f32 = 3. * ROW + VERDICT + NOTE + 4. * GAP;
// Bajo la línea de tiempo: cinco filas, dos separadores y los resultados.
pub(super) const BOTTOM: f32 = 5. * ROW + 2. * LINE + RESULTS + 8. * GAP;
pub(super) const LINE: f32 = 6.;
const NOTE: f32 = 16.;

/// Zona de tamaño fijo: lo que haya dentro no mueve a los vecinos.
pub(super) fn area<R>(
    ui: &mut Ui,
    size: Vec2,
    layout: Layout,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect).layout(layout));
    child.shrink_clip_rect(rect.expand(2.));
    add(&mut child)
}
pub(super) fn cell<R>(ui: &mut Ui, width: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let size = vec2(width, ui.available_height());
    area(ui, size, Layout::left_to_right(Align::Center), add)
}
pub(super) fn line<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let size = vec2(ui.available_width(), ROW);
    area(ui, size, Layout::left_to_right(Align::Center), |ui| {
        ui.spacing_mut().interact_size.y = ROW - 2.;
        add(ui)
    })
}
pub(super) fn column<R>(ui: &mut Ui, size: Vec2, add: impl FnOnce(&mut Ui) -> R) -> R {
    area(ui, size, Layout::top_down(Align::Min), |ui| {
        ui.spacing_mut().item_spacing.y = GAP;
        add(ui)
    })
}
/// Botón o campo que mide siempre lo mismo, diga lo que diga.
pub(super) fn fixed(ui: &mut Ui, width: f32, widget: impl Widget) -> Response {
    let size = vec2(width, ui.spacing().interact_size.y);
    let layout = Layout::centered_and_justified(Direction::LeftToRight);
    area(ui, size, layout, |ui| ui.add(widget))
}
/// Ancho del texto en el idioma en que es más largo: cambiar de idioma no mueve a los vecinos.
fn widest(ui: &Ui, text: &Say, style: TextStyle) -> f32 {
    let width = |l| {
        lang::with(l, || {
            let wrap = Some(TextWrapMode::Extend);
            let g = WidgetText::from(&**text).into_galley(ui, wrap, f32::INFINITY, style.clone());
            g.size().x
        })
    };
    Lang::ALL.map(width).into_iter().fold(0., f32::max)
}
/// Tamaño mínimo de un botón con ese texto, igual en ambos idiomas.
pub(super) fn room(ui: &Ui, text: &Say) -> Vec2 {
    let pad = 2. * ui.spacing().button_padding.x;
    vec2(widest(ui, text, TextStyle::Button) + pad, 0.)
}
pub(super) fn button(ui: &Ui, text: Say) -> Button<'static> {
    Button::new(text.to_string()).min_size(room(ui, &text))
}
/// Rótulo de lo que tiene a la derecha.
pub(super) fn tag(ui: &mut Ui, text: Say) {
    let width = widest(ui, &text, TextStyle::Body);
    cell(ui, width, |ui| ui.add(Label::new(&*text).extend()));
}
/// Texto de una línea. Si no cabe, egui muestra el completo al pasar el puntero.
pub(super) fn brief(ui: &mut Ui, text: impl Into<WidgetText>) -> Response {
    ui.add(Label::new(text).truncate())
}
/// Barra de avance con el texto recortado a su ancho.
pub(super) fn bar(ui: &mut Ui, bar: ProgressBar, width: f32, text: &str) -> Response {
    let r = ui.add(bar.desired_width(width));
    // El fondo de la barra casi no se distingue del de la ventana.
    let edge = ui.visuals().widgets.noninteractive.bg_stroke;
    ui.painter()
        .rect_stroke(r.rect, r.rect.height() / 2., edge, StrokeKind::Inside);
    let wrap = Some(TextWrapMode::Truncate);
    let g = WidgetText::from(text).into_galley(ui, wrap, width - 12., TextStyle::Body);
    let pos = r.rect.center() - g.size() / 2.;
    ui.painter().galley(pos, g, palette(ui).ink);
    r.on_hover_text(text)
}
pub(super) fn rule(ui: &mut Ui) {
    ui.add(Separator::default().spacing(LINE));
}
/// Nota y comandos con Copiar, siempre a la misma altura.
pub(super) fn command_list(ui: &mut Ui, note: &str, commands: Vec<String>) {
    let size = vec2(ui.available_width(), NOTE);
    area(ui, size, Layout::left_to_right(Align::Center), |ui| {
        brief(ui, RichText::new(note).size(12.).weak())
    });
    for cmd in commands {
        line(ui, |ui| {
            if ui.button(t!("Copiar", "Copy")).clicked() {
                ui.ctx().copy_text(cmd.clone())
            }
            brief(ui, RichText::new(cmd).monospace())
        });
    }
}
pub(super) fn outside(first: f64, last: f64) -> String {
    let (first, last) = (timestamp(first), timestamp(last));
    tf!(
        "Fuera del video ({first} – {last})",
        "Outside the video ({first} – {last})"
    )
}
/// Recuadro con la proporción del video, haya imagen o no, y una línea fija debajo.
/// El aviso va dentro: al centro o, con imagen, arriba y con los mismos colores en ambos temas.
/// Devuelve dónde quedó la imagen.
pub(super) fn picture(
    ui: &mut Ui,
    video: Option<&crate::probe::Video>,
    image: Option<(TextureId, f64)>,
    warn: bool,
    note: &str,
) -> Option<Rect> {
    let ratio = video
        .map(|v| {
            let (n, d) = v.sample_aspect_ratio;
            v.width as f32 * n as f32 / (v.height as f32 * d as f32)
        })
        .filter(|r| r.is_finite() && *r > 0.)
        .unwrap_or(16. / 9.);
    let width = ui.available_width();
    let (rect, r) = ui.allocate_exact_size(vec2(width, width / ratio), Sense::hover());
    let p = ui.painter_at(rect);
    let look = if image.is_some() {
        theme::DARK
    } else {
        palette(ui)
    };
    let color = if warn { look.b } else { look.muted };
    if let Some((id, _)) = image {
        let uv = Rect::from_min_max(Pos2::ZERO, pos2(1., 1.));
        p.image(id, rect, uv, Color32::WHITE);
        if !note.is_empty() {
            let font = FontId::proportional(13.);
            let mut job =
                eframe::egui::text::LayoutJob::simple_singleline(note.to_owned(), font, color);
            job.wrap = eframe::egui::text::TextWrapping::truncate_at_width(width - 16.);
            let g = p.layout_job(job);
            let back = Rect::from_min_size(rect.min, g.size() + vec2(16., 8.));
            p.rect_filled(back, 0., Color32::from_black_alpha(180));
            p.galley(rect.min + vec2(8., 4.), g, color);
            r.on_hover_text(note);
        }
    } else {
        p.rect_filled(rect, 3., look.lane);
        let font = FontId::proportional(14.);
        let mut job =
            eframe::egui::text::LayoutJob::simple(note.to_owned(), font, color, width - 16.);
        job.halign = Align::Center;
        let g = p.layout_job(job);
        p.galley(rect.center() - vec2(0., g.size().y / 2.), g, color);
        if !note.is_empty() {
            r.on_hover_text(note);
        }
    }
    line(ui, |ui| {
        if let (Some(v), Some((_, pts))) = (video, image) {
            let fps = v.fps();
            let mut caption = timestamp(pts);
            if fps > 0. {
                let n = ((pts - v.start_time) * fps).round() as i64;
                caption.push_str(&tf!(" · fot. ≈ {n}", " · frame ≈ {n}"));
            }
            brief(ui, RichText::new(caption).monospace()).on_hover_text(format!(
                "#{} · {} · {}×{} · {:.3} fps",
                v.index, v.codec, v.width, v.height, fps
            ));
        }
    });
    image.map(|_| rect)
}
