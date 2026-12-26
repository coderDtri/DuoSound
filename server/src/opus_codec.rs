//! Safe Rust wrapper around the official statically linked libopus 1.5.2 C API.
//! Configured for 48 kHz stereo real-time LAN streaming (10 ms or 20 ms frames).

use std::ffi::c_int;
use std::ptr;
use thiserror::Error;

pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;
pub const MAX_PACKET_BYTES: usize = 1276;

const OPUS_OK: c_int = 0;
/// Full psychoacoustic music/audio tuning — dramatically richer highs & stereo than RESTRICTED_LOWDELAY.
const OPUS_APPLICATION_AUDIO: c_int = 2049;
const OPUS_SET_BITRATE_REQUEST: c_int = 4002;
const OPUS_SET_COMPLEXITY_REQUEST: c_int = 4010;
const OPUS_SET_INBAND_FEC_REQUEST: c_int = 4012;
const OPUS_SET_PACKET_LOSS_PERC_REQUEST: c_int = 4014;
const OPUS_SET_DTX_REQUEST: c_int = 4016;
const OPUS_SET_VBR_REQUEST: c_int = 4006;
const OPUS_SET_FORCE_CHANNELS_REQUEST: c_int = 4022;

#[repr(C)]
struct OpusEncoderRaw {
    _private: [u8; 0],
}

#[repr(C)]
struct OpusDecoderRaw {
    _private: [u8; 0],
}

extern "C" {
    fn opus_encoder_create(
        fs: i32,
        channels: c_int,
        application: c_int,
        error: *mut c_int,
    ) -> *mut OpusEncoderRaw;
    fn opus_encoder_ctl(st: *mut OpusEncoderRaw, request: c_int, ...) -> c_int;
    fn opus_encode(
        st: *mut OpusEncoderRaw,
        pcm: *const i16,
        frame_size: c_int,
        data: *mut u8,
        max_data_bytes: i32,
    ) -> i32;
    fn opus_encoder_destroy(st: *mut OpusEncoderRaw);

    fn opus_decoder_create(fs: i32, channels: c_int, error: *mut c_int) -> *mut OpusDecoderRaw;
    fn opus_decode(
        st: *mut OpusDecoderRaw,
        data: *const u8,
        len: i32,
        pcm: *mut i16,
        frame_size: c_int,
        decode_fec: c_int,
    ) -> c_int;
    fn opus_decoder_destroy(st: *mut OpusDecoderRaw);
}

#[derive(Debug, Error)]
pub enum OpusError {
    #[error("libopus error code {0}")]
    Code(c_int),
    #[error("invalid frame size {0} ms (supported: 10, 20)")]
    InvalidFrameMs(u16),
    #[error("expected {expected} PCM samples, got {actual}")]
    InvalidPcmLength { expected: usize, actual: usize },
}

pub struct Encoder {
    raw: *mut OpusEncoderRaw,
    frame_samples_per_ch: usize,
}

// SAFETY: OpusEncoderRaw is internally single-owner and never shares global mutable state.
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new(bitrate_bps: u32, frame_ms: u16) -> Result<Self, OpusError> {
        if frame_ms != 10 && frame_ms != 20 {
            return Err(OpusError::InvalidFrameMs(frame_ms));
        }
        let mut err: c_int = 0;
        let raw = unsafe {
            opus_encoder_create(
                SAMPLE_RATE as i32,
                CHANNELS as c_int,
                OPUS_APPLICATION_AUDIO,
                &mut err,
            )
        };
        if raw.is_null() || err != OPUS_OK {
            return Err(OpusError::Code(err));
        }
        let enc = Self {
            raw,
            frame_samples_per_ch: (SAMPLE_RATE as usize * frame_ms as usize) / 1000,
        };
        enc.set_bitrate(bitrate_bps)?;
        unsafe {
            // Higher complexity (7) sharpens highs & stereo separation while staying < 2% CPU
            let _ = opus_encoder_ctl(enc.raw, OPUS_SET_COMPLEXITY_REQUEST, 7 as c_int);
            let _ = opus_encoder_ctl(enc.raw, OPUS_SET_VBR_REQUEST, 1 as c_int);
            let _ = opus_encoder_ctl(enc.raw, OPUS_SET_INBAND_FEC_REQUEST, 1 as c_int);
            let _ = opus_encoder_ctl(enc.raw, OPUS_SET_PACKET_LOSS_PERC_REQUEST, 12 as c_int);
            let _ = opus_encoder_ctl(enc.raw, OPUS_SET_DTX_REQUEST, 0 as c_int);
            // Preserve true stereo imaging at all bitrates (never collapse to mono)
            let _ = opus_encoder_ctl(enc.raw, OPUS_SET_FORCE_CHANNELS_REQUEST, 2 as c_int);
        }
        Ok(enc)
    }

    /// Dynamically tunes in-band FEC strength when mobile hotspot packet loss rises or clears.
    pub fn set_packet_loss_perc(&self, loss_perc: u8) -> Result<(), OpusError> {
        let clamped = loss_perc.clamp(0, 30) as c_int;
        let rc = unsafe { opus_encoder_ctl(self.raw, OPUS_SET_PACKET_LOSS_PERC_REQUEST, clamped) };
        if rc != OPUS_OK {
            return Err(OpusError::Code(rc));
        }
        Ok(())
    }

    pub fn set_bitrate(&self, bitrate_bps: u32) -> Result<(), OpusError> {
        let clamped = bitrate_bps.clamp(32_000, 256_000) as i32;
        let rc = unsafe { opus_encoder_ctl(self.raw, OPUS_SET_BITRATE_REQUEST, clamped) };
        if rc != OPUS_OK {
            return Err(OpusError::Code(rc));
        }
        Ok(())
    }

    pub fn frame_samples_per_ch(&self) -> usize {
        self.frame_samples_per_ch
    }

    pub fn encode(&mut self, pcm: &[i16], out: &mut [u8]) -> Result<usize, OpusError> {
        let expected = self.frame_samples_per_ch * CHANNELS;
        if pcm.len() != expected {
            return Err(OpusError::InvalidPcmLength {
                expected,
                actual: pcm.len(),
            });
        }
        let n = unsafe {
            opus_encode(
                self.raw,
                pcm.as_ptr(),
                self.frame_samples_per_ch as c_int,
                out.as_mut_ptr(),
                out.len().min(i32::MAX as usize) as i32,
            )
        };
        if n < 0 {
            return Err(OpusError::Code(n));
        }
        Ok(n as usize)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { opus_encoder_destroy(self.raw) };
            self.raw = ptr::null_mut();
        }
    }
}

pub struct Decoder {
    raw: *mut OpusDecoderRaw,
    frame_samples_per_ch: usize,
}

unsafe impl Send for Decoder {}

impl Decoder {
    pub fn new(frame_ms: u16) -> Result<Self, OpusError> {
        if frame_ms != 10 && frame_ms != 20 {
            return Err(OpusError::InvalidFrameMs(frame_ms));
        }
        let mut err: c_int = 0;
        let raw = unsafe { opus_decoder_create(SAMPLE_RATE as i32, CHANNELS as c_int, &mut err) };
        if raw.is_null() || err != OPUS_OK {
            return Err(OpusError::Code(err));
        }
        Ok(Self {
            raw,
            frame_samples_per_ch: (SAMPLE_RATE as usize * frame_ms as usize) / 1000,
        })
    }

    pub fn decode(&mut self, packet: &[u8], pcm_out: &mut [i16], fec: bool) -> Result<usize, OpusError> {
        let expected = self.frame_samples_per_ch * CHANNELS;
        if pcm_out.len() < expected {
            return Err(OpusError::InvalidPcmLength {
                expected,
                actual: pcm_out.len(),
            });
        }
        let n = unsafe {
            opus_decode(
                self.raw,
                packet.as_ptr(),
                packet.len().min(i32::MAX as usize) as i32,
                pcm_out.as_mut_ptr(),
                self.frame_samples_per_ch as c_int,
                if fec { 1 } else { 0 },
            )
        };
        if n < 0 {
            return Err(OpusError::Code(n));
        }
        Ok(n as usize)
    }

    /// Packet Loss Concealment (PLC) for a missing packet.
    pub fn decode_plc(&mut self, pcm_out: &mut [i16]) -> Result<usize, OpusError> {
        let expected = self.frame_samples_per_ch * CHANNELS;
        if pcm_out.len() < expected {
            return Err(OpusError::InvalidPcmLength {
                expected,
                actual: pcm_out.len(),
            });
        }
        let n = unsafe {
            opus_decode(
                self.raw,
                ptr::null(),
                0,
                pcm_out.as_mut_ptr(),
                self.frame_samples_per_ch as c_int,
                0,
            )
        };
        if n < 0 {
            return Err(OpusError::Code(n));
        }
        Ok(n as usize)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { opus_decoder_destroy(self.raw) };
            self.raw = ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    #[test]
    fn encode_decode_sine_wave_preserves_signal() {
        let mut enc = Encoder::new(128_000, 10).unwrap();
        let mut dec = Decoder::new(10).unwrap();
        let frames = enc.frame_samples_per_ch();
        assert_eq!(frames, 480);

        let mut packet = [0u8; MAX_PACKET_BYTES];
        let mut pcm_out = vec![0i16; frames * CHANNELS];
        let mut peak_l = 0i32;
        let mut peak_r = 0i32;

        // Warm up 10 frames so encoder settles
        for f in 0..10 {
            let mut pcm_in = vec![0i16; frames * CHANNELS];
            for i in 0..frames {
                let t = (f * frames + i) as f32 / SAMPLE_RATE as f32;
                pcm_in[i * 2] = (16000.0 * (2.0 * PI * 440.0 * t).sin()) as i16;
                pcm_in[i * 2 + 1] = (16000.0 * (2.0 * PI * 880.0 * t).sin()) as i16;
            }
            let len = enc.encode(&pcm_in, &mut packet).unwrap();
            assert!(len > 10 && len < 400, "unexpected opus packet size: {len}");
            let decoded = dec.decode(&packet[..len], &mut pcm_out, false).unwrap();
            assert_eq!(decoded, frames);
            if f >= 5 {
                for i in 0..frames {
                    peak_l = peak_l.max(pcm_out[i * 2].unsigned_abs() as i32);
                    peak_r = peak_r.max(pcm_out[i * 2 + 1].unsigned_abs() as i32);
                }
            }
        }
        assert!(peak_l > 8000, "left channel signal lost: peak={peak_l}");
        assert!(peak_r > 8000, "right channel signal lost: peak={peak_r}");

        // Verify PLC produces valid non-panicking output
        let plc_samples = dec.decode_plc(&mut pcm_out).unwrap();
        assert_eq!(plc_samples, frames);
    }

    #[test]
    fn rejects_invalid_frame_size() {
        assert!(matches!(
            Encoder::new(128_000, 15),
            Err(OpusError::InvalidFrameMs(15))
        ));
        assert!(matches!(
            Decoder::new(5),
            Err(OpusError::InvalidFrameMs(5))
        ));
    }
}
