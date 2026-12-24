//! Decide si lo medido basta para crear el MKV: qué lo impide, qué hay que confirmar.
use super::Sync;
use crate::{
    align::Fit,
    cuts,
    lang::{Say, say, tf},
};

/// Menos que esto no se nota al ver la película.
const SLACK: f64 = 40.;
pub struct Measured<'a> {
    pub offset: f64,
    /// Del offset actual, si salió de una medición, y si es poca para cómo se midió.
    pub confidence: Option<f64>,
    pub weak: bool,
    pub points: &'a [(f64, f64, Option<f64>)],
    /// Los que cuentan para la velocidad, con su ajuste.
    pub fitted: &'a [(f64, f64)],
    pub fit: Option<Fit>,
    /// B se mide con subtítulos: los puntos bailan unas décimas sin que haya deriva.
    pub subs: bool,
    pub steady: bool,
    /// Se midió la película entera, o un subtítulo contra otro, que también la usa entera.
    pub whole: bool,
    /// «Medir toda la película» no llegó a un resultado seguro.
    pub unsure: bool,
    pub measuring: bool,
    /// Ya se sabe que hay cortes.
    pub cuts: bool,
    pub searching: bool,
    /// La búsqueda de cortes ya comprobó que es velocidad.
    pub drift: bool,
    pub duration: f64,
    pub fps: [Option<f64>; 2],
}
#[derive(Debug)]
pub struct Verdict {
    pub sync: Sync,
    pub block: Option<Say>,
    /// Hay que confirmarlas antes de crear.
    pub doubts: Vec<Say>,
    pub note: Option<Say>,
}
/// Confianza por debajo de la cual una medición no se da por buena.
pub fn low(subs: bool) -> f64 {
    if subs { 0.35 } else { cuts::LOW }
}
pub fn judge(m: &Measured) -> Verdict {
    let mut v = Verdict {
        sync: Sync {
            ms: m.offset.round() as i64,
            ratio: None,
        },
        block: None,
        doubts: vec![],
        note: None,
    };
    let block = |v: Verdict, text: Say| Verdict {
        block: Some(text),
        ..v
    };
    if m.cuts {
        return block(
            v,
            say!(
                "Con cortes no se puede crear: un solo offset dejaría una parte mal sincronizada.",
                "Can't create with cuts: a single offset would leave part of it out of sync."
            ),
        );
    }
    if m.measuring {
        return block(
            v,
            say!(
                "Se está midiendo toda la película. Espera el resultado.",
                "Measuring the whole movie. Wait for the result."
            ),
        );
    }
    if m.searching {
        return block(
            v,
            say!(
                "Se está buscando dónde cambia el offset. Espera el resultado.",
                "Finding where the offset changes. Wait for the result."
            ),
        );
    }
    if !m.subs && !m.drift && cuts::jumps(m.points) {
        return block(
            v,
            say!(
                "Los puntos medidos no coinciden: puede haber un corte. Busca el corte o borra los puntos equivocados.",
                "The measured points don't agree: there may be a cut. Find the cut or delete the wrong points."
            ),
        );
    }
    if m.unsure {
        v.doubts.push(say!(
            "La medición de toda la película no es segura: compruébala a oído en varias partes.",
            "The whole-movie measurement is not certain: check it by ear in several places."
        ));
    }
    if let Some(f) = m.fit
        && !m.steady
        && !(f.residual < 5. && (f.r - 1.).abs() < 1e-5)
    {
        let limit = low(m.subs);
        if m.points.iter().all(|p| p.2.is_some_and(|c| c < limit)) {
            v.doubts.push(say!(
                "Los puntos medidos tienen poca confianza.",
                "The measured points have low confidence."
            ));
        }
        // Lo que se correría el audio en los extremos si se usara un solo offset.
        let error = [0., m.duration]
            .map(|t| (t * 1000. * (1. - 1. / f.r) + f.d_ms / f.r - m.offset).abs())
            .into_iter()
            .fold(f.residual, f64::max);
        if error < SLACK {
            v.doubts.push(say!(
"Los puntos medidos difieren un poco: en los extremos puede quedar hasta {error:.0} ms corrido.",
"The measured points differ slightly: the start or end may be off by up to {error:.0} ms."
));
            return v;
        }
        // Una diferencia menor que el error de medir no demuestra otra velocidad.
        let (lo, hi) = m
            .fitted
            .iter()
            .fold((f64::MAX, f64::MIN), |(l, h), p| (l.min(p.1), h.max(p.1)));
        if hi - lo < if m.subs { 300. } else { 20. } {
            v.doubts.push(say!(
"Los puntos medidos difieren un poco y están muy cerca entre sí para saber si B va a otra velocidad. Fija otro punto lejos de ellos.",
"The measured points differ slightly and are too close together to tell if B runs at a different speed. Add another point far from them."
));
            return v;
        }
        let (o, p) = f.fraction();
        let slope = o as f64 / p as f64 - 1.;
        // Con la razón exacta, el desfase se vuelve a ajustar a los puntos.
        let rest: Vec<_> = m
            .fitted
            .iter()
            .map(|&(a, d)| d - slope * (a * 1000. - d))
            .collect();
        let d = rest.iter().sum::<f64>() / rest.len().max(1) as f64;
        let residual = rest.iter().map(|x| (x - d).abs()).fold(0., f64::max);
        if residual >= if m.subs { 300. } else { SLACK } || m.subs && f.suggested_ratio.is_none() {
            return block(
                v,
                say!(
                    "Los puntos medidos no siguen una velocidad conocida: puede haber un corte. Mide de nuevo o borra los puntos equivocados.",
                    "The measured points don't match a known speed: there may be a cut. Measure again or delete the wrong points."
                ),
            );
        }
        v.sync = Sync {
            ms: d.round() as i64,
            ratio: Some((o, p)),
        };
        if f.suggested_ratio.is_none() {
            v.doubts.push(say!(
"La diferencia de velocidad no es de las conocidas: se estimó a partir de tus puntos.",
"The speed difference is not a known one: it was estimated from your points."
));
        }
        return v;
    }
    let limit = low(m.subs);
    let firm = |c: Option<f64>| c.is_none_or(|c| c >= limit);
    let near = if m.subs { 300. } else { SLACK };
    let mut good = m.points.iter().filter(|p| firm(p.2)).peekable();
    let some = good.peek().is_some();
    let agrees = good.any(|p| (p.1 - m.offset).abs() < near);
    if !agrees {
        if let Some(c) = m.confidence.filter(|_| m.weak) {
            v.doubts.push(say!(
                "La medición tiene poca confianza ({:.1} %): el offset puede estar equivocado.",
                "The measurement has low confidence ({:.1}%): the offset may be wrong.",
                c * 100.
            ));
        } else if some {
            v.doubts.push(say!(
                "El offset actual ({:+.0} ms) no coincide con los puntos que fijaste.",
                "The current offset ({:+.0} ms) doesn't match the points you added.",
                m.offset
            ));
        } else if m.confidence.is_none() && !m.points.is_empty() {
            v.doubts.push(say!(
                "Los puntos medidos tienen poca confianza.",
                "The measured points have low confidence."
            ));
        } else if m.confidence.is_none() && m.offset == 0. {
            v.doubts.push(say!(
                "No hay ninguna medición: B se agregaría sin moverla.",
                "Nothing has been measured: B would be added without moving it."
            ));
        } else if m.confidence.is_none() {
            v.doubts.push(say!(
"Este offset se ajustó a mano o se recuperó de otro día: no se sabe cuánta confianza tiene. Compruébalo a oído o con Auto-alinear.",
"This offset was set by hand or restored from an earlier session: its confidence is unknown. Check it by ear or with Auto-align."
));
        }
    }
    if m.fit.is_none() && !m.whole {
        if let [Some(a), Some(b)] = m.fps
            && let Some(q) = speed(a, b)
        {
            v.doubts.push(say!(
"A va a {a:.3} fotogramas por segundo y B a {b:.3}: pueden tener velocidad distinta ({q}). Fija dos puntos separados para comprobarlo.",
"A runs at {a:.3} frames per second and B at {b:.3}: their speeds may differ ({q}). Add two points far apart to check."
));
        } else if v.doubts.is_empty() {
            v.note = Some(say!(
                "Medido en un solo lugar. Para descartar cortes o velocidad distinta, fija otro punto lejos de este.",
                "Measured in one place only. To rule out cuts or a different speed, add another point far from this one."
            ));
        }
    }
    v
}
/// Razón conocida entre los fotogramas por segundo de A y B, si no son iguales.
fn speed(a: f64, b: f64) -> Option<&'static str> {
    if a <= 0. || b <= 0. {
        return None;
    }
    [
        ("25/23.976", 25025. / 24000.),
        ("24/23.976", 1.001),
        ("25/24", 25. / 24.),
    ]
    .into_iter()
    .find(|(_, r)| [a / b, b / a].iter().any(|q| (q - r).abs() < 0.0002))
    .map(|x| x.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    type Point = (f64, f64, Option<f64>);
    fn base<'a>(offset: f64, points: &'a [Point], fitted: &'a [(f64, f64)]) -> Measured<'a> {
        Measured {
            offset,
            confidence: None,
            weak: false,
            points,
            fitted,
            fit: crate::align::drift_fit(fitted),
            subs: false,
            steady: false,
            whole: false,
            unsure: false,
            measuring: false,
            cuts: false,
            searching: false,
            drift: false,
            duration: 7200.,
            fps: [None; 2],
        }
    }
    fn run(offset: f64, points: &[Point]) -> Verdict {
        judge(&base(offset, points, &cuts::fitted(points)))
    }
    #[test]
    fn offset_fijo() {
        let v = run(-800.6, &[(60., -800.4, Some(0.9)), (6000., -800.8, None)]);
        assert_eq!((v.sync.ms, v.sync.ratio), (-801, None));
        assert!(v.block.is_none() && v.doubts.is_empty() && v.note.is_none());
        // Una sola medición buena se acepta, con una nota.
        let mut m = base(2500., &[], &[]);
        m.confidence = Some(0.8);
        let v = judge(&m);
        assert!(v.block.is_none() && v.doubts.is_empty() && v.note.is_some());
        // A mano o recuperado, sin puntos: no se sabe si es bueno.
        assert!(judge(&base(2500., &[], &[])).doubts[0].contains("a mano"));
    }
    #[test]
    fn sin_medicion_fiable() {
        assert!(run(0., &[]).doubts[0].contains("ninguna medición"));
        let mut m = base(300., &[], &[]);
        m.confidence = Some(0.05);
        m.weak = true;
        assert!(judge(&m).doubts[0].contains("poca confianza"));
        assert!(run(300., &[(60., 300., Some(0.05))]).doubts[0].contains("poca confianza"));
        assert!(run(900., &[(60., 300., Some(0.9))]).doubts[0].contains("no coincide"));
        // Un 0 bien medido no necesita confirmación.
        m = base(0., &[], &[]);
        m.confidence = Some(0.9);
        assert!(judge(&m).doubts.is_empty());
    }
    #[test]
    fn toda_la_pelicula() {
        let points = [(60., 500., Some(0.9)), (3000., 525., Some(0.9))];
        let mut m = base(500., &points, &[]);
        m.whole = true;
        let v = judge(&m);
        assert!(v.block.is_none() && v.doubts.is_empty() && v.note.is_none());
        m.unsure = true;
        assert!(judge(&m).doubts[0].contains("no es segura"));
        m.measuring = true;
        assert!(judge(&m).block.unwrap().contains("midiendo"));
    }
    #[test]
    fn cortes() {
        let jump = [(20., 2000., Some(0.9)), (280., 5000., Some(0.9))];
        assert!(run(2000., &jump).block.is_some());
        let mut m = base(2000., &[], &[]);
        m.cuts = true;
        assert!(judge(&m).block.unwrap().contains("Con cortes"));
        m = base(2000., &[], &[]);
        m.searching = true;
        assert!(judge(&m).block.is_some());
        // Entre subtítulos, un salto sin velocidad conocida tampoco sirve.
        let fitted = [(20., 2000.), (280., 5000.)];
        m = base(2000., &jump, &fitted);
        m.subs = true;
        assert!(judge(&m).block.is_some());
    }
    #[test]
    fn velocidad() {
        let pal = [(30., 928.8), (150., 5843.9), (270., 10758.9)].map(|(t, d)| (t, d, Some(0.9)));
        let v = run(5843.9, &pal);
        assert!(v.block.is_none() && v.doubts.is_empty());
        assert_eq!((v.sync.ms, v.sync.ratio), (-313, Some((25025, 24000))));
        // Pocos milisegundos no son velocidad: se avisa y se usa el offset.
        let few = [(60., 2500.), (3000., 2512.), (6000., 2500.)].map(|(t, d)| (t, d, Some(0.9)));
        let near = [(60., 2500.), (120., 2501.)].map(|(t, d)| (t, d, Some(0.9)));
        for points in [&few[..], &near] {
            let v = run(2503., points);
            assert_eq!((v.sync.ms, v.sync.ratio), (2503, None));
            assert!(v.block.is_none() && v.doubts.len() == 1, "{v:?}");
        }
        // Contra la voz, 120 ms en dos minutos parecen 24/23.976 y son error de medida.
        let points = [(600., 2000., Some(0.9)), (720., 2120., Some(0.9))];
        let fitted = [(600., 2000.), (720., 2120.)];
        let mut m = base(2000., &points, &fitted);
        m.subs = true;
        let v = judge(&m);
        assert!(v.sync.ratio.is_none() && v.doubts.len() == 1);
        // Velocidad conocida, pero con puntos poco fiables.
        let weak = pal.map(|p| (p.0, p.1, Some(0.05)));
        assert!(run(5843.9, &weak).doubts[0].contains("poca confianza"));
        let mut m = base(500., &[], &[]);
        m.confidence = Some(0.9);
        m.fps = [Some(24000. / 1001.), Some(25.)];
        assert!(judge(&m).doubts[0].contains("25/23.976"));
    }
}
