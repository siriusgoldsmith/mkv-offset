use crate::{decode::Progress, lang::say};
use anyhow::{Result, ensure};
use num_complex::Complex32 as C;
use rayon::prelude::*;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

// FFT radix-2. La inversa se deja sin escalar.
pub struct Plan {
    roots: Vec<C>,
    swap: Vec<(usize, usize)>,
}
impl Plan {
    pub fn new(n: usize) -> Self {
        assert!(n.is_power_of_two() && n > 1);
        Self {
            roots: (0..n / 2)
                .map(|i| C::from_polar(1., -std::f32::consts::TAU * i as f32 / n as f32))
                .collect(),
            swap: (0..n)
                .filter_map(|i| {
                    let j = i.reverse_bits() >> (usize::BITS - n.ilog2());
                    (j > i).then_some((i, j))
                })
                .collect(),
        }
    }
    pub fn run(&self, x: &mut [C], inverse: bool) {
        for &(i, j) in &self.swap {
            x.swap(i, j)
        }
        let mut size = 2;
        while size <= x.len() {
            let step = x.len() / size;
            for chunk in x.chunks_exact_mut(size) {
                let (a, b) = chunk.split_at_mut(size / 2);
                for (i, (l, r)) in a.iter_mut().zip(b).enumerate() {
                    let w = self.roots[i * step];
                    let v = *r * if inverse { w.conj() } else { w };
                    *r = *l - v;
                    *l += v;
                }
            }
            size *= 2;
        }
    }
}
pub fn compute(pcm: &[i16], p: &Progress) -> Result<Vec<[u8; 128]>> {
    let plan = Plan::new(1024);
    let hann: [f32; 1024] =
        std::array::from_fn(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / 1023.).cos());
    let bin = |i: usize| (6.4 * 80_f32.powf(i as f32 / 128.)).round() as usize;
    let bands: [_; 128] = std::array::from_fn(|i| bin(i)..bin(i + 1).max(bin(i) + 1));
    let count = pcm.len().div_ceil(80);
    let done = AtomicUsize::new(0);
    let mut spec = vec![[0; 128]; count];
    spec.par_iter_mut()
        .enumerate()
        .try_for_each(|(i, col)| -> Result<()> {
            ensure!(!p.cancel.load(Relaxed), say!("Cancelado", "Cancelled"));
            let mut x: [C; 1024] = std::array::from_fn(|j| {
                C::new(
                    hann[j]
                        * pcm
                            .get((80 * i + j).wrapping_sub(512))
                            .copied()
                            .unwrap_or(0) as f32,
                    0.,
                )
            });
            plan.run(&mut x, false);
            for (b, r) in col.iter_mut().zip(&bands) {
                let power = x[r.clone()].iter().map(|v| v.norm_sqr()).fold(0., f32::max);
                *b = (power.log10() * 17.) as u8;
            }
            let n = done.fetch_add(1, Relaxed);
            if n.is_multiple_of(128) {
                p.percent.fetch_max(50 + n * 49 / count, Relaxed);
            }
            Ok(())
        })?;
    // Referencia fija para que el contraste no dependa del orden de carga.
    let peak = 230_f32;
    spec.par_iter_mut().for_each(|col| {
        for v in col {
            *v = (255. - (peak - *v as f32) * 1.8).max(0.) as u8
        }
    });
    p.percent.store(100, Relaxed);
    Ok(spec)
}
