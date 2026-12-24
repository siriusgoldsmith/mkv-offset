use super::*;
use crate::{
    decode::BLOCK,
    lang::{say, t},
};

#[derive(Default, PartialEq, Clone, Copy)]
pub(super) enum Mode {
    #[default]
    Spectrum,
    Wave,
    Flux,
}
#[derive(Default, PartialEq, Clone, Copy)]
pub(super) struct View {
    pub mode: Mode,
    pub linear: bool,
    pub overlay: bool,
}
impl View {
    pub fn controls(&mut self, ui: &mut Ui, subs: bool) {
        tag(ui, say!("Vista", "View"));
        for (mode, name) in [
            (Mode::Spectrum, say!("Espectrograma", "Spectrogram")),
            (Mode::Wave, say!("Onda", "Waveform")),
            (Mode::Flux, say!("Transitorios", "Transients")),
        ] {
            let button = Button::selectable(self.mode == mode, &*name);
            if ui.add(button.min_size(room(ui, &name))).clicked() {
                self.mode = mode;
            }
        }
        // Siempre están: lo que no corresponde a la vista solo se desactiva.
        let wave = self.mode == Mode::Wave;
        for (linear, name) in [(false, say!("dB", "dB")), (true, say!("Lineal", "Linear"))] {
            let button = Button::selectable(wave && self.linear == linear, &*name);
            if ui
                .add_enabled(wave, button.min_size(room(ui, &name)))
                .clicked()
            {
                self.linear = linear;
            }
        }
        ui.add_enabled(
            subs || self.mode != Mode::Spectrum,
            Checkbox::new(&mut self.overlay, t!("Superponer", "Overlay")),
        );
    }
    pub fn next(&mut self) {
        self.mode = match self.mode {
            Mode::Spectrum => Mode::Wave,
            Mode::Wave => Mode::Flux,
            Mode::Flux => Mode::Spectrum,
        };
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Stats {
    sum: u64,
    lo: i16,
    hi: i16,
    flux: u16,
}
impl Stats {
    const EMPTY: Self = Self {
        sum: 0,
        lo: i16::MAX,
        hi: i16::MIN,
        flux: 0,
    };
    fn samples(pcm: &[i16]) -> Self {
        let mut s = Self::EMPTY;
        for &v in pcm {
            s.lo = s.lo.min(v);
            s.hi = s.hi.max(v);
            s.sum += (v as i32 * v as i32) as u64;
        }
        s
    }
    fn add(&mut self, b: Self) {
        self.sum += b.sum;
        self.lo = self.lo.min(b.lo);
        self.hi = self.hi.max(b.hi);
        self.flux = self.flux.max(b.flux);
    }
    fn merge(slice: &[Self]) -> Self {
        let mut s = Self::EMPTY;
        for &b in slice {
            s.add(b);
        }
        s
    }
}
fn flux(prev: &Column, col: &Column) -> u16 {
    col.iter()
        .zip(prev)
        .map(|(v, p)| v.saturating_sub(*p) as u16)
        .sum()
}

pub(super) struct Analysis {
    pub spectrum: Pyramid,
    levels: Box<[Box<[Stats]>]>,
}
impl Analysis {
    pub fn new(b: &Block) -> Self {
        let base = b
            .pcm
            .chunks(80)
            .enumerate()
            .map(|(i, pcm)| {
                let mut s = Stats::samples(pcm);
                if i > 0 {
                    s.flux = flux(&b.spec[i - 1], &b.spec[i]);
                }
                s
            })
            .collect::<Box<[_]>>();
        let mut levels = vec![base];
        while levels.last().unwrap().len() >= 4 {
            levels.push(
                levels
                    .last()
                    .unwrap()
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|group| Stats::merge(group))
                    .collect(),
            );
        }
        Self {
            spectrum: Pyramid::new(&b.spec),
            levels: levels.into_boxed_slice(),
        }
    }
    // Sin el tramo anterior, el primer flux queda a cero. Al llegar cualquiera
    // de los vecinos solo hay que reparar la rama izquierda de la pirámide.
    fn join(&mut self, prev: &Column, first: &Column) {
        let mut value = flux(prev, first);
        for level in &mut self.levels {
            level[0].flux = value;
            value = Stats::merge(&level[..level.len().min(4)]).flux;
        }
    }
    fn query(&self, mut l: usize, mut h: usize) -> Stats {
        let mut s = Stats::EMPTY;
        for level in &self.levels {
            let (a, b) = (l.div_ceil(4), h / 4);
            if a >= b {
                s.add(Stats::merge(&level[l..h]));
                break;
            }
            s.add(Stats::merge(&level[l..4 * a]));
            s.add(Stats::merge(&level[4 * b..h]));
            (l, h) = (a, b);
        }
        s
    }
}
impl Slot {
    pub(super) fn install(&mut self, i: usize, b: Arc<Block>, analysis: Analysis) {
        let a = Arc::make_mut(self.audio.as_mut().unwrap());
        a.blocks[i] = Some(b);
        self.pyramids[i] = Some(analysis);
        for k in i.max(1)..=(i + 1).min(a.blocks.len() - 1) {
            if let (Some(p), Some(prev), Some(first)) = (
                &mut self.pyramids[k],
                a.blocks[k - 1].as_ref().and_then(|b| b.spec.last()),
                a.blocks[k].as_ref().and_then(|b| b.spec.first()),
            ) {
                p.join(prev, first);
            }
        }
        self.texture = None;
        self.contour = None;
    }
}
fn amplitude(v: f32, linear: bool) -> f32 {
    if linear {
        v
    } else {
        v.signum() * (1. + v.abs().max(0.001).log10() / 3.).clamp(0., 1.)
    }
}
pub(super) fn stripe(colors: [Color32; 2], x: usize, y: usize) -> Color32 {
    colors[usize::from((x + y) % 12 >= 3)]
}
const H: usize = 256;
enum Pixel {
    Outside,
    Missing,
    Data(Stats, usize),
}
fn pixel(slot: &Slot, a: &Audio, l: usize, h: usize, wave: bool) -> Pixel {
    if l >= h {
        return Pixel::Outside;
    }
    let mut s = Stats::EMPTY;
    for k in l / BLOCK..=(h - 1) / BLOCK {
        let (Some(b), Some(p)) = (&a.blocks[k], &slot.pyramids[k]) else {
            return Pixel::Missing;
        };
        let lo = l.saturating_sub(k * BLOCK);
        let hi = (h - k * BLOCK).min(b.pcm.len());
        if lo >= hi {
            return Pixel::Missing;
        }
        if !wave {
            s.add(p.query(lo / 80, hi.div_ceil(80)));
            continue;
        }
        // Solo se lee PCM en los dos extremos parciales del píxel.
        let (start, end) = (lo.div_ceil(80), hi / 80);
        if start >= end {
            s.add(Stats::samples(&b.pcm[lo..hi]));
        } else {
            s.add(Stats::samples(&b.pcm[lo..start * 80]));
            s.add(p.query(start, end));
            s.add(Stats::samples(&b.pcm[end * 80..hi]));
        }
    }
    Pixel::Data(s, h - l)
}
// El último dice si es el tema oscuro: al cambiarlo se rehacen textura y contorno.
pub(super) type Key = (f64, f64, usize, View, bool);
pub(super) fn render(
    slot: &Slot,
    a: &Audio,
    (left, span, w, view, dark): Key,
    side: usize,
) -> (ColorImage, Option<ColorImage>) {
    let look = Palette::new(dark);
    let color = look.side(side);
    let wave = view.mode == Mode::Wave;
    let step = span * 8000. / w as f64;
    let start = (left - a.start) * 8000.;
    let at = |x: usize| start + x as f64 * step;
    let close = wave && step <= 4.;
    let columns: Vec<_> = (0..w)
        .map(|x| {
            pixel(
                slot,
                a,
                at(x) as usize,
                (at(x + 1).ceil() as usize).min(a.len),
                wave,
            )
        })
        .collect();
    let peak = columns
        .iter()
        .filter_map(|p| match p {
            Pixel::Data(s, _) => Some(s.flux),
            _ => None,
        })
        .max()
        .unwrap_or(0)
        .max(512) as f32;
    let mut image = ColorImage::filled([w, H], Color32::TRANSPARENT);
    let mut outline = view
        .overlay
        .then(|| ColorImage::filled([w, H], Color32::TRANSPARENT));
    let ghost = color.gamma_multiply(0.65);
    let y = |v: f32| ((1. - amplitude(v / 32768., view.linear)) * 127.5).round() as usize;
    let mut last = None;
    for (x, col) in columns.into_iter().enumerate() {
        let Pixel::Data(s, n) = col else {
            if matches!(col, Pixel::Missing) {
                for j in 0..H {
                    image[(x, j)] = stripe(look.stripes, x, j / 2);
                }
            }
            last = None;
            continue;
        };
        let (top, bottom) = if wave {
            (y(s.hi as f32), y(s.lo as f32))
        } else {
            (255 - (255. * s.flux as f32 / peak).round() as usize, 255)
        };
        let (prev_top, prev_bottom) = last.unwrap_or((top, bottom));
        let segment = |a: usize, b: usize| a.min(b)..=a.max(b);
        if close {
            // Interpolar también cuando varias columnas de pantalla comparten muestra.
            let t = at(x).max(0.);
            let i = t as usize;
            let first = a.pcm(i).unwrap() as f32;
            let next = a.pcm(i + 1).unwrap_or(first as i16) as f32;
            let mut from = prev_bottom;
            let mut point = |to| {
                for j in segment(from, to) {
                    image[(x, j)] = color;
                    if let Some(line) = &mut outline {
                        line[(x, j)] = ghost;
                    }
                }
                from = to;
            };
            point(y(first + (next - first) * t.fract() as f32));
            for k in i + 1..(at(x + 1).ceil() as usize).min(a.len) {
                if let Some(sample) = a.pcm(k) {
                    point(y(sample as f32));
                }
            }
            last = Some((from, from));
            continue;
        } else if wave {
            for j in top..=bottom {
                image[(x, j)] = color.gamma_multiply(0.42);
            }
            let rms = (s.sum as f32 / n as f32).sqrt();
            for j in y(rms).max(top)..=y(-rms).min(bottom) {
                image[(x, j)] = color;
            }
        } else if s.flux > 0 {
            for j in top..H {
                image[(x, j)] = color;
            }
        }
        if let Some(ref mut line) = outline {
            for j in segment(prev_top, top) {
                line[(x, j)] = ghost;
            }
            if wave {
                for j in segment(prev_bottom, bottom) {
                    line[(x, j)] = ghost;
                }
            }
        }
        last = Some((top, bottom));
    }
    (image, outline)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn block(n: usize) -> Block {
        let pcm = (0..n).map(|i| i.wrapping_mul(12347) as i16).collect();
        let spec = (0..n.div_ceil(80))
            .map(|i| std::array::from_fn(|j| (i * 193 + j * 21) as u8))
            .collect();
        Block { pcm, spec }
    }
    #[test]
    fn ranges() {
        let b = block(80 * 137 - 9);
        let p = Analysis::new(&b);
        for l in 0..b.spec.len() {
            let mut direct = Stats::EMPTY;
            for h in l + 1..=b.spec.len() {
                let mut col = Stats::samples(&b.pcm[(h - 1) * 80..(h * 80).min(b.pcm.len())]);
                if h > 1 {
                    col.flux = flux(&b.spec[h - 2], &b.spec[h - 1]);
                }
                direct.add(col);
                assert_eq!(p.query(l, h), direct);
            }
        }
    }
    #[test]
    fn isolated_hit() {
        let mut b = block(BLOCK);
        b.spec.fill([0; 128]);
        b.spec[501] = [255; 128];
        let p = Analysis::new(&b);
        let peak = (0..1000).max_by_key(|i| p.query(*i, *i + 1).flux).unwrap();
        assert_eq!(peak, 501);
        assert_eq!(p.query(0, 1000).flux, 32640);
    }
    #[test]
    fn db() {
        for sign in [-1., 1.] {
            assert_eq!(amplitude(sign, false), sign);
            for x in [0., 0.0001, 0.001] {
                assert_eq!(amplitude(x * sign, false), 0.);
            }
        }
    }
    #[test]
    fn storage() {
        let p = Analysis::new(&block(BLOCK));
        let bytes = size_of::<Analysis>() - size_of::<Pyramid>()
            + size_of_val(&*p.levels)
            + p.levels.iter().map(|l| size_of_val(&**l)).sum::<usize>();
        println!("extra bytes: {bytes}");
        assert!(bytes < 22000);
    }
    #[test]
    fn lanes() {
        let ctx = Context::default();
        let mut app = App {
            center: 10.,
            span: 20.,
            ..Default::default()
        };
        for slot in &mut app.slots {
            slot.audio = Some(Arc::new(Audio::empty(0., 20.)));
            slot.pyramids = vec![None, None];
            let b = Arc::new(block(BLOCK));
            slot.install(1, b.clone(), Analysis::new(&b));
        }
        let frame = |app: &mut App| {
            ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100., 720.))),
                    ..Default::default()
                },
                |ui| {
                    app.timeline(ui, 400.);
                },
            )
        };
        for mode in [Mode::Spectrum, Mode::Wave, Mode::Flux] {
            for overlay in [false, true] {
                app.view = View {
                    mode,
                    overlay,
                    linear: false,
                };
                let mut out = frame(&mut app);
                for slot in &app.slots {
                    let id = slot.texture.as_ref().unwrap().1.id();
                    let delta = &out.textures_delta.set[&id][0];
                    let ImageData::Color(img) = &delta.image;
                    let stripe = |x| stripe(theme::DARK.stripes, x, 0);
                    assert_eq!(img[(12, 0)], stripe(12));
                    assert_eq!(img[(16, 0)], stripe(16));
                    assert_ne!(img[(img.width() - 8, 0)], stripe(img.width() - 8));
                    assert_eq!(slot.contour.is_some(), overlay && mode != Mode::Spectrum);
                }
                out.textures_delta.clear();
                let mut cached = frame(&mut app);
                assert!(cached.textures_delta.set.is_empty());
                cached.textures_delta.clear();
            }
        }
        let ids = |app: &App| {
            app.slots
                .each_ref()
                .map(|s| s.contour.as_ref().unwrap().id())
        };
        // Cambiar de tema rehace textura y contorno de ambos carriles, una sola vez.
        let bases = |app: &App| {
            app.slots
                .each_ref()
                .map(|s| s.texture.as_ref().unwrap().1.id())
        };
        let before = (bases(&app), ids(&app));
        theme::install(&ctx, false);
        let mut out = frame(&mut app);
        for i in 0..2 {
            let (base, line) = (bases(&app)[i], ids(&app)[i]);
            assert!(base != before.0[i] && line != before.1[i]);
            let ImageData::Color(img) = &out.textures_delta.set[&base][0].image;
            assert_eq!(img[(12, 0)], theme::LIGHT.stripes[0]);
            let ImageData::Color(img) = &out.textures_delta.set[&line][0].image;
            let ghost = theme::LIGHT.side(i).gamma_multiply(0.65);
            assert!(img.pixels.contains(&ghost));
        }
        out.textures_delta.clear();
        let mut cached = frame(&mut app);
        assert!(cached.textures_delta.set.is_empty());
        cached.textures_delta.clear();
        // El espectrograma también.
        app.view.mode = Mode::Spectrum;
        frame(&mut app).textures_delta.clear();
        let light = bases(&app);
        theme::install(&ctx, true);
        frame(&mut app).textures_delta.clear();
        assert!((0..2).all(|i| bases(&app)[i] != light[i]));
        app.view.mode = Mode::Flux;
        frame(&mut app).textures_delta.clear();
        let old = ids(&app);
        app.offset = 500.;
        frame(&mut app).textures_delta.clear();
        let moved = ids(&app);
        assert_eq!(old[0], moved[0]);
        assert_ne!(old[1], moved[1]);
        let mut b = block(BLOCK);
        b.spec[999] = [0; 128];
        let analysis = Analysis::new(&b);
        app.slots[1].install(0, Arc::new(b), analysis);
        assert!(app.slots[1].pyramids[1].as_ref().unwrap().query(0, 1).flux > 0);
        frame(&mut app).textures_delta.clear();
        assert_ne!(moved[1], ids(&app)[1]);
    }
}
