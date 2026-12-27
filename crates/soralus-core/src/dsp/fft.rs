//! Pure-Rust iterative radix-2 Cooley-Tukey FFT/IFFT and spectral window utilities.

use std::f32::consts::TAU;
use std::ops::{Add, Mul, Sub};

/// Single-precision complex number for spectral processing.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Complex32 {
    pub re: f32,
    pub im: f32,
}

impl Complex32 {
    pub const ZERO: Self = Self { re: 0.0, im: 0.0 };

    #[must_use]
    #[inline]
    pub const fn new(re: f32, im: f32) -> Self {
        Self { re, im }
    }

    #[must_use]
    #[inline]
    pub fn from_polar(r: f32, theta: f32) -> Self {
        let (s, c) = theta.sin_cos();
        Self {
            re: r * c,
            im: r * s,
        }
    }

    #[must_use]
    #[inline]
    pub fn norm_sq(self) -> f32 {
        self.re * self.re + self.im * self.im
    }

    #[must_use]
    #[inline]
    pub fn norm(self) -> f32 {
        self.norm_sq().sqrt()
    }

    #[must_use]
    #[inline]
    pub fn arg(self) -> f32 {
        self.im.atan2(self.re)
    }

    #[must_use]
    #[inline]
    pub const fn conj(self) -> Self {
        Self {
            re: self.re,
            im: -self.im,
        }
    }
}

impl Add for Complex32 {
    type Output = Self;

    #[inline]
    fn add(self, rhs: Self) -> Self::Output {
        Self {
            re: self.re + rhs.re,
            im: self.im + rhs.im,
        }
    }
}

impl Sub for Complex32 {
    type Output = Self;

    #[inline]
    fn sub(self, rhs: Self) -> Self::Output {
        Self {
            re: self.re - rhs.re,
            im: self.im - rhs.im,
        }
    }
}

impl Mul for Complex32 {
    type Output = Self;

    #[inline]
    fn mul(self, rhs: Self) -> Self::Output {
        Self {
            re: self.re * rhs.re - self.im * rhs.im,
            im: self.re * rhs.im + self.im * rhs.re,
        }
    }
}

/// Precomputed radix-2 Cooley-Tukey FFT planner for a fixed power-of-two size.
#[derive(Clone, Debug)]
pub struct Radix2Fft {
    size: usize,
    bit_rev: Vec<usize>,
    /// Precomputed twiddle factors `exp(-j * 2*pi*k / size)` for `k in 0..size/2`.
    twiddles: Vec<Complex32>,
}

impl Radix2Fft {
    /// Build a new planner for `size` (must be a power of two `>= 2`).
    ///
    /// # Panics
    /// Panics if `size < 2` or `!size.is_power_of_two()`.
    #[must_use]
    pub fn new(size: usize) -> Self {
        assert!(
            size >= 2 && size.is_power_of_two(),
            "FFT size must be a power of two >= 2, got {size}"
        );
        let bits = size.trailing_zeros();
        let bit_rev = (0..size)
            .map(|i| i.reverse_bits() >> (usize::BITS - bits))
            .collect();
        let half = size / 2;
        let twiddles = (0..half)
            .map(|k| {
                let angle = -TAU * k as f32 / size as f32;
                let (s, c) = angle.sin_cos();
                Complex32::new(c, s)
            })
            .collect();
        Self {
            size,
            bit_rev,
            twiddles,
        }
    }

    #[must_use]
    pub const fn size(&self) -> usize {
        self.size
    }

    /// Perform an in-place forward DFT on `buf` (`buf.len() == self.size()`).
    ///
    /// # Panics
    /// Panics if `buf.len() != self.size()`.
    pub fn fft(&self, buf: &mut [Complex32]) {
        assert_eq!(buf.len(), self.size, "FFT buffer length mismatch");
        for (i, &j) in self.bit_rev.iter().enumerate() {
            if i < j {
                buf.swap(i, j);
            }
        }

        let mut len = 2usize;
        while len <= self.size {
            let half = len / 2;
            let step = self.size / len;
            for start in (0..self.size).step_by(len) {
                for k in 0..half {
                    let w = self.twiddles[k * step];
                    let u = buf[start + k];
                    let v = buf[start + k + half] * w;
                    buf[start + k] = u + v;
                    buf[start + k + half] = u - v;
                }
            }
            len <<= 1;
        }
    }

    /// Perform an in-place normalized inverse DFT on `buf` (`buf.len() == self.size()`).
    ///
    /// # Panics
    /// Panics if `buf.len() != self.size()`.
    pub fn ifft(&self, buf: &mut [Complex32]) {
        assert_eq!(buf.len(), self.size, "IFFT buffer length mismatch");
        for x in buf.iter_mut() {
            *x = x.conj();
        }
        self.fft(buf);
        let inv_n = 1.0 / self.size as f32;
        for x in buf.iter_mut() {
            *x = Complex32::new(x.re * inv_n, -x.im * inv_n);
        }
    }
}

/// Periodic Hann window (COLA at 50% and 75%+ overlap).
#[must_use]
pub fn hann_window(size: usize) -> Vec<f32> {
    (0..size)
        .map(|i| 0.5 * (1.0 - (TAU * i as f32 / size as f32).cos()))
        .collect()
}

/// 4-term Blackman-Harris window (92 dB sidelobe rejection, ideal for polyphonic DNA).
#[must_use]
pub fn blackman_harris_window(size: usize) -> Vec<f32> {
    const A0: f32 = 0.35875;
    const A1: f32 = 0.48829;
    const A2: f32 = 0.14128;
    const A3: f32 = 0.01168;
    (0..size)
        .map(|i| {
            let phase = TAU * i as f32 / size as f32;
            A0 - A1 * phase.cos() + A2 * (2.0 * phase).cos() - A3 * (3.0 * phase).cos()
        })
        .collect()
}

/// Parabolic peak interpolation in log-magnitude space for sub-bin frequency & amplitude.
/// Returns `(refined_bin, refined_magnitude)`.
#[must_use]
pub fn parabolic_peak_log(mags: &[f32], idx: usize) -> (f32, f32) {
    if idx == 0 || idx + 1 >= mags.len() {
        return (idx as f32, mags.get(idx).copied().unwrap_or(0.0));
    }
    let y0 = mags[idx - 1].max(1e-12).ln();
    let y1 = mags[idx].max(1e-12).ln();
    let y2 = mags[idx + 1].max(1e-12).ln();
    let denom = y0 - 2.0 * y1 + y2;
    if denom.abs() < 1e-12 || denom >= 0.0 {
        return (idx as f32, mags[idx]);
    }
    let delta = (0.5 * (y0 - y2) / denom).clamp(-0.5, 0.5);
    let peak_log = y1 - 0.25 * (y0 - y2) * delta;
    (idx as f32 + delta, peak_log.exp())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft_ifft_round_trip_matches_within_epsilon() {
        for size in [2048usize, 4096usize] {
            let planner = Radix2Fft::new(size);
            let orig: Vec<Complex32> = (0..size)
                .map(|i| {
                    let t = i as f32 / size as f32;
                    Complex32::new(
                        0.6 * (TAU * 7.0 * t).sin() + 0.3 * (TAU * 23.0 * t).cos(),
                        0.0,
                    )
                })
                .collect();
            let mut work = orig.clone();
            planner.fft(&mut work);
            planner.ifft(&mut work);

            let max_err = orig
                .iter()
                .zip(work.iter())
                .map(|(a, b)| (a.re - b.re).abs().max((a.im - b.im).abs()))
                .fold(0.0_f32, f32::max);
            assert!(
                max_err < 1e-5,
                "FFT/IFFT round-trip error {max_err} exceeded 1e-5 for size {size}"
            );
        }
    }

    #[test]
    fn zero_phase_fft_recovers_exact_sinusoid_amplitude_and_frequency() {
        let size = 2048usize;
        let sr = 48_000.0_f32;
        let target_hz = 440.0_f32;
        let target_amp = 0.75_f32;
        let win = hann_window(size);
        let win_sum: f32 = win.iter().sum();
        let planner = Radix2Fft::new(size);

        let mut buf = vec![Complex32::ZERO; size];
        let half = size / 2;
        for i in 0..size {
            let sample = target_amp * (TAU * target_hz * i as f32 / sr).sin();
            let w_sample = sample * win[i];
            buf[(i + half) % size] = Complex32::new(w_sample, 0.0);
        }
        planner.fft(&mut buf);

        let scale = 2.0 / win_sum;
        let mags: Vec<f32> = buf[..=half].iter().map(|c| c.norm() * scale).collect();
        let (peak_bin, _) = mags
            .iter()
            .enumerate()
            .skip(1)
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap();
        let (refined_bin, refined_amp) = parabolic_peak_log(&mags, peak_bin);
        let est_hz = refined_bin * sr / size as f32;

        assert!(
            (est_hz - target_hz).abs() < 0.5,
            "expected ~{target_hz} Hz, got {est_hz}"
        );
        assert!(
            (refined_amp - target_amp).abs() < 0.02,
            "expected amp ~{target_amp}, got {refined_amp}"
        );
    }
}
