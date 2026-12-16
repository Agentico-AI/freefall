//! Push to talk: the default microphone through WASAPI (shared mode), only
//! while a person holds the talk key or the Talk button is on. Windows shows
//! its microphone-in-use icon meanwhile. Nothing is kept after `finish`.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eCapture, eConsole,
};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};

use crate::audio;

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
/// AUDCLNT_BUFFERFLAGS_SILENT: the packet is silence, whatever its bytes say.
const SILENT: u32 = 0x2;

pub struct Recording {
    stop: Arc<AtomicBool>,
    level: Arc<AtomicU32>,
    thread: Option<JoinHandle<Result<Vec<u8>, String>>>,
}

/// The sample layout of the device's mix format.
#[derive(Clone, Copy)]
enum Sample {
    F32,
    I16,
}

impl Recording {
    /// Start recording from the default microphone. Fails at once if there
    /// is none or Windows refuses access (Settings > Privacy > Microphone).
    pub fn start() -> Result<Recording, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let level = Arc::new(AtomicU32::new(0));
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let (s, l) = (stop.clone(), level.clone());
        let thread = std::thread::Builder::new()
            .name("freefall-mic".into())
            .spawn(move || record(&s, &l, ready_tx))
            .map_err(|e| format!("microphone: {e}"))?;
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Recording {
                stop,
                level,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => Err("microphone: it did not start".into()),
        }
    }

    /// The latest loudness, 0.0..=1.0.
    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }

    /// Stop and return the recording as PCM16 24 kHz mono bytes.
    pub fn finish(mut self) -> Result<Vec<u8>, String> {
        self.stop.store(true, Ordering::SeqCst);
        self.thread
            .take()
            .map(|t| t.join().unwrap_or_else(|_| Err("microphone: the recorder crashed".into())))
            .unwrap_or_else(|| Ok(Vec::new()))
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn record(stop: &AtomicBool, level: &AtomicU32, ready: mpsc::Sender<Result<(), String>>) -> Result<Vec<u8>, String> {
    let fail = |ready: &mpsc::Sender<Result<(), String>>, e: String| {
        let _ = ready.send(Err(e.clone()));
        Err(e)
    };
    // SAFETY: COM on this thread; every interface is used and released here,
    // and the mix format block is freed with CoTaskMemFree.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let setup = || -> windows::core::Result<(IAudioClient, IAudioCaptureClient, u16, u32, Sample)> {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = devices.GetDefaultAudioEndpoint(eCapture, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let fmt = client.GetMixFormat()?;
            let f: WAVEFORMATEX = *fmt;
            let sample = match f.wFormatTag {
                WAVE_FORMAT_IEEE_FLOAT => Sample::F32,
                WAVE_FORMAT_PCM if f.wBitsPerSample == 16 => Sample::I16,
                WAVE_FORMAT_EXTENSIBLE => {
                    let ext = *(fmt as *const WAVEFORMATEXTENSIBLE);
                    // The SubFormat GUID's first field: 3 is float, 1 is PCM.
                    match (ext.SubFormat.data1, f.wBitsPerSample) {
                        (3, 32) => Sample::F32,
                        (1, 16) => Sample::I16,
                        _ => {
                            CoTaskMemFree(Some(fmt as *const _));
                            return Err(windows::core::Error::from_hresult(windows::core::HRESULT(-1)));
                        }
                    }
                }
                _ => {
                    CoTaskMemFree(Some(fmt as *const _));
                    return Err(windows::core::Error::from_hresult(windows::core::HRESULT(-1)));
                }
            };
            // 200 ms buffer, in 100 ns units.
            let init = client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 2_000_000, 0, fmt, None);
            CoTaskMemFree(Some(fmt as *const _));
            init?;
            let capture: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            Ok((client, capture, f.nChannels, f.nSamplesPerSec, sample))
        };
        let (client, capture, channels, rate, sample) = match setup() {
            Ok(v) => v,
            Err(e) => {
                return fail(
                    &ready,
                    format!(
                        "No microphone Freefall can use ({}). Check Settings > Privacy & security > Microphone.",
                        e.code()
                    ),
                );
            }
        };
        let _ = ready.send(Ok(()));
        let max = (rate as usize) * (channels as usize) * audio::MAX_SECONDS as usize;
        let mut samples: Vec<f32> = Vec::new();
        while !stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(10));
            loop {
                let Ok(n) = capture.GetNextPacketSize() else { break };
                if n == 0 {
                    break;
                }
                let mut data = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                if capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None).is_err() {
                    break;
                }
                let count = frames as usize * channels as usize;
                let start = samples.len();
                if flags & SILENT != 0 || data.is_null() {
                    samples.extend(std::iter::repeat_n(0.0, count));
                } else {
                    match sample {
                        Sample::F32 => {
                            samples.extend_from_slice(std::slice::from_raw_parts(data as *const f32, count))
                        }
                        Sample::I16 => samples.extend(
                            std::slice::from_raw_parts(data as *const i16, count)
                                .iter()
                                .map(|&s| s as f32 / i16::MAX as f32),
                        ),
                    }
                }
                let _ = capture.ReleaseBuffer(frames);
                level.store(audio::level(&samples[start..]).to_bits(), Ordering::Relaxed);
                if samples.len() > max {
                    samples.truncate(max);
                    stop.store(true, Ordering::SeqCst);
                    break;
                }
            }
        }
        let _ = client.Stop();
        let pcm = audio::to_bytes(&audio::to_mono_24k(&samples, channels, rate));
        Ok(pcm)
    }
}
