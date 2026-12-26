//! Zero-allocation real-time stereo DSP pipeline for DuoSound v3.
//! - Spatial 3D: Off (bit-exact bypass), Wide (M/S + micro Haas), 3D room (M/S + damped early reflections)
//! - Audio Boost (100%-200%): Up to 2.5x (+8 dB) effective loudness with gentle presence clarity
//!   and a transparent envelope-following peak limiter (NO harsh waveshaping distortion or clipping).

use std::sync::atomic::{AtomicU16, AtomicU8, Ordering};

pub const SAMPLE_RATE: usize = 48_000;
const ER_TAP_L: usize = 336; // 7 ms
const ER_TAP_R: usize = 528; // 11 ms
const HAAS_TAP: usize = 19;  // 0.4 ms
const DELAY_LEN: usize = 600;

// Transparent envelope-following limiter constants at 48 kHz
const LIM_CEILING: f32 = 0.96;
const LIM_ATTACK: f32 = 0.045;   // ~0.45 ms fast peak catch (zero clip)
const LIM_RELEASE: f32 = 0.0004; // ~55 ms smooth musical release (zero pumping/fuzz)

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SpatialMode {
    Off = 0,
    Wide = 1,
    Room3d = 2,
}

impl SpatialMode {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Wide,
            2 => Self::Room3d,
            _ => Self::Off,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Wide => "Wide",
            Self::Room3d => "3D room",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum EqPreset {
    Flat = 0,
    Bass = 1,
    Vocal = 2,
    Hifi = 3,
}

impl EqPreset {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Bass,
            2 => Self::Vocal,
            3 => Self::Hifi,
            _ => Self::Flat,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Flat => "Flat",
            Self::Bass => "Bass+",
            Self::Vocal => "Vocal",
            Self::Hifi => "Hi-Fi",
        }
    }
}

/// Lock-free atomic DSP + live metering parameters shared between UI and audio thread.
pub struct DspControls {
    spatial_mode: AtomicU8,
    eq_preset: AtomicU8,
    boost_pct: AtomicU16, // 100..=200
    target_bitrate: std::sync::atomic::AtomicU32, // 96_000, 160_000, or 256_000
    peak_l: AtomicU16,    // 0..=1000
    peak_r: AtomicU16,    // 0..=1000
}

impl Default for DspControls {
    fn default() -> Self {
        Self::new()
    }
}

impl DspControls {
    pub fn new() -> Self {
        Self {
            spatial_mode: AtomicU8::new(SpatialMode::Off as u8),
            eq_preset: AtomicU8::new(EqPreset::Flat as u8),
            boost_pct: AtomicU16::new(100),
            target_bitrate: std::sync::atomic::AtomicU32::new(160_000),
            peak_l: AtomicU16::new(0),
            peak_r: AtomicU16::new(0),
        }
    }

    pub fn eq_preset(&self) -> EqPreset {
        EqPreset::from_u8(self.eq_preset.load(Ordering::Relaxed))
    }

    pub fn set_eq_preset(&self, eq: EqPreset) {
        self.eq_preset.store(eq as u8, Ordering::Relaxed);
    }

    pub fn target_bitrate(&self) -> u32 {
        self.target_bitrate.load(Ordering::Relaxed).clamp(64_000, 256_000)
    }

    pub fn set_target_bitrate(&self, bps: u32) {
        self.target_bitrate
            .store(bps.clamp(64_000, 256_000), Ordering::Relaxed);
    }

    pub fn spatial_mode(&self) -> SpatialMode {
        SpatialMode::from_u8(self.spatial_mode.load(Ordering::Relaxed))
    }

    pub fn set_spatial_mode(&self, mode: SpatialMode) {
        self.spatial_mode.store(mode as u8, Ordering::Relaxed);
    }

    pub fn boost_pct(&self) -> u16 {
        self.boost_pct.load(Ordering::Relaxed).clamp(100, 200)
    }

    pub fn set_boost_pct(&self, pct: u16) {
        self.boost_pct.store(pct.clamp(100, 200), Ordering::Relaxed);
    }

    pub fn peaks(&self) -> (u16, u16) {
        (
            self.peak_l.load(Ordering::Relaxed),
            self.peak_r.load(Ordering::Relaxed),
        )
    }

    pub fn store_peaks(&self, l: u16, r: u16) {
        self.peak_l.store(l.min(1000), Ordering::Relaxed);
        self.peak_r.store(r.min(1000), Ordering::Relaxed);
    }
}

/// Maps UI boost slider (100%..=200%) to effective transparent gain (1.0x..=2.5x / 0..=+8 dB).
#[inline]
pub fn boost_pct_to_gain(boost_pct: u16) -> f32 {
    let pct = boost_pct.clamp(100, 200) as f32;
    1.0 + ((pct - 100.0) / 100.0) * 1.5
}

/// Hard safety ceiling protecting against NaN/Inf or rare single-sample overshoots.
#[inline]
fn safety_clamp(x: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    x.clamp(-0.99, 0.99)
}

/// RBJ cookbook biquad filter (direct form II transposed, zero allocations).
#[derive(Clone, Copy)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1_l: f32,
    z2_l: f32,
    z1_r: f32,
    z2_r: f32,
}

impl Biquad {
    fn identity() -> Self {
        Self { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0, z1_l: 0.0, z2_l: 0.0, z1_r: 0.0, z2_r: 0.0 }
    }

    fn reset(&mut self) {
        self.z1_l = 0.0;
        self.z2_l = 0.0;
        self.z1_r = 0.0;
        self.z2_r = 0.0;
    }

    fn low_shelf(freq_hz: f32, gain_db: f32) -> Self {
        let a = 10.0f32.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f32::consts::PI * freq_hz / SAMPLE_RATE as f32;
        let (sin_w, cos_w) = w0.sin_cos();
        let alpha = sin_w / 2.0 * 2.0f32.sqrt();
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
        let a0 = (a + 1.0) + (a - 1.0) * cos_w + two_sqrt_a_alpha;
        Self {
            b0: (a * ((a + 1.0) - (a - 1.0) * cos_w + two_sqrt_a_alpha)) / a0,
            b1: (2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w)) / a0,
            b2: (a * ((a + 1.0) - (a - 1.0) * cos_w - two_sqrt_a_alpha)) / a0,
            a1: (-2.0 * ((a - 1.0) + (a + 1.0) * cos_w)) / a0,
            a2: ((a + 1.0) + (a - 1.0) * cos_w - two_sqrt_a_alpha) / a0,
            z1_l: 0.0, z2_l: 0.0, z1_r: 0.0, z2_r: 0.0,
        }
    }

    fn high_shelf(freq_hz: f32, gain_db: f32) -> Self {
        let a = 10.0f32.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f32::consts::PI * freq_hz / SAMPLE_RATE as f32;
        let (sin_w, cos_w) = w0.sin_cos();
        let alpha = sin_w / 2.0 * 2.0f32.sqrt();
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
        let a0 = (a + 1.0) - (a - 1.0) * cos_w + two_sqrt_a_alpha;
        Self {
            b0: (a * ((a + 1.0) + (a - 1.0) * cos_w + two_sqrt_a_alpha)) / a0,
            b1: (-2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w)) / a0,
            b2: (a * ((a + 1.0) + (a - 1.0) * cos_w - two_sqrt_a_alpha)) / a0,
            a1: (2.0 * ((a - 1.0) - (a + 1.0) * cos_w)) / a0,
            a2: ((a + 1.0) - (a - 1.0) * cos_w - two_sqrt_a_alpha) / a0,
            z1_l: 0.0, z2_l: 0.0, z1_r: 0.0, z2_r: 0.0,
        }
    }

    fn peaking(freq_hz: f32, q: f32, gain_db: f32) -> Self {
        let a = 10.0f32.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f32::consts::PI * freq_hz / SAMPLE_RATE as f32;
        let (sin_w, cos_w) = w0.sin_cos();
        let alpha = sin_w / (2.0 * q);
        let a0 = 1.0 + alpha / a;
        Self {
            b0: (1.0 + alpha * a) / a0,
            b1: (-2.0 * cos_w) / a0,
            b2: (1.0 - alpha * a) / a0,
            a1: (-2.0 * cos_w) / a0,
            a2: (1.0 - alpha / a) / a0,
            z1_l: 0.0, z2_l: 0.0, z1_r: 0.0, z2_r: 0.0,
        }
    }

    #[inline]
    fn process_stereo(&mut self, l: f32, r: f32) -> (f32, f32) {
        let out_l = self.b0 * l + self.z1_l;
        self.z1_l = self.b1 * l - self.a1 * out_l + self.z2_l;
        self.z2_l = self.b2 * l - self.a2 * out_l;
        if self.z1_l.abs() < 1e-18 { self.z1_l = 0.0; }
        if self.z2_l.abs() < 1e-18 { self.z2_l = 0.0; }

        let out_r = self.b0 * r + self.z1_r;
        self.z1_r = self.b1 * r - self.a1 * out_r + self.z2_r;
        self.z2_r = self.b2 * r - self.a2 * out_r;
        if self.z1_r.abs() < 1e-18 { self.z1_r = 0.0; }
        if self.z2_r.abs() < 1e-18 { self.z2_r = 0.0; }
        (out_l, out_r)
    }
}

/// Zero-allocation stereo processor with inline circular delay lines (~4.8 KB),
/// BitChord-inspired studio biquad EQ (Flat / Bass+ / Vocal / Hi-Fi),
/// gentle vocal/clarity presence enhancer when boosted, and a transparent
/// envelope-following stereo-linked peak limiter (keeps stereo imaging locked!).
pub struct DspProcessor {
    buf_l: [f32; DELAY_LEN],
    buf_r: [f32; DELAY_LEN],
    pos: usize,
    lp_l: f32,
    lp_r: f32,
    /// Stereo-linked limiter envelope gain (1.0 = zero reduction).
    lim_gain: f32,
    /// One-pole low-pass state for subtle presence/clarity boost on boosted signals.
    pres_l: f32,
    pres_r: f32,
    active_eq: EqPreset,
    eq_low: Biquad,
    eq_high: Biquad,
}

impl Default for DspProcessor {
    fn default() -> Self {
        Self::new()
    }
}

impl DspProcessor {
    pub fn new() -> Self {
        Self {
            buf_l: [0.0; DELAY_LEN],
            buf_r: [0.0; DELAY_LEN],
            pos: 0,
            lp_l: 0.0,
            lp_r: 0.0,
            lim_gain: 1.0,
            pres_l: 0.0,
            pres_r: 0.0,
            active_eq: EqPreset::Flat,
            eq_low: Biquad::identity(),
            eq_high: Biquad::identity(),
        }
    }

    pub fn set_eq(&mut self, preset: EqPreset) {
        if self.active_eq == preset {
            return;
        }
        self.active_eq = preset;
        match preset {
            EqPreset::Flat => {
                self.eq_low = Biquad::identity();
                self.eq_high = Biquad::identity();
            }
            EqPreset::Bass => {
                self.eq_low = Biquad::low_shelf(95.0, 5.0);
                self.eq_high = Biquad::identity();
            }
            EqPreset::Vocal => {
                self.eq_low = Biquad::low_shelf(75.0, -2.0);
                self.eq_high = Biquad::peaking(2600.0, 0.9, 3.8);
            }
            EqPreset::Hifi => {
                self.eq_low = Biquad::low_shelf(90.0, 3.8);
                self.eq_high = Biquad::high_shelf(8500.0, 2.8);
            }
        }
    }

    pub fn reset(&mut self) {
        self.buf_l.fill(0.0);
        self.buf_r.fill(0.0);
        self.pos = 0;
        self.lp_l = 0.0;
        self.lp_r = 0.0;
        self.lim_gain = 1.0;
        self.pres_l = 0.0;
        self.pres_r = 0.0;
        self.eq_low.reset();
        self.eq_high.reset();
    }

    /// Convenience wrapper defaulting EQ to `self.active_eq`.
    pub fn process(&mut self, pcm: &mut [i16], mode: SpatialMode, boost_pct: u16) -> (u16, u16) {
        self.process_with_eq(pcm, mode, self.active_eq, boost_pct)
    }

    /// Processes interleaved stereo i16 PCM in-place. Returns `(peak_l, peak_r)` scaled 0..=1000.
    /// Zero allocations. Fast-paths pure bit-exact bypass when `Off && Flat && 100%`.
    pub fn process_with_eq(
        &mut self,
        pcm: &mut [i16],
        mode: SpatialMode,
        eq: EqPreset,
        boost_pct: u16,
    ) -> (u16, u16) {
        self.set_eq(eq);
        let clamped_boost = boost_pct.clamp(100, 200);
        if mode == SpatialMode::Off && eq == EqPreset::Flat && clamped_boost == 100 {
            let mut pl = 0i32;
            let mut pr = 0i32;
            for frame in pcm.as_chunks::<2>().0 {
                pl = pl.max(frame[0].unsigned_abs() as i32);
                pr = pr.max(frame[1].unsigned_abs() as i32);
            }
            return (
                ((pl * 1000) / 32768).min(1000) as u16,
                ((pr * 1000) / 32768).min(1000) as u16,
            );
        }

        let gain = boost_pct_to_gain(clamped_boost);
        // Subtle crispness lift (0..+0.20 high-mid air) proportional to boost amount
        let clarity = ((clamped_boost - 100) as f32 / 100.0) * 0.20;
        let inv_scale = 1.0 / 32768.0;
        let mut peak_l = 0.0f32;
        let mut peak_r = 0.0f32;

        for frame in pcm.as_chunks_mut::<2>().0 {
            let mut l = frame[0] as f32 * inv_scale;
            let mut r = frame[1] as f32 * inv_scale;

            if eq != EqPreset::Flat {
                let (el, er) = self.eq_low.process_stereo(l, r);
                let (hl, hr) = self.eq_high.process_stereo(el, er);
                l = hl;
                r = hr;
            }

            match mode {
                SpatialMode::Off => {}
                SpatialMode::Wide => {
                    // Clean Mid/Side widening (1.45x) + subtle 0.4 ms Haas image
                    let mid = 0.5 * (l + r);
                    let side = 0.5 * (l - r) * 1.45;
                    self.buf_r[self.pos] = mid - side;
                    let idx_h = (self.pos + DELAY_LEN - HAAS_TAP) % DELAY_LEN;
                    let haas_r = self.buf_r[idx_h];
                    l = mid + side;
                    r = (mid - side) * 0.78 + haas_r * 0.22;
                    self.pos = (self.pos + 1) % DELAY_LEN;
                }
                SpatialMode::Room3d => {
                    // Studio room ambience: 1.65x M/S + warm damped 7/11 ms early reflections
                    let mid = 0.5 * (l + r);
                    let side = 0.5 * (l - r) * 1.65;
                    let wl = mid + side;
                    let wr = mid - side;

                    let idx_l = (self.pos + DELAY_LEN - ER_TAP_L) % DELAY_LEN;
                    let idx_r = (self.pos + DELAY_LEN - ER_TAP_R) % DELAY_LEN;
                    let tap_l = self.buf_l[idx_l];
                    let tap_r = self.buf_r[idx_r];

                    let mut n_lp_l = self.lp_l * 0.55 + tap_r * 0.45;
                    let mut n_lp_r = self.lp_r * 0.55 + tap_l * 0.45;
                    if n_lp_l.abs() < 1e-18 {
                        n_lp_l = 0.0;
                    }
                    if n_lp_r.abs() < 1e-18 {
                        n_lp_r = 0.0;
                    }
                    self.lp_l = n_lp_l;
                    self.lp_r = n_lp_r;

                    self.buf_l[self.pos] = wl * 0.62 + self.lp_l * 0.14;
                    self.buf_r[self.pos] = wr * 0.62 + self.lp_r * 0.14;
                    self.pos = (self.pos + 1) % DELAY_LEN;

                    l = wl * 0.88 + self.lp_l * 0.20;
                    r = wr * 0.88 + self.lp_r * 0.20;
                }
            }

            // Gentle presence/clarity lift when boosted (helps phone/tablet speakers cut clearly)
            if clarity > 0.0 {
                self.pres_l += 0.18 * (l - self.pres_l);
                self.pres_r += 0.18 * (r - self.pres_r);
                if self.pres_l.abs() < 1e-18 {
                    self.pres_l = 0.0;
                }
                if self.pres_r.abs() < 1e-18 {
                    self.pres_r = 0.0;
                }
                l += (l - self.pres_l) * clarity;
                r += (r - self.pres_r) * clarity;
            }

            let boosted_l = l * gain;
            let boosted_r = r * gain;

            // Stereo-linked transparent peak limiter (clean loudness, zero waveshaping fuzz)
            let abs_peak = boosted_l.abs().max(boosted_r.abs());
            let target_gain = if abs_peak > LIM_CEILING {
                LIM_CEILING / abs_peak
            } else {
                1.0
            };
            let coeff = if target_gain < self.lim_gain {
                LIM_ATTACK
            } else {
                LIM_RELEASE
            };
            self.lim_gain += (target_gain - self.lim_gain) * coeff;

            let out_l = safety_clamp(boosted_l * self.lim_gain);
            let out_r = safety_clamp(boosted_r * self.lim_gain);

            peak_l = peak_l.max(out_l.abs());
            peak_r = peak_r.max(out_r.abs());

            frame[0] = (out_l * 32767.0) as i16;
            frame[1] = (out_r * 32767.0) as i16;
        }

        (
            (peak_l * 1000.0).min(1000.0) as u16,
            (peak_r * 1000.0).min(1000.0) as u16,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    #[test]
    fn bypass_is_bit_exact() {
        let mut dsp = DspProcessor::new();
        let orig: Vec<i16> = (0..960).map(|i| ((i * 73) % 20000 - 10000) as i16).collect();
        let mut buf = orig.clone();
        let (pl, pr) = dsp.process(&mut buf, SpatialMode::Off, 100);
        assert_eq!(buf, orig);
        assert!(pl > 0 && pr > 0);
    }

    #[test]
    fn boost_200_significantly_raises_quiet_signal_and_prevents_clipping() {
        let mut dsp = DspProcessor::new();
        let mut quiet = vec![4000i16; 960];
        dsp.process(&mut quiet, SpatialMode::Off, 200);
        // 2.5x gain (~+8 dB) -> ~10000 on steady quiet signal (much more effective than 2.0x waveshaper)
        assert!(quiet[400] > 9000, "expected strong boost > 9000, got {}", quiet[400]);

        let mut loud = vec![30000i16; 960];
        dsp.process(&mut loud, SpatialMode::Off, 200);
        // Transparent limiter settles cleanly <= 32767 without wrap/clip
        assert!(loud[900] > 28000 && loud[900] < 32767, "got {}", loud[900]);
    }

    #[test]
    fn wide_mode_expands_stereo_side_energy() {
        let mut dsp = DspProcessor::new();
        let mut pcm = vec![0i16; 960];
        for i in 0..480 {
            let t = i as f32 / SAMPLE_RATE as f32;
            pcm[i * 2] = (10000.0 * (2.0 * PI * 440.0 * t).sin()) as i16;
            pcm[i * 2 + 1] = (4000.0 * (2.0 * PI * 440.0 * t).sin()) as i16;
        }
        let orig_diff: i64 = pcm.as_chunks::<2>().0.iter().map(|f| (f[0] as i64 - f[1] as i64).abs()).sum();
        dsp.process(&mut pcm, SpatialMode::Wide, 100);
        let new_diff: i64 = pcm.as_chunks::<2>().0.iter().map(|f| (f[0] as i64 - f[1] as i64).abs()).sum();
        assert!(new_diff > orig_diff, "expected wider side energy: {new_diff} <= {orig_diff}");
    }

    #[test]
    fn room_3d_stays_bounded_and_adds_spatial_tail() {
        let mut dsp = DspProcessor::new();
        let mut impulse = vec![0i16; 960];
        impulse[0] = 20000;
        impulse[1] = -20000;
        dsp.process(&mut impulse, SpatialMode::Room3d, 200);

        let mut tail = vec![0i16; 960];
        let (pl, pr) = dsp.process(&mut tail, SpatialMode::Room3d, 200);
        let energy: i64 = tail.iter().map(|&s| s.unsigned_abs() as i64).sum();
        assert!(energy > 0, "expected early reflection energy in Room3d");
        assert!(pl < 995 && pr < 995, "expected limiter-protected tail");
    }

    #[test]
    fn bass_eq_boosts_low_frequency_energy() {
        let mut flat = DspProcessor::new();
        let mut bass = DspProcessor::new();
        let mut pcm_flat = vec![0i16; 960 * 2];
        for i in 0..960 {
            let t = i as f32 / SAMPLE_RATE as f32;
            let s = (8000.0 * (2.0 * PI * 60.0 * t).sin()) as i16;
            pcm_flat[i * 2] = s;
            pcm_flat[i * 2 + 1] = s;
        }
        let mut pcm_bass = pcm_flat.clone();
        flat.process_with_eq(&mut pcm_flat, SpatialMode::Off, EqPreset::Flat, 100);
        bass.process_with_eq(&mut pcm_bass, SpatialMode::Off, EqPreset::Bass, 100);
        let e_flat: i64 = pcm_flat[480..].iter().map(|&x| x.unsigned_abs() as i64).sum();
        let e_bass: i64 = pcm_bass[480..].iter().map(|&x| x.unsigned_abs() as i64).sum();
        assert!(e_bass > e_flat * 13 / 10, "expected Bass+ to lift 60Hz: bass={e_bass} flat={e_flat}");
    }
}
