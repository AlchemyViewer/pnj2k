//! Image quality metrics for the encoder's comparisons: PSNR, SSIM and
//! SSIMULACRA 2, and the reference an image decoded with resolution
//! levels discarded is measured against.

/// An image of interleaved 8-bit channels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Channels per pixel.
    pub channels: u8,
    /// The samples, row after row.
    pub samples: Vec<u8>,
}

impl Image {
    /// The image with `channels` channels: extra ones dropped, missing ones
    /// filled with 255 (an opaque alpha an encoder left out).
    #[must_use]
    pub fn with_channels(&self, channels: u8) -> Image {
        let (from, to) = (usize::from(self.channels), usize::from(channels));
        let mut samples = Vec::with_capacity(self.samples.len() / from * to);
        for px in self.samples.chunks_exact(from) {
            for c in 0..to {
                samples.push(px.get(c).copied().unwrap_or(255));
            }
        }
        Image {
            width: self.width,
            height: self.height,
            channels,
            samples,
        }
    }
}

/// PSNR over every channel, in dB; infinite for identical images.
///
/// # Panics
///
/// Where the two differ in shape, which would score samples of one against
/// a part of the other's.
#[must_use]
pub fn psnr(a: &Image, b: &Image) -> f64 {
    assert_eq!(
        (a.width, a.height, a.channels, a.samples.len()),
        (b.width, b.height, b.channels, b.samples.len()),
        "PSNR of images of different shapes"
    );
    let mse = a
        .samples
        .iter()
        .zip(&b.samples)
        .map(|(&x, &y)| {
            let d = f64::from(x) - f64::from(y);
            d * d
        })
        .sum::<f64>()
        / a.samples.len().max(1) as f64;
    if mse == 0.0 {
        f64::INFINITY
    } else {
        10.0 * (255.0 * 255.0 / mse).log10()
    }
}

/// Luminance, or the first channel of an image of fewer than three.
fn luma(img: &Image) -> Vec<f64> {
    let n = usize::from(img.channels);
    img.samples
        .chunks_exact(n)
        .map(|p| {
            if n >= 3 {
                0.299 * f64::from(p[0]) + 0.587 * f64::from(p[1]) + 0.114 * f64::from(p[2])
            } else {
                f64::from(p[0])
            }
        })
        .collect()
}

/// SSIM of luminance (Wang et al., IEEE TIP 2004): an 11x11 Gaussian window
/// of deviation 1.5 over every position it fits, K1 = 0.01, K2 = 0.03. `None`
/// for an image smaller than the window.
#[must_use]
pub fn ssim(a: &Image, b: &Image) -> Option<f64> {
    const R: usize = 5;
    let (w, h) = (a.width as usize, a.height as usize);
    if w < 2 * R + 1 || h < 2 * R + 1 {
        return None;
    }
    let (x, y) = (luma(a), luma(b));
    let g: Vec<f64> = (0..=2 * R)
        .map(|i| {
            let d = i as f64 - R as f64;
            (-d * d / (2.0 * 1.5 * 1.5)).exp()
        })
        .collect();
    let total: f64 = g.iter().sum();
    let g: Vec<f64> = g.iter().map(|v| v / total).collect();
    // Separable blurs of x, y, x², y² and xy, rows then columns.
    let blur = |f: &dyn Fn(usize) -> f64| -> Vec<f64> {
        let mut rows = vec![0.0; (w - 2 * R) * h];
        for yy in 0..h {
            for xx in 0..w - 2 * R {
                rows[yy * (w - 2 * R) + xx] = (0..=2 * R).map(|k| g[k] * f(yy * w + xx + k)).sum();
            }
        }
        let ow = w - 2 * R;
        let mut out = vec![0.0; ow * (h - 2 * R)];
        for yy in 0..h - 2 * R {
            for xx in 0..ow {
                out[yy * ow + xx] = (0..=2 * R).map(|k| g[k] * rows[(yy + k) * ow + xx]).sum();
            }
        }
        out
    };
    let mx = blur(&|i| x[i]);
    let my = blur(&|i| y[i]);
    let sxx = blur(&|i| x[i] * x[i]);
    let syy = blur(&|i| y[i] * y[i]);
    let sxy = blur(&|i| x[i] * y[i]);
    let (c1, c2) = ((0.01f64 * 255.0).powi(2), (0.03f64 * 255.0).powi(2));
    let mut sum = 0.0;
    for i in 0..mx.len() {
        let (ux, uy) = (mx[i], my[i]);
        let vx = sxx[i] - ux * ux;
        let vy = syy[i] - uy * uy;
        let cov = sxy[i] - ux * uy;
        sum +=
            ((2.0 * ux * uy + c1) * (2.0 * cov + c2)) / ((ux * ux + uy * uy + c1) * (vx + vy + c2));
    }
    Some(sum / mx.len() as f64)
}

/// SSIMULACRA 2 of the colour channels (grey taken as colour), as sRGB; `None`
/// for an image smaller than 8x8.
#[cfg(feature = "quality")]
#[must_use]
pub fn ssimulacra2(a: &Image, b: &Image) -> Option<f64> {
    use ssimulacra2::{ColorPrimaries, Rgb, TransferCharacteristic, compute_frame_ssimulacra2};
    if a.width < 8 || a.height < 8 {
        return None;
    }
    let rgb = |img: &Image| -> Option<Rgb> {
        let n = usize::from(img.channels);
        let px: Vec<[f32; 3]> = img
            .samples
            .chunks_exact(n)
            .map(|p| {
                let c = |i: usize| f32::from(p[if n >= 3 { i } else { 0 }]) / 255.0;
                [c(0), c(1), c(2)]
            })
            .collect();
        Rgb::new(
            px,
            img.width as usize,
            img.height as usize,
            TransferCharacteristic::SRGB,
            ColorPrimaries::BT709,
        )
        .ok()
    };
    compute_frame_ssimulacra2(rgb(a)?, rgb(b)?).ok()
}

/// What a decoder gives with `levels` resolution levels discarded, made exactly.
///
/// Each channel is its low-pass band after `levels` levels of the 9/7
/// analysis (T.800 F.4.8.2, a low-pass of unit gain), rounded and clamped.
/// An encoder's decode at that discard is measured against it.
#[must_use]
pub fn reduced(img: &Image, levels: u8) -> Image {
    let n = usize::from(img.channels);
    let (mut w, mut h) = (img.width as usize, img.height as usize);
    let mut planes: Vec<Vec<f64>> = (0..n)
        .map(|c| {
            img.samples
                .iter()
                .skip(c)
                .step_by(n)
                .map(|&v| f64::from(v))
                .collect()
        })
        .collect();
    // Keep intermediate samples in f64 through all discarded levels.
    // Rounding after each level would change the reference samples.
    for _ in 0..levels {
        let (lw, lh) = (w.div_ceil(2), h.div_ceil(2));
        for p in &mut planes {
            let mut cols = vec![0.0; w * lh];
            for x in 0..w {
                let col: Vec<f64> = (0..h).map(|y| p[y * w + x]).collect();
                for (y, v) in low_pass(&col).into_iter().enumerate() {
                    cols[y * w + x] = v;
                }
            }
            let mut next = vec![0.0; lw * lh];
            for y in 0..lh {
                let row = low_pass(&cols[y * w..(y + 1) * w]);
                next[y * lw..(y + 1) * lw].copy_from_slice(&row);
            }
            *p = next;
        }
        (w, h) = (lw, lh);
    }
    let mut samples = vec![0u8; w * h * n];
    for (c, p) in planes.iter().enumerate() {
        for (i, &v) in p.iter().enumerate() {
            samples[i * n + c] = v.round().clamp(0.0, 255.0) as u8;
        }
    }
    Image {
        width: w as u32,
        height: h as u32,
        channels: img.channels,
        samples,
    }
}

/// The low-pass half of one line's 9/7 analysis from an even position, with
/// symmetric extension; a line of one sample is itself.
fn low_pass(x: &[f64]) -> Vec<f64> {
    const ALPHA: f64 = -1.586_134_342_059_924;
    const BETA: f64 = -0.052_980_118_572_961;
    const GAMMA: f64 = 0.882_911_075_530_934;
    const DELTA: f64 = 0.443_506_852_043_971;
    const K: f64 = 1.230_174_104_914_001;
    let n = x.len();
    if n == 1 {
        return x.to_vec();
    }
    let m = 4;
    let reflect = |i: isize| -> usize {
        let period = 2 * (n as isize - 1);
        let r = i.rem_euclid(period);
        if r >= n as isize {
            (period - r) as usize
        } else {
            r as usize
        }
    };
    let mut e: Vec<f64> = (0..n + 2 * m)
        .map(|j| x[reflect(j as isize - m as isize)])
        .collect();
    let len = e.len();
    let step = |e: &mut Vec<f64>, even: bool, from: usize, c: f64| {
        for j in from..len - from {
            if ((j + m) % 2 == 0) == even {
                e[j] += c * (e[j - 1] + e[j + 1]);
            }
        }
    };
    // Each lifting step needs neighbours updated by the previous step.
    // Shrink the valid range by one at each end. Four reflected samples
    // cover all four steps.
    // Positions are relative to the line's start at index m.
    step(&mut e, false, 1, ALPHA);
    step(&mut e, true, 2, BETA);
    step(&mut e, false, 3, GAMMA);
    step(&mut e, true, 4, DELTA);
    (0..n.div_ceil(2)).map(|i| e[m + 2 * i] / K).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_constant_image_reduces_to_itself() {
        let img = Image {
            width: 13,
            height: 7,
            channels: 2,
            samples: vec![77; 13 * 7 * 2],
        };
        let r = reduced(&img, 3);
        assert_eq!((r.width, r.height), (2, 1));
        assert!(r.samples.iter().all(|&v| v == 77));
    }

    #[test]
    fn identical_images_score_perfectly() {
        let img = Image {
            width: 16,
            height: 16,
            channels: 3,
            samples: (0..16 * 16 * 3).map(|i| (i * 7 % 256) as u8).collect(),
        };
        assert_eq!(psnr(&img, &img), f64::INFINITY);
        assert!((ssim(&img, &img).unwrap() - 1.0).abs() < 1e-12);
    }

    /// Images of different shapes have no PSNR: 16 samples scored against
    /// 4 gave a number, from the 4 the two have in common over the 16.
    #[test]
    #[should_panic(expected = "PSNR of images of different shapes")]
    fn images_of_different_shapes_have_no_psnr() {
        let small = Image {
            width: 2,
            height: 2,
            channels: 1,
            samples: vec![10; 4],
        };
        let large = Image {
            width: 4,
            height: 4,
            channels: 1,
            samples: vec![0; 16],
        };
        let _ = psnr(&large, &small);
    }
}
