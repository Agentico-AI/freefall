//! Microphone audio for push to talk: whatever the device gives (usually
//! 48 kHz float stereo) becomes what the brain takes, PCM16 24 kHz mono.
//! The capture itself is `win::mic`; only this conversion decides anything.

/// The brain's audio rate.
pub const RATE: u32 = 24_000;

/// The longest recording kept: the brain transcribes at most this much.
pub const MAX_SECONDS: u32 = 60;

/// Interleaved samples in -1.0..=1.0 at `rate` with `channels` channels,
/// to mono at 24 kHz (averaging the channels, linear resampling).
pub fn to_mono_24k(samples: &[f32], channels: u16, rate: u32) -> Vec<i16> {
    let ch = channels.max(1) as usize;
    let mono: Vec<f32> = samples
        .chunks_exact(ch)
        .map(|f| f.iter().sum::<f32>() / ch as f32)
        .collect();
    if mono.is_empty() || rate == 0 {
        return Vec::new();
    }
    let out_len = (mono.len() as u64 * RATE as u64 / rate as u64) as usize;
    let step = rate as f64 / RATE as f64;
    (0..out_len)
        .map(|i| {
            let pos = i as f64 * step;
            let j = pos as usize;
            let frac = (pos - j as f64) as f32;
            let a = mono[j.min(mono.len() - 1)];
            let b = mono[(j + 1).min(mono.len() - 1)];
            let v = a + (b - a) * frac;
            (v.clamp(-1.0, 1.0) * i16::MAX as f32) as i16
        })
        .collect()
}

/// PCM16 samples as little-endian bytes, as the brain reads them.
pub fn to_bytes(samples: &[i16]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

/// How loud a stretch of samples is, 0.0..=1.0 (for the listening meter).
pub fn level(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt();
    (rms * 4.0).min(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_48k_becomes_mono_24k() {
        // One second of stereo at 48 kHz: left 0.5, right 0.0.
        let input: Vec<f32> = (0..48_000).flat_map(|_| [0.5, 0.0]).collect();
        let out = to_mono_24k(&input, 2, 48_000);
        assert_eq!(out.len(), 24_000);
        let want = (0.25 * i16::MAX as f32) as i16;
        assert!(out.iter().all(|&s| (s - want).abs() <= 1), "{:?}", &out[..4]);
    }

    #[test]
    fn other_rates_are_resampled_and_clipped() {
        let input = vec![2.0f32; 44_100];
        let out = to_mono_24k(&input, 1, 44_100);
        assert_eq!(out.len(), 24_000);
        assert!(out.iter().all(|&s| s == i16::MAX));
        assert!(to_mono_24k(&[], 2, 48_000).is_empty());
        assert!(to_mono_24k(&[0.1, 0.2], 1, 0).is_empty());
    }

    #[test]
    fn bytes_are_little_endian_and_level_is_bounded() {
        assert_eq!(to_bytes(&[1, -2]), vec![1, 0, 0xfe, 0xff]);
        assert_eq!(level(&[]), 0.0);
        assert!(level(&[1.0; 10]) <= 1.0 && level(&[0.01; 10]) > 0.0);
    }
}
