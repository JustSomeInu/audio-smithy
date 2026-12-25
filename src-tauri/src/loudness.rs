//! Loudness normalisation (ITU-R BS.1770 / EBU R 128) with a true-peak ceiling.
//!
//! FFmpeg's `ebur128` filter measures. When the target fits under the ceiling the
//! audio only gets a volume change. Otherwise peaks go through a limiter running at
//! several times the sample rate, and the result is measured again and corrected.

use crate::engine::{base_args, path_arg, probe, run, run_ffmpeg_progress, s, MediaInfo, Progress, Res, Tools};
use serde::Serialize;
use std::path::Path;

pub const TARGETS: std::ops::RangeInclusive<f64> = -36.0..=-6.0;
pub const CEILINGS: std::ops::RangeInclusive<f64> = -9.0..=0.0;
/// Renders with the limiter before settling for the closest result.
const MAX_PASSES: usize = 5;
const TOLERANCE_LU: f64 = 0.1;
pub const UNMEASURABLE: &str = "This audio is too quiet or too short to measure its loudness";

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Loudness {
    /// Integrated loudness; `None` when the audio is silent or shorter than 0.4 s.
    pub integrated: Option<f64>,
    /// Highest true peak in dBTP; `None` for digital silence.
    pub true_peak: Option<f64>,
    /// Loudness range in LU.
    pub range: f64,
}

#[derive(Debug, Serialize)]
pub struct Normalized {
    pub before: Loudness,
    pub after: Loudness,
    pub gain_db: f64,
    /// Peaks had to be limited to stay under the ceiling.
    pub limited: bool,
}

fn parse(stdout: &str, stderr: &str) -> Res<Loudness> {
    let last = |key: &str| stdout.lines().rev().find_map(|l| l.strip_prefix(key)?.trim().parse::<f64>().ok());
    // The summary has the peak in dB; it is printed last.
    let peak = stderr
        .lines()
        .rev()
        .find_map(|l| l.trim().strip_prefix("Peak:")?.trim().strip_suffix("dBFS"))
        .ok_or("ffmpeg did not report the loudness")?;
    Ok(Loudness {
        integrated: last("lavfi.r128.I=").filter(|i| i.is_finite() && *i > -69.9),
        true_peak: peak.trim().parse::<f64>().ok().filter(|p| p.is_finite()),
        range: last("lavfi.r128.LRA=").unwrap_or(0.0),
    })
}

pub async fn measure(tools: &Tools, path: &Path) -> Res<Loudness> {
    let args = vec![
        s("-nostdin"), s("-hide_banner"), s("-nostats"), s("-v"), s("info"),
        s("-i"), path_arg(path),
        s("-af"),
        s("ebur128=peak=true:metadata=1:framelog=quiet,ametadata=print:key=lavfi.r128.I:file=-,ametadata=print:key=lavfi.r128.LRA:file=-"),
        s("-f"), s("null"), s("-"),
    ];
    let (out, err) = run(&tools.ffmpeg, &args, &[path]).await?;
    parse(&String::from_utf8_lossy(&out), &String::from_utf8_lossy(&err))
}

fn limiter_graph(gain_db: f64, limit_db: f64, info: &MediaInfo) -> String {
    let rate = info.sample_rate;
    // At four times the rate, sample peaks are within a hair of the true peaks.
    let factor = if rate > 100_000 { 2 } else { 4 };
    format!(
        "volume={gain_db:.4}dB,aresample={},alimiter=limit={:.6}:attack=5:release=80:level=0:latency=1,aresample={rate}",
        rate * factor,
        10f64.powf(limit_db / 20.0),
    )
}

async fn render(tools: &Tools, src: &Path, dst: &Path, graph: String, info: &MediaInfo, progress: Progress<'_>) -> Res<()> {
    let mut args = base_args();
    args.extend([
        s("-i"), path_arg(src),
        s("-af"), graph,
        s("-c:a"), s("pcm_f32le"), s("-f"), s("wav"), path_arg(dst),
    ]);
    run_ffmpeg_progress(tools, args, info.duration, progress, &[src, dst]).await
}

pub async fn normalize(
    tools: &Tools,
    src: &Path,
    dst: &Path,
    target_lufs: f64,
    ceiling_db: f64,
    progress: Progress<'_>,
) -> Res<Normalized> {
    if !TARGETS.contains(&target_lufs) || !CEILINGS.contains(&ceiling_db) {
        return Err("Loudness target or ceiling is out of range".into());
    }
    let info = probe(tools, src).await?;
    let before = measure(tools, src).await?;
    let (Some(level), Some(peak)) = (before.integrated, before.true_peak) else {
        return Err(UNMEASURABLE.into());
    };
    let mut gain = target_lufs - level;
    if peak + gain <= ceiling_db {
        render(tools, src, dst, format!("volume={gain:.4}dB"), &info, progress).await?;
        return Ok(Normalized { before, after: measure(tools, dst).await?, gain_db: gain, limited: false });
    }

    // Limiting lowers the loudness a little, so aim again until it lands on the target.
    let mut limit = ceiling_db - 0.05;
    let mut pass = 1;
    loop {
        render(tools, src, dst, limiter_graph(gain, limit, &info), &info, progress).await?;
        let after = measure(tools, dst).await?;
        let error = target_lufs - after.integrated.unwrap_or(level + gain);
        let over = after.true_peak.unwrap_or(f64::MIN) - ceiling_db;
        if (error.abs() <= TOLERANCE_LU && over <= 0.0) || pass == MAX_PASSES {
            return Ok(Normalized { before, after, gain_db: gain, limited: true });
        }
        gain += error;
        limit -= if over > 0.0 { over + 0.05 } else { 0.0 };
        pass += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wav;
    use std::f32::consts::PI;
    use std::path::PathBuf;

    fn save(dir: &Path, name: &str, channels: &[Vec<f32>], rate: u32) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, wav::write(channels, rate)).unwrap();
        path
    }

    fn sine(rate: u32, secs: f32, hz: f32, amp: f32) -> Vec<f32> {
        (0..(rate as f32 * secs) as usize).map(|i| amp * (2.0 * PI * hz * i as f32 / rate as f32).sin()).collect()
    }

    #[tokio::test]
    async fn reaches_targets_below_the_ceiling() {
        let tools = Tools::resolve().expect("ffmpeg available for tests");
        let dir = std::env::temp_dir().join(format!("ae-loud-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();

        // EBU Tech 3341, case 1: a stereo 1 kHz sine at -23 dBFS measures -23 LUFS.
        let tone = sine(48_000, 5.0, 1000.0, 10f32.powf(-23.0 / 20.0));
        let src = save(&dir, "tone.wav", &[tone.clone(), tone.clone()], 48_000);
        let m = measure(&tools, &src).await.unwrap();
        assert!((m.integrated.unwrap() + 23.0).abs() < 0.1, "{m:?}");
        assert!((m.true_peak.unwrap() + 23.0).abs() < 0.11, "{m:?}");

        // Room to spare: a plain gain, sample for sample.
        let out = dir.join("out.wav");
        let r = normalize(&tools, &src, &out, -16.0, -1.0, None).await.unwrap();
        assert!(!r.limited && (r.after.integrated.unwrap() + 16.0).abs() < 0.1, "{r:?}");
        let gain = 10f32.powf(r.gain_db as f32 / 20.0);
        let louder = wav::read(&std::fs::read(&out).unwrap()).unwrap();
        assert_eq!(louder.channels[0].len(), tone.len());
        assert!(louder.channels[0].iter().zip(&tone).all(|(a, b)| (a - b * gain).abs() < 1e-5));

        // Quiet with loud spikes at 44.1 kHz: the spikes are limited, the rest stays in time and in tune.
        let mut spiky = sine(44_100, 8.0, 330.0, 0.05);
        for at in (22_050..spiky.len()).step_by(44_100) {
            for i in 0..60 {
                spiky[at + i] += 0.8 * (PI * i as f32 / 60.0).sin();
            }
        }
        let src = save(&dir, "spiky.wav", &[spiky.clone()], 44_100);
        let r = normalize(&tools, &src, &out, -16.0, -1.5, None).await.unwrap();
        assert!(r.limited, "{r:?}");
        assert!((r.after.integrated.unwrap() + 16.0).abs() <= 0.11, "{r:?}");
        assert!(r.after.true_peak.unwrap() <= -1.5, "{r:?}");
        let limited = wav::read(&std::fs::read(&out).unwrap()).unwrap();
        assert_eq!(limited.channels[0].len(), spiky.len());
        let gain = 10f32.powf(r.gain_db as f32 / 20.0);
        let calm = 44_100 * 3 + 30_000..44_100 * 3 + 40_000; // away from the spikes
        let worst = calm.map(|i| (limited.channels[0][i] - spiky[i] * gain).abs()).fold(0.0, f32::max);
        assert!(worst < 0.01 * 0.05 * gain, "off by {worst}");

        // Nothing to measure.
        let src = save(&dir, "silence.wav", &[vec![0.0; 48_000]], 48_000);
        let m = measure(&tools, &src).await.unwrap();
        assert!(m.integrated.is_none() && m.true_peak.is_none(), "{m:?}");
        assert!(normalize(&tools, &src, &out, -16.0, -1.0, None).await.unwrap_err().contains("too quiet or too short"));
        let src = save(&dir, "short.wav", &[vec![0.5; 4800]], 48_000);
        assert!(normalize(&tools, &src, &out, -16.0, -1.0, None).await.is_err());
        assert!(normalize(&tools, &src, &out, 10.0, -1.0, None).await.unwrap_err().contains("out of range"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
