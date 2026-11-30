use std::{
    env,
    path::PathBuf,
    sync::{Arc, Mutex},
};
#[cfg(not(target_env = "ohos"))]
use std::{num::NonZero, path::Path, time::Duration};

use anyhow::{Context, Result};
#[cfg(target_env = "ohos")]
use audio::DeviceId;
#[cfg(not(target_env = "ohos"))]
use cpal::DeviceId;
#[cfg(not(target_env = "ohos"))]
use cpal::traits::{DeviceTrait, StreamTrait};
#[cfg(target_env = "ohos")]
use rodio::{Source as _, buffer::SamplesBuffer};
#[cfg(not(target_env = "ohos"))]
use rodio::{buffer::SamplesBuffer, conversions::SampleTypeConverter};
#[cfg(not(target_env = "ohos"))]
use util::ResultExt;

#[cfg(target_env = "ohos")]
pub struct CaptureInput {
    pub name: String,
    pub input_device: Option<DeviceId>,
    channels: rodio::ChannelCount,
    sample_rate: rodio::SampleRate,
    samples: Arc<Mutex<Vec<f32>>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    reader_thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(target_env = "ohos")]
impl CaptureInput {
    pub fn start(input_device: Option<DeviceId>) -> anyhow::Result<Self> {
        let mut stream = audio::open_input_stream(input_device.clone())?;
        let channels = stream.channels();
        let sample_rate = stream.sample_rate();
        let name = input_device
            .as_ref()
            .map(|id| id.to_string())
            .unwrap_or_else(|| "OHOS".to_string());
        let samples = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let thread_samples = samples.clone();
        let thread_stop = stop.clone();
        let reader_thread = std::thread::Builder::new()
            .name("OhosAudioRecord".into())
            .spawn(move || {
                while !thread_stop.load(std::sync::atomic::Ordering::Acquire) {
                    let Some(sample) = stream.next() else {
                        break;
                    };
                    if let Ok(mut guard) = thread_samples.lock() {
                        guard.push(sample);
                    }
                }
            })
            .context("Failed to spawn OHOS audio recording thread")?;
        Ok(Self {
            name,
            input_device,
            channels,
            sample_rate,
            samples,
            stop,
            reader_thread: Some(reader_thread),
        })
    }

    pub fn finish(mut self) -> Result<PathBuf> {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(handle) = self.reader_thread.take() {
            let _ = handle.join();
        }
        let samples = std::mem::take(
            &mut *self
                .samples
                .lock()
                .map_err(|_| anyhow::anyhow!("Audio recording buffer lock poisoned"))?,
        );
        let safe_name: String = self
            .name
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                    ch
                } else {
                    '_'
                }
            })
            .collect();
        let path = env::temp_dir().join(format!("test_recording_{safe_name}.wav"));
        let mut buffer = SamplesBuffer::new(self.channels, self.sample_rate, samples);
        rodio::wav_to_file(&mut buffer, &path)
            .map_err(|error| anyhow::anyhow!("Failed to write wav file: {error}"))?;
        log::info!("Test recording written to: {}", path.display());
        Ok(path)
    }
}

#[cfg(target_env = "ohos")]
impl Drop for CaptureInput {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(handle) = self.reader_thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(not(target_env = "ohos"))]
pub struct CaptureInput {
    pub name: String,
    pub input_device: Option<DeviceId>,
    config: cpal::SupportedStreamConfig,
    samples: Arc<Mutex<Vec<i16>>>,
    _stream: cpal::Stream,
}

#[cfg(not(target_env = "ohos"))]
impl CaptureInput {
    pub fn start(input_device: Option<DeviceId>) -> anyhow::Result<Self> {
        let (device, config) = crate::default_device(true, input_device.as_ref())?;
        let name = device
            .description()
            .map(|desc| desc.name().to_string())
            .unwrap_or("<unknown>".to_string());
        log::info!("Using microphone: {}", name);

        let samples = Arc::new(Mutex::new(Vec::new()));
        let stream = start_capture(device, config, samples.clone())?;

        Ok(Self {
            name,
            input_device,
            _stream: stream,
            config,
            samples,
        })
    }

    pub fn finish(self) -> Result<PathBuf> {
        let name = self.name;
        let mut path = env::current_dir().context("Could not get current dir")?;
        path.push(&format!("test_recording_{name}.wav"));
        log::info!("Test recording written to: {}", path.display());
        write_out(self.samples, self.config, &path)?;
        Ok(path)
    }
}

#[cfg(not(target_env = "ohos"))]
fn start_capture(
    device: cpal::Device,
    config: cpal::SupportedStreamConfig,
    samples: Arc<Mutex<Vec<i16>>>,
) -> Result<cpal::Stream> {
    let stream = device
        .build_input_stream_raw(
            config.config(),
            config.sample_format(),
            move |data, _: &_| {
                let data = crate::get_sample_data(config.sample_format(), data).log_err();
                let Some(data) = data else {
                    return;
                };
                samples
                    .try_lock()
                    .expect("Only locked after stream ends")
                    .extend_from_slice(&data);
            },
            |err| log::error!("error capturing audio track: {:?}", err),
            Some(Duration::from_millis(100)),
        )
        .context("failed to build input stream")?;

    stream.play()?;
    Ok(stream)
}

#[cfg(not(target_env = "ohos"))]
fn write_out(
    samples: Arc<Mutex<Vec<i16>>>,
    config: cpal::SupportedStreamConfig,
    path: &Path,
) -> Result<()> {
    let samples = std::mem::take(
        &mut *samples
            .try_lock()
            .expect("Stream has ended, callback cant hold the lock"),
    );
    let samples: Vec<f32> = SampleTypeConverter::<_, f32>::new(samples.into_iter()).collect();
    let mut samples = SamplesBuffer::new(
        NonZero::new(config.channels()).expect("config channel is never zero"),
        NonZero::new(config.sample_rate()).expect("config sample_rate is never zero"),
        samples,
    );
    match rodio::wav_to_file(&mut samples, path) {
        Ok(_) => Ok(()),
        Err(e) => Err(anyhow::anyhow!("Failed to write wav file: {}", e)),
    }
}
