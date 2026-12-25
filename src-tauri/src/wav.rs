//! Minimal reader/writer for the 32-bit float WAVs exchanged with the UI.

pub struct Wav {
    pub rate: u32,
    /// One vector per channel, all the same length.
    pub channels: Vec<Vec<f32>>,
}

/// Parse a 32-bit float WAV. Non-finite samples become silence, so one bad
/// value can never spread through a filter.
pub fn read(bytes: &[u8]) -> Result<Wav, String> {
    let bad = || "expected 32-bit float WAV audio".to_string();
    let u16_at = |o: usize| u16::from_le_bytes([bytes[o], bytes[o + 1]]);
    let u32_at = |o: usize| u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(bad());
    }
    let mut at = 12;
    let mut fmt = None;
    while at + 8 <= bytes.len() {
        let size = u32_at(at + 4) as usize;
        let body = at + 8;
        match &bytes[at..at + 4] {
            b"fmt " if size >= 16 && body + 16 <= bytes.len() => {
                let mut format = u16_at(body);
                if format == 0xfffe && size >= 40 && body + 26 <= bytes.len() {
                    format = u16_at(body + 24); // WAVE_FORMAT_EXTENSIBLE, as ffmpeg writes it
                }
                fmt = Some((format, u16_at(body + 2) as usize, u32_at(body + 4), u16_at(body + 14)));
            }
            b"data" => {
                let (format, count, rate, bits) = fmt.ok_or_else(bad)?;
                if format != 3 || bits != 32 || !(1..=32).contains(&count) || !(1000..=768_000).contains(&rate) {
                    return Err(bad());
                }
                let data = &bytes[body..(body + size).min(bytes.len())];
                let frames = data.len() / (4 * count);
                let mut channels = vec![Vec::with_capacity(frames); count];
                for frame in data.chunks_exact(4 * count) {
                    for (channel, s) in channels.iter_mut().zip(frame.chunks_exact(4)) {
                        let v = f32::from_le_bytes([s[0], s[1], s[2], s[3]]);
                        channel.push(if v.is_finite() { v } else { 0.0 });
                    }
                }
                return Ok(Wav { rate, channels });
            }
            _ => {}
        }
        at = body + size + (size & 1);
    }
    Err(bad())
}

/// Interleaved 32-bit float WAV of the given channels.
pub fn write(channels: &[Vec<f32>], rate: u32) -> Vec<u8> {
    let count = channels.len();
    let frames = channels.first().map_or(0, Vec::len);
    let data = frames * count * 4;
    let mut out = Vec::with_capacity(44 + data);
    out.extend(b"RIFF");
    out.extend((36 + data as u32).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(3u16.to_le_bytes()); // IEEE float
    out.extend((count as u16).to_le_bytes());
    out.extend(rate.to_le_bytes());
    out.extend((rate * count as u32 * 4).to_le_bytes());
    out.extend((count as u16 * 4).to_le_bytes());
    out.extend(32u16.to_le_bytes());
    out.extend(b"data");
    out.extend((data as u32).to_le_bytes());
    for i in 0..frames {
        for channel in channels {
            out.extend(channel[i].to_le_bytes());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_rejects_other_data() {
        let channels = vec![vec![0.5, -0.25, 1.5], vec![0.0, f32::NAN, -1.0]];
        let bytes = write(&channels, 44_100);
        let wav = read(&bytes).unwrap();
        assert_eq!(wav.rate, 44_100);
        assert_eq!(wav.channels, vec![vec![0.5, -0.25, 1.5], vec![0.0, 0.0, -1.0]]);
        assert!(read(b"RIFF....WAVE").is_err());
        assert!(read(&bytes[..30]).is_err());
        let mut pcm = bytes.clone();
        pcm[20] = 1; // integer format
        assert!(read(&pcm).is_err());
        assert_eq!(read(&bytes[..bytes.len() - 3]).unwrap().channels[0].len(), 2); // cut short
    }
}
