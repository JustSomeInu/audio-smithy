//! Noise reduction by spectral gating.
//!
//! `NoiseProfile::learn` measures the average spectrum of a stretch of pure
//! background noise. `reduce` then splits the audio into overlapping windows
//! and turns down every frequency that does not rise clearly above that
//! spectrum. Hann windows at 75% overlap add back up to exactly the input, so
//! length, timing and everything the gate leaves open are unchanged.
//!
//! The gate has a short, fixed memory. A long file can therefore be cleaned in
//! pieces: when a piece starts on a multiple of the hop size and carries enough
//! neighbouring audio, its middle is identical to cleaning the file in one go.

use std::f32::consts::PI;

const OVERLAP: usize = 4;
/// The gate starts to open this far above the average noise, and is fully open at `OPEN_DB`.
const CLOSED_DB: f32 = 7.0;
const OPEN_DB: f32 = 10.0;
/// Time the gate takes to open before a sound, and to close after it.
const ATTACK_SECS: f32 = 0.03;
const RELEASE_SECS: f32 = 0.12;
/// Frames on each side that are averaged to judge a frame.
const LOOK: usize = 2;

pub const MAX_REDUCTION_DB: f64 = 60.0;

/// About 23 Hz per band at every sample rate, so speech formants and hum separate.
fn window_size(rate: u32) -> usize {
    match rate {
        0..=12_000 => 512,
        12_001..=24_000 => 1024,
        24_001..=50_000 => 2048,
        50_001..=100_000 => 4096,
        _ => 8192,
    }
}

// ---------------------------------------------------------------------------
// FFT
// ---------------------------------------------------------------------------

pub(crate) type Complex = (f32, f32);

/// In-place radix-2 FFT for one power-of-two size.
pub(crate) struct Fft {
    twiddles: Vec<Complex>,
    order: Vec<usize>,
}

impl Fft {
    pub(crate) fn new(n: usize) -> Fft {
        let bits = n.trailing_zeros();
        let twiddles = (0..n / 2)
            .map(|k| {
                let a = -2.0 * std::f64::consts::PI * k as f64 / n as f64;
                (a.cos() as f32, a.sin() as f32)
            })
            .collect();
        Fft { twiddles, order: (0..n).map(|i| i.reverse_bits() >> (usize::BITS - bits)).collect() }
    }

    pub(crate) fn forward(&self, x: &mut [Complex]) {
        let n = x.len();
        for (i, &j) in self.order.iter().enumerate() {
            if i < j {
                x.swap(i, j);
            }
        }
        let mut half = 1;
        while half < n {
            let step = n / (2 * half);
            for block in x.chunks_exact_mut(2 * half) {
                let (lo, hi) = block.split_at_mut(half);
                for (k, (a, b)) in lo.iter_mut().zip(hi.iter_mut()).enumerate() {
                    let (wr, wi) = self.twiddles[k * step];
                    let t = (b.0 * wr - b.1 * wi, b.0 * wi + b.1 * wr);
                    *b = (a.0 - t.0, a.1 - t.1);
                    *a = (a.0 + t.0, a.1 + t.1);
                }
            }
            half *= 2;
        }
    }

    /// Inverse without the 1/n factor.
    pub(crate) fn inverse(&self, x: &mut [Complex]) {
        x.iter_mut().for_each(|v| *v = (v.1, v.0));
        self.forward(x);
        x.iter_mut().for_each(|v| *v = (v.1, v.0));
    }
}

pub(crate) fn hann(n: usize) -> Vec<f32> {
    (0..n).map(|i| 0.5 - 0.5 * (2.0 * PI * i as f32 / n as f32).cos()).collect()
}

/// Two real channels transformed as one complex signal. Past the ends the audio
/// is mirrored: a sudden stop would look like a click, and open the gate for noise.
fn transform(fft: &Fft, window: &[f32], a: &[f32], b: Option<&[f32]>, start: isize, out: &mut [Complex]) {
    let at = |d: &[f32], i: isize| {
        let last = d.len() as isize - 1;
        let mirrored = if i < 0 { -i } else if i > last { 2 * last - i } else { i };
        d[mirrored.clamp(0, last) as usize]
    };
    for (i, (v, w)) in out.iter_mut().zip(window).enumerate() {
        let pos = start + i as isize;
        *v = (at(a, pos) * w, b.map_or(0.0, |b| at(b, pos)) * w);
    }
    fft.forward(out);
}

/// Power of both channels in band `k` of a spectrum made by `transform`.
fn powers(z: &[Complex], k: usize) -> (f32, f32) {
    let (a, b) = (z[k], z[(z.len() - k) % z.len()]);
    let first = ((a.0 + b.0) * 0.5, (a.1 - b.1) * 0.5);
    let second = ((a.1 + b.1) * 0.5, (b.0 - a.0) * 0.5);
    (first.0 * first.0 + first.1 * first.1, second.0 * second.0 + second.1 * second.1)
}

// ---------------------------------------------------------------------------
// Noise profile
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct NoiseProfile {
    rate: u32,
    /// Mean noise power per frequency band, for each channel.
    power: Vec<Vec<f32>>,
    /// RMS level of the sample; `None` for digital silence.
    pub level_db: Option<f64>,
    /// How much the level moves within the sample. Steady noise stays within a few dB.
    pub spread_db: f64,
}

fn mean_square(channels: &[Vec<f32>], from: usize, to: usize) -> f64 {
    let sum: f64 = channels.iter().flat_map(|c| &c[from..to]).map(|&v| v as f64 * v as f64).sum();
    sum / ((to - from) * channels.len()).max(1) as f64
}

impl NoiseProfile {
    pub fn learn(channels: &[Vec<f32>], rate: u32) -> Result<NoiseProfile, String> {
        let n = window_size(rate);
        let len = channels.first().map_or(0, Vec::len);
        if len < n * 2 {
            return Err("The noise sample is too short. Use at least a tenth of a second.".into());
        }
        let fft = Fft::new(n);
        let window = hann(n);
        let mut spectrum = vec![(0.0, 0.0); n];
        let mut power = vec![vec![0f32; n / 2 + 1]; channels.len()];
        let starts: Vec<usize> = (0..=len - n).step_by(n / OVERLAP).collect();
        for (pair, sums) in channels.chunks(2).zip(power.chunks_mut(2)) {
            for &start in &starts {
                transform(&fft, &window, &pair[0], pair.get(1).map(Vec::as_slice), start as isize, &mut spectrum);
                for k in 0..=n / 2 {
                    let (a, b) = powers(&spectrum, k);
                    sums[0][k] += a;
                    if let Some(second) = sums.get_mut(1) {
                        second[k] += b;
                    }
                }
            }
        }
        for bands in &mut power {
            bands.iter_mut().for_each(|p| *p /= starts.len() as f32);
            // A short sample gives a ragged average: fill the dips, keep the peaks (hum).
            let raw = bands.clone();
            for (k, p) in bands.iter_mut().enumerate() {
                let near = &raw[k.saturating_sub(2)..(k + 3).min(raw.len())];
                *p = p.max(near.iter().sum::<f32>() / near.len() as f32);
            }
        }

        let block = (rate as usize / 20).min(len);
        let blocks: Vec<f64> =
            (0..=len - block).step_by(block).map(|s| 10.0 * mean_square(channels, s, s + block).max(1e-12).log10()).collect();
        let loudest = blocks.iter().copied().fold(f64::MIN, f64::max);
        let quietest = blocks.iter().copied().fold(f64::MAX, f64::min);
        let total = mean_square(channels, 0, len);
        Ok(NoiseProfile {
            rate,
            power,
            level_db: (total > 1e-14).then(|| 10.0 * total.log10()),
            spread_db: loudest - quietest,
        })
    }

    /// Noise power per band for audio of another format. Tracks can mix sample
    /// rates and channel counts; the noise itself has the same density per Hz.
    fn bands_for(&self, rate: u32, channels: usize) -> Vec<Vec<f32>> {
        if rate == self.rate && channels == self.power.len() {
            return self.power.clone();
        }
        let n = window_size(rate);
        let own = window_size(self.rate);
        let scale = (rate as f32 * n as f32) / (self.rate as f32 * own as f32);
        let ratio = (rate as f32 / n as f32) / (self.rate as f32 / own as f32);
        let source = |channel: usize, k: usize| -> f32 {
            let at = k as f32 * ratio;
            let i = at as usize;
            let value = |p: &Vec<f32>| {
                let (a, b) = (p.get(i).copied().unwrap_or(0.0), p.get(i + 1).copied().unwrap_or(0.0));
                a + (b - a) * at.fract()
            };
            match self.power.get(channel).filter(|_| channels == self.power.len()) {
                Some(p) => value(p),
                None => self.power.iter().map(value).fold(0.0, f32::max),
            }
        };
        (0..channels).map(|c| (0..=n / 2).map(|k| source(c, k) * scale).collect()).collect()
    }
}

// ---------------------------------------------------------------------------
// Gate
// ---------------------------------------------------------------------------

/// Turn down everything that does not stand out from the noise by `reduction_db`.
/// All channels share one gate, so sounds keep their place in the stereo image.
pub fn reduce(channels: &[Vec<f32>], rate: u32, profile: &NoiseProfile, reduction_db: f64) -> Vec<Vec<f32>> {
    let len = channels.first().map_or(0, Vec::len);
    if len == 0 {
        return channels.to_vec();
    }
    let n = window_size(rate);
    let hop = n / OVERLAP;
    let bands = n / 2 + 1;
    let fft = Fft::new(n);
    let window = hann(n);
    let noise = profile.bands_for(rate, channels.len());
    // Windows reach past both ends, so every sample is covered `OVERLAP` times.
    let start_of = |t: usize| (t * hop) as isize - (n - hop) as isize;
    let frames = (len + n - hop).div_ceil(hop);

    // How far each band rises above the noise, taking the loudest channel.
    let mut spectra: Vec<Vec<Complex>> = Vec::with_capacity(channels.len().div_ceil(2));
    let mut excess = vec![0f32; frames * bands];
    for (pair, floor) in channels.chunks(2).zip(noise.chunks(2)) {
        let mut spectrum = vec![(0.0, 0.0); frames * n];
        for (t, z) in spectrum.chunks_exact_mut(n).enumerate() {
            transform(&fft, &window, &pair[0], pair.get(1).map(Vec::as_slice), start_of(t), z);
            for (k, e) in excess[t * bands..(t + 1) * bands].iter_mut().enumerate() {
                let (a, b) = powers(z, k);
                *e = e.max(a / floor[0][k].max(1e-12));
                if let Some(second) = floor.get(1) {
                    *e = e.max(b / second[k].max(1e-12));
                }
            }
        }
        spectra.push(spectrum);
    }

    // Judge each band on its neighbourhood: single noise spikes average out, sounds do not.
    let across: Vec<f32> = (0..frames * bands)
        .map(|i| {
            let (row, k) = (i / bands * bands, i % bands);
            let below = excess[row + k.saturating_sub(1)];
            let above = excess[row + (k + 1).min(bands - 1)];
            0.25 * below + 0.5 * excess[i] + 0.25 * above
        })
        .collect();
    let mut open = excess;
    for t in 0..frames {
        let (from, to) = (t.saturating_sub(LOOK), (t + LOOK).min(frames - 1));
        for k in 0..bands {
            let sum: f32 = (from..=to).map(|u| across[u * bands + k]).sum();
            let db = 10.0 * (sum / (2 * LOOK + 1) as f32).max(1e-9).log10();
            let x = ((db - CLOSED_DB) / (OPEN_DB - CLOSED_DB)).clamp(0.0, 1.0);
            open[t * bands + k] = x * x * (3.0 - 2.0 * x);
        }
    }
    drop(across);

    // Ease in before a sound and out after it, instead of switching.
    let release = hop as f32 / (RELEASE_SECS * rate as f32);
    let attack = hop as f32 / (ATTACK_SECS * rate as f32);
    for t in 1..frames {
        for k in 0..bands {
            open[t * bands + k] = open[t * bands + k].max(open[(t - 1) * bands + k] - release);
        }
    }
    for t in (0..frames - 1).rev() {
        for k in 0..bands {
            open[t * bands + k] = open[t * bands + k].max(open[(t + 1) * bands + k] - attack);
        }
    }

    let mut out = vec![vec![0f32; len]; channels.len()];
    let depth = -(reduction_db.clamp(0.0, MAX_REDUCTION_DB) as f32) / 20.0 * std::f32::consts::LN_10;
    let scale = 1.0 / (n as f32 * window.iter().step_by(hop).map(|w| w * w).sum::<f32>());
    let mut gains = vec![0f32; bands];
    for t in 0..frames {
        let row = &open[t * bands..(t + 1) * bands];
        for (k, g) in gains.iter_mut().enumerate() {
            let smooth = (row[k.saturating_sub(1)] + 2.0 * row[k] + row[(k + 1).min(bands - 1)]) / 4.0;
            // Fully open bands stay untouched next to closed ones.
            *g = (depth * (1.0 - smooth.max(row[k]))).exp();
        }
        for (spectrum, pair) in spectra.iter_mut().zip(out.chunks_mut(2)) {
            let z = &mut spectrum[t * n..(t + 1) * n];
            for (k, v) in z.iter_mut().enumerate() {
                let g = gains[k.min(n - k)];
                *v = (v.0 * g, v.1 * g);
            }
            fft.inverse(z);
            for (i, (v, w)) in z.iter().zip(&window).enumerate() {
                let Ok(pos) = usize::try_from(start_of(t) + i as isize) else { continue };
                if pos >= len {
                    break;
                }
                pair[0][pos] += v.0 * w * scale;
                if let Some(second) = pair.get_mut(1) {
                    second[pos] += v.1 * w * scale;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Repeatable noise, uniform in [-amp, amp].
    fn noise(seed: u64, len: usize, amp: f32) -> Vec<f32> {
        let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                ((x >> 40) as f32 / (1u64 << 23) as f32 - 1.0) * amp
            })
            .collect()
    }

    /// Voice-like syllables: a gliding 120-180 Hz buzz through moving formants,
    /// 0.35 s on and 0.25 s off, starting after `lead` seconds of nothing.
    fn speech(rate: u32, secs: f32, lead: f32) -> Vec<f32> {
        let mut phase = 0f32;
        (0..(secs * rate as f32) as usize)
            .map(|i| {
                let t = i as f32 / rate as f32 - lead;
                if t < 0.0 {
                    return 0.0;
                }
                let at = t % 0.6;
                let f0 = 150.0 + 30.0 * (t * 3.1).sin();
                phase = (phase + f0 / rate as f32).fract();
                let env = (at / 0.03).min((0.35 - at) / 0.06).clamp(0.0, 1.0);
                let formants = [(600.0 + 200.0 * (t * 2.3).sin(), 1.0), (1500.0 + 500.0 * (t * 1.7).cos(), 0.5), (2800.0, 0.25)];
                let mut v = 0.0;
                for h in 1..26 {
                    let f = f0 * h as f32;
                    let a: f32 = formants.iter().map(|(c, g)| g * (-((f - c) / 250.0).powi(2)).exp()).sum();
                    v += (a + 0.02) * (2.0 * PI * phase * h as f32).sin();
                }
                0.12 * env * v
            })
            .collect()
    }

    fn rms_db(d: &[f32]) -> f64 {
        10.0 * (d.iter().map(|&v| v as f64 * v as f64).sum::<f64>() / d.len() as f64).max(1e-20).log10()
    }

    fn add(a: &[f32], b: &[f32]) -> Vec<f32> {
        a.iter().zip(b).map(|(x, y)| x + y).collect()
    }

    #[test]
    fn removes_noise_and_keeps_the_voice() {
        for rate in [22_050, 44_100, 48_000, 96_000] {
            let len = rate as usize * 6;
            let clean = speech(rate, 6.0, 1.0);
            let hiss = noise(7, len, 0.02);
            let mixed = vec![add(&clean, &hiss)];
            let sample = vec![mixed[0][..rate as usize * 8 / 10].to_vec()];
            let profile = NoiseProfile::learn(&sample, rate).unwrap();
            assert!((profile.level_db.unwrap() - rms_db(&hiss)).abs() < 0.3);
            assert!(profile.spread_db < 2.0, "{}", profile.spread_db);

            let out = &reduce(&mixed, rate, &profile, 20.0)[0];
            assert_eq!(out.len(), len);
            // Noise alone falls by the chosen amount, including a stretch the profile never saw.
            let lead = rate as usize / 5..rate as usize * 9 / 10;
            let dropped = rms_db(&mixed[0][lead.clone()]) - rms_db(&out[lead]);
            assert!((dropped - 20.0).abs() < 0.7, "{rate}: {dropped}");
            // Gaps between syllables too.
            let gap = |s: usize| (1.0 + 0.6 * s as f32 + 0.5) * rate as f32;
            let (a, b) = (gap(3) as usize, gap(3) as usize + rate as usize / 20);
            let gap_drop = rms_db(&mixed[0][a..b]) - rms_db(&out[a..b]);
            assert!(gap_drop > 12.0, "{rate}: gap {gap_drop}");
            // The voice keeps its level and ends up closer to the clean recording.
            let mut before = Vec::new();
            let mut after = Vec::new();
            let (mut voice, mut kept) = (Vec::new(), Vec::new());
            for s in 0..8 {
                let from = ((1.0 + 0.6 * s as f32 + 0.05) * rate as f32) as usize;
                for i in from..from + rate as usize / 4 {
                    before.push(mixed[0][i] - clean[i]);
                    after.push(out[i] - clean[i]);
                    voice.push(clean[i]);
                    kept.push(out[i]);
                }
            }
            let level = rms_db(&kept) - rms_db(&voice);
            assert!(level.abs() < 0.3, "{rate}: voice level {level}");
            let gain = rms_db(&before) - rms_db(&after);
            assert!(gain > 4.0, "{rate}: error only {gain} dB lower");
        }
    }

    #[test]
    fn audio_far_above_the_noise_is_unchanged() {
        let rate = 48_000;
        let quiet = NoiseProfile::learn(&[noise(3, 48_000, 1e-4)], rate).unwrap();
        let loud = vec![noise(4, 100_003, 0.5), noise(5, 100_003, 0.5)];
        let out = reduce(&loud, rate, &quiet, 40.0);
        let worst = loud.iter().flatten().zip(out.iter().flatten()).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(worst < 1e-4, "{worst}"); // down to the first and last sample
    }

    #[test]
    fn pieces_match_the_whole_file() {
        for rate in [44_100, 192_000] {
            let clean = speech(rate, 2.0, 0.4);
            let mixed = vec![add(&clean, &noise(1, clean.len(), 0.02)), add(&clean, &noise(2, clean.len(), 0.01))];
            let len = clean.len();
            let profile = NoiseProfile::learn(&mixed.iter().map(|c| c[..rate as usize * 3 / 10].to_vec()).collect::<Vec<_>>(), rate).unwrap();
            let whole = reduce(&mixed, rate, &profile, 24.0);
            // The sizes the UI uses, scaled to this short file: starts on multiples of 8192, 65536 of context.
            let (piece, context) = (24_576, 65_536);
            let mut joined = vec![Vec::<f32>::new(); 2];
            for start in (0..len).step_by(piece) {
                let end = (start + piece).min(len);
                let (from, to) = (start.saturating_sub(context), (end + context).min(len));
                let part: Vec<Vec<f32>> = mixed.iter().map(|c| c[from..to].to_vec()).collect();
                for (j, c) in joined.iter_mut().zip(reduce(&part, rate, &profile, 24.0)) {
                    j.extend(&c[start - from..end - from]);
                }
            }
            assert_eq!(whole, joined, "{rate}");
        }
    }

    #[test]
    fn a_steady_tone_has_no_clicks() {
        // The biggest jump between samples of a sine is its slope; a click would exceed it.
        let rate = 44_100;
        let tone: Vec<f32> = (0..rate as usize * 3).map(|i| 0.3 * (2.0 * PI * 440.0 * i as f32 / rate as f32).sin()).collect();
        let hiss = noise(9, tone.len(), 0.003);
        let profile = NoiseProfile::learn(&[noise(10, 44_100, 0.003)], rate).unwrap();
        let out = &reduce(&[add(&tone, &hiss)], rate, &profile, 30.0)[0];
        let slope = 0.3 * 2.0 * PI * 440.0 / rate as f32;
        let error: Vec<f32> = out.iter().zip(&tone).map(|(a, b)| a - b).collect();
        let jump = |d: &[f32]| d.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
        assert!(jump(out) < slope * 1.1, "{} against {slope}", jump(out)); // first and last sample included
        let mid = jump(&error[256..error.len() - 256]);
        assert!(mid < slope * 0.15, "{mid} against {slope}");
        let inner = 4096..tone.len() - 4096;
        assert!((rms_db(&out[inner.clone()]) - rms_db(&tone[inner.clone()])).abs() < 0.01);
        assert!(rms_db(&error[inner]) < rms_db(&hiss) - 15.0);
    }

    #[test]
    fn leftover_noise_is_even() {
        // Bands that pop open at random are heard as "musical noise". They raise the crest of the residue.
        let rate = 48_000;
        let hiss = noise(21, 48_000 * 8, 0.05);
        let profile = NoiseProfile::learn(&[hiss[..24_000].to_vec()], rate).unwrap();
        let out = &reduce(std::slice::from_ref(&hiss), rate, &profile, 24.0)[0];
        // Right from the first sample to the last.
        let blocks: Vec<f64> = out.as_chunks::<1024>().0.iter().map(|b| b.as_slice()).map(rms_db).collect();
        let loudest = blocks.iter().copied().fold(f64::MIN, f64::max);
        assert!(loudest - rms_db(out) < 2.5, "{}", loudest - rms_db(out));
    }

    #[test]
    fn profiles_fit_other_formats() {
        // The same noise density, so amplitude grows with the square root of the bandwidth.
        let profile = NoiseProfile::learn(&[noise(1, 44_100, 0.02)], 44_100).unwrap();
        let amp = 0.02 * (96_000f32 / 44_100.0).sqrt();
        let stereo = vec![noise(2, 96_000, amp), noise(3, 96_000, amp)];
        let out = reduce(&stereo, 96_000, &profile, 20.0);
        // Above 22 kHz the profile knows nothing, so that part stays; below, the noise falls.
        let half_open = rms_db(&stereo[0]) - rms_db(&out[0]);
        assert!((1.5..3.5).contains(&half_open), "{half_open}");
        let same_rate = vec![noise(2, 44_100, 0.02), noise(3, 44_100, 0.02)];
        let out = reduce(&same_rate, 44_100, &profile, 20.0);
        assert!(rms_db(&same_rate[1]) - rms_db(&out[1]) > 19.0);
    }

    #[test]
    fn edge_cases() {
        assert!(NoiseProfile::learn(&[vec![0.1; 1000]], 48_000).is_err());
        assert!(NoiseProfile::learn(&[], 48_000).is_err());
        let silence = NoiseProfile::learn(&[vec![0.0; 48_000]], 48_000).unwrap();
        assert!(silence.level_db.is_none());
        assert_eq!(reduce(&[vec![0.0; 5000]], 48_000, &silence, 20.0), vec![vec![0.0; 5000]]);
        assert_eq!(reduce(&[vec![0.5; 3]], 48_000, &silence, 20.0)[0].len(), 3);
        assert!(reduce(&[vec![]], 48_000, &silence, 20.0)[0].is_empty());
    }
}
