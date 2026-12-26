//! Audio capture abstraction, deterministic synthetic tone source (for E2E tests),
//! and Windows WASAPI shared-mode loopback capture with default-device hot-swap.

use crate::opus_codec::{CHANNELS, SAMPLE_RATE};
use std::f32::consts::PI;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub enum CapturedFrame {
    /// Interleaved stereo 16-bit PCM, length == frame_samples_per_ch * CHANNELS.
    Pcm(Vec<i16>),
    /// Silence/keepalive tick (sent periodically when no audio is playing).
    Silence,
}

pub trait AudioCapture: Send {
    fn start(&mut self, tx: mpsc::Sender<CapturedFrame>, stop: Arc<AtomicBool>) -> anyhow::Result<()>;
    fn current_device(&self) -> String;
}

/// Generates a clean continuous stereo sine wave (440 Hz Left, 880 Hz Right)
/// paced at real-time frame cadence for deterministic end-to-end verification.
pub struct SyntheticToneCapture {
    frame_ms: u16,
    freq_left_hz: f32,
    freq_right_hz: f32,
    amplitude: f32,
    silence_after: Option<Duration>,
}

impl SyntheticToneCapture {
    pub fn new(frame_ms: u16) -> Self {
        Self {
            frame_ms,
            freq_left_hz: 440.0,
            freq_right_hz: 880.0,
            amplitude: 0.5,
            silence_after: None,
        }
    }

    pub fn with_silence_after(mut self, d: Duration) -> Self {
        self.silence_after = Some(d);
        self
    }
}

impl AudioCapture for SyntheticToneCapture {
    fn start(&mut self, tx: mpsc::Sender<CapturedFrame>, stop: Arc<AtomicBool>) -> anyhow::Result<()> {
        let frame_samples = (SAMPLE_RATE as usize * self.frame_ms as usize) / 1000;
        let frame_dur = Duration::from_millis(self.frame_ms as u64);
        let freq_l = self.freq_left_hz;
        let freq_r = self.freq_right_hz;
        let amp = self.amplitude * i16::MAX as f32;
        let silence_after = self.silence_after;

        std::thread::Builder::new()
            .name("duosound-synth-capture".to_string())
            .spawn(move || {
                let start = Instant::now();
                let mut sample_idx: u64 = 0;
                let mut next_tick = Instant::now() + frame_dur;
                let mut silence_ticks = 0u64;

                while !stop.load(Ordering::Relaxed) {
                    let is_silent = silence_after.is_some_and(|d| start.elapsed() >= d);
                    let sent = if is_silent {
                        silence_ticks += 1;
                        // Emit silence keepalive every ~100 ms
                        let cadence = (100u64 / frame_dur.as_millis().max(1) as u64).max(1);
                        if silence_ticks.is_multiple_of(cadence) {
                            tx.try_send(CapturedFrame::Silence).is_ok()
                        } else {
                            true
                        }
                    } else {
                        let mut pcm = vec![0i16; frame_samples * CHANNELS];
                        for i in 0..frame_samples {
                            let t = (sample_idx + i as u64) as f32 / SAMPLE_RATE as f32;
                            pcm[i * 2] = (amp * (2.0 * PI * freq_l * t).sin()) as i16;
                            pcm[i * 2 + 1] = (amp * (2.0 * PI * freq_r * t).sin()) as i16;
                        }
                        sample_idx = sample_idx.wrapping_add(frame_samples as u64);
                        tx.try_send(CapturedFrame::Pcm(pcm)).is_ok()
                    };

                    if !sent && tx.is_closed() {
                        break;
                    }

                    let now = Instant::now();
                    if next_tick > now {
                        std::thread::sleep(next_tick - now);
                        next_tick += frame_dur;
                    } else {
                        // Reset pacing cleanly if thread slept long (avoids burst catch-up)
                        next_tick = now + frame_dur;
                    }
                }
            })?;
        Ok(())
    }

    fn current_device(&self) -> String {
        "Synthetic Test Tone (440 Hz L / 880 Hz R)".to_string()
    }
}

#[cfg(windows)]
mod win_wasapi {
    use super::*;
    use std::sync::Mutex;
    use tracing::{info, warn};
    use windows::core::{implement, PCWSTR};
    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator,
        IMMNotificationClient, IMMNotificationClient_Impl, MMDeviceEnumerator,
        AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
        AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, DEVICE_STATE, EDataFlow, ERole, WAVEFORMATEX,
        WAVE_FORMAT_PCM,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
    };

    #[implement(IMMNotificationClient)]
    struct DeviceChangeListener {
        changed: Arc<AtomicBool>,
    }

    impl IMMNotificationClient_Impl for DeviceChangeListener_Impl {
        fn OnDeviceStateChanged(
            &self,
            _pwstrdeviceid: &PCWSTR,
            _dwnewstate: DEVICE_STATE,
        ) -> windows::core::Result<()> {
            Ok(())
        }
        fn OnDeviceAdded(&self, _pwstrdeviceid: &PCWSTR) -> windows::core::Result<()> {
            Ok(())
        }
        fn OnDeviceRemoved(&self, _pwstrdeviceid: &PCWSTR) -> windows::core::Result<()> {
            Ok(())
        }
        fn OnDefaultDeviceChanged(
            &self,
            flow: EDataFlow,
            role: ERole,
            _pwstrdefaultdeviceid: &PCWSTR,
        ) -> windows::core::Result<()> {
            if flow == eRender && role == eConsole {
                info!("Default audio output device changed; scheduling WASAPI hot-swap");
                self.changed.store(true, Ordering::SeqCst);
            }
            Ok(())
        }
        fn OnPropertyValueChanged(
            &self,
            _pwstrdeviceid: &PCWSTR,
            _key: &PROPERTYKEY,
        ) -> windows::core::Result<()> {
            Ok(())
        }
    }

    pub struct WasapiLoopbackCapture {
        frame_ms: u16,
        device_label: Arc<Mutex<String>>,
    }

    impl WasapiLoopbackCapture {
        pub fn new(frame_ms: u16) -> Self {
            Self {
                frame_ms,
                device_label: Arc::new(Mutex::new("Default Windows Speakers".to_string())),
            }
        }
    }

    fn read_device_id(dev: &IMMDevice) -> String {
        unsafe {
            dev.GetId()
                .ok()
                .and_then(|pw| pw.to_string().ok())
                .unwrap_or_else(|| "Default Output".to_string())
        }
    }

    fn capture_session(
        enumerator: &IMMDeviceEnumerator,
        frame_samples: usize,
        tx: &mpsc::Sender<CapturedFrame>,
        stop: &Arc<AtomicBool>,
        changed: &Arc<AtomicBool>,
        device_label: &Arc<Mutex<String>>,
    ) -> anyhow::Result<()> {
        let dev = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole)? };
        let id = read_device_id(&dev);
        if let Ok(mut guard) = device_label.lock() {
            *guard = format!("WASAPI Loopback ({})", id.chars().take(28).collect::<String>());
        }
        info!("WASAPI loopback opened on device");

        let client: IAudioClient = unsafe { dev.Activate(CLSCTX_ALL, None)? };
        let fmt = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: CHANNELS as u16,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * (CHANNELS as u32) * 2,
            nBlockAlign: (CHANNELS * 2) as u16,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let flags = AUDCLNT_STREAMFLAGS_LOOPBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        // Tight 20 ms shared buffer prevents server-side latency buildup
        let buffer_duration_hns: i64 = 200_000;
        unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                buffer_duration_hns,
                0,
                &fmt,
                None,
            )?;
        }
        let capture: IAudioCaptureClient = unsafe { client.GetService()? };
        unsafe { client.Start()? };

        let frame_i16_len = frame_samples * CHANNELS;
        let mut accum: Vec<i16> = Vec::with_capacity(frame_i16_len * 4);
        let mut last_sent = Instant::now();
        let mut silent_since: Option<Instant> = None;

        let result = (|| -> anyhow::Result<()> {
            while !stop.load(Ordering::Relaxed) && !changed.load(Ordering::Acquire) {
                if tx.is_closed() {
                    break;
                }
                let next_frames = unsafe { capture.GetNextPacketSize()? };
                if next_frames == 0 {
                    if last_sent.elapsed() >= Duration::from_millis(100) {
                        let _ = tx.try_send(CapturedFrame::Silence);
                        last_sent = Instant::now();
                    }
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }

                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let mut frames_avail: u32 = 0;
                let mut buf_flags: u32 = 0;
                unsafe {
                    capture.GetBuffer(
                        &mut data_ptr,
                        &mut frames_avail,
                        &mut buf_flags,
                        None,
                        None,
                    )?;
                }

                let sample_count = frames_avail as usize * CHANNELS;
                let is_silent = (buf_flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
                if is_silent || data_ptr.is_null() {
                    let started_at = silent_since.get_or_insert_with(Instant::now);
                    if started_at.elapsed() < Duration::from_millis(200) {
                        accum.resize(accum.len() + sample_count, 0);
                    } else {
                        accum.clear();
                    }
                } else {
                    silent_since = None;
                    if let Some(byte_len) = sample_count.checked_mul(2) {
                        let bytes = unsafe { std::slice::from_raw_parts(data_ptr, byte_len) };
                        for &pair in bytes.as_chunks::<2>().0 {
                            accum.push(i16::from_le_bytes(pair));
                        }
                    }
                }

                unsafe { capture.ReleaseBuffer(frames_avail)? };

                while accum.len() >= frame_i16_len {
                    let frame: Vec<i16> = accum.drain(..frame_i16_len).collect();
                    let _ = tx.try_send(CapturedFrame::Pcm(frame));
                    last_sent = Instant::now();
                }

                // Emit keepalive even when WASAPI continues delivering SILENT buffers
                if last_sent.elapsed() >= Duration::from_millis(100) {
                    let _ = tx.try_send(CapturedFrame::Silence);
                    last_sent = Instant::now();
                }
            }
            Ok(())
        })();

        unsafe {
            let _ = client.Stop();
        }
        result
    }

    impl AudioCapture for WasapiLoopbackCapture {
        fn start(&mut self, tx: mpsc::Sender<CapturedFrame>, stop: Arc<AtomicBool>) -> anyhow::Result<()> {
            let frame_samples = (SAMPLE_RATE as usize * self.frame_ms as usize) / 1000;
            let device_label = Arc::clone(&self.device_label);
            std::thread::Builder::new()
                .name("duosound-wasapi-capture".to_string())
                .spawn(move || {
                    // Elevate audio capture thread priority so OS scheduling never causes packet bursts
                    unsafe {
                        let _ = windows::Win32::System::Threading::SetThreadPriority(
                            windows::Win32::System::Threading::GetCurrentThread(),
                            windows::Win32::System::Threading::THREAD_PRIORITY_HIGHEST,
                        );
                    }
                    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                    let com_init_ok = hr.is_ok();
                    if !com_init_ok {
                        warn!("CoInitializeEx failed in WASAPI thread: {:?}", hr);
                    }

                    // Inner scope ensures COM objects drop strictly before CoUninitialize().
                    {
                        let changed = Arc::new(AtomicBool::new(false));
                        let listener: IMMNotificationClient = DeviceChangeListener {
                            changed: Arc::clone(&changed),
                        }
                        .into();

                        let enumerator_res: windows::core::Result<IMMDeviceEnumerator> =
                            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) };
                        match enumerator_res {
                            Ok(enumerator) => {
                                let registered = unsafe {
                                    enumerator.RegisterEndpointNotificationCallback(&listener)
                                };
                                if registered.is_err() {
                                    warn!("Failed to register endpoint change callback");
                                }

                                while !stop.load(Ordering::Relaxed) && !tx.is_closed() {
                                    changed.store(false, Ordering::SeqCst);
                                    if let Err(e) = capture_session(
                                        &enumerator,
                                        frame_samples,
                                        &tx,
                                        &stop,
                                        &changed,
                                        &device_label,
                                    ) {
                                        warn!("WASAPI capture error (will retry): {e}");
                                        let _ = tx.try_send(CapturedFrame::Silence);
                                        std::thread::sleep(Duration::from_millis(250));
                                    } else if changed.load(Ordering::Acquire) {
                                        let _ = tx.try_send(CapturedFrame::Silence);
                                        std::thread::sleep(Duration::from_millis(80));
                                    }
                                }

                                if registered.is_ok() {
                                    unsafe {
                                        let _ = enumerator
                                            .UnregisterEndpointNotificationCallback(&listener);
                                    }
                                }
                            }
                            Err(e) => warn!("CoCreateInstance(MMDeviceEnumerator) failed: {e}"),
                        }
                    }

                    if com_init_ok {
                        unsafe { CoUninitialize() };
                    }
                })?;
            Ok(())
        }

        fn current_device(&self) -> String {
            self.device_label
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|_| "WASAPI Loopback".to_string())
        }
    }
}

#[cfg(windows)]
pub use win_wasapi::WasapiLoopbackCapture;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn synthetic_tone_emits_480_stereo_samples_and_silence() {
        let mut cap = SyntheticToneCapture::new(10).with_silence_after(Duration::from_millis(60));
        let (tx, mut rx) = mpsc::channel(64);
        let stop = Arc::new(AtomicBool::new(false));
        cap.start(tx, Arc::clone(&stop)).unwrap();

        let mut pcm_frames = 0;
        let mut silence_frames = 0;
        let deadline = Instant::now() + Duration::from_millis(450);
        while Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(120), rx.recv()).await {
                Ok(Some(CapturedFrame::Pcm(pcm))) => {
                    assert_eq!(pcm.len(), 960);
                    pcm_frames += 1;
                }
                Ok(Some(CapturedFrame::Silence)) => {
                    silence_frames += 1;
                    if silence_frames >= 1 {
                        break;
                    }
                }
                _ => break,
            }
        }
        stop.store(true, Ordering::Relaxed);
        assert!(pcm_frames >= 2, "expected pcm frames, got {pcm_frames}");
        assert!(silence_frames >= 1, "expected silence keepalive after tone");
    }
}
