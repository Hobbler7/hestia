//! Desktop PCM playback, with position-aware surround on Linux (ALSA) and
//! Windows (WASAPI through cpal, whose 5.1 and 7.1 channel orders are
//! GameStream's own).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use log::{info, warn};

use crate::audio_fifo::SAMPLE_RATE;
use crate::audio_playback::{PcmOutput, PcmReader};

#[derive(Default)]
pub struct CpalOutput {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl PcmOutput for CpalOutput {
    fn start(&mut self, reader: PcmReader) -> Result<(), String> {
        self.stop();
        self.stop.store(false, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        let stop = self.stop.clone();
        self.thread = Some(
            std::thread::Builder::new()
                .name("hestia-audio-out".into())
                .spawn(move || run_output(reader, stop, tx))
                .map_err(|e| e.to_string())?,
        );
        rx.recv().unwrap_or_else(|_| Err("audio thread exited".into()))
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

impl Drop for CpalOutput {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The device buffer asked for stereo output: 20 ms, the ALSA surround
/// output's four 5 ms periods. Left to its default, ALSA on PipeWire hands
/// out 2048-frame periods (43 ms each) and drives the whole audio graph at
/// a 1024-frame quantum, so every sound left the device 60 ms or more after
/// it was decoded, and the playback buffer, read 43 ms at a time, grew its
/// target to match.
const DEVICE_BUFFER_FRAMES: u32 = SAMPLE_RATE / 1000 * 20;

/// [`DEVICE_BUFFER_FRAMES`], within what the device takes.
fn device_buffer(supported: &cpal::SupportedBufferSize) -> cpal::BufferSize {
    match *supported {
        cpal::SupportedBufferSize::Range { min, max } if min <= max => {
            cpal::BufferSize::Fixed(DEVICE_BUFFER_FRAMES.clamp(min, max))
        }
        _ => cpal::BufferSize::Fixed(DEVICE_BUFFER_FRAMES),
    }
}

/// The playback callback runs on the audio backend's own thread, which an
/// audio server may not have raised: raise it from its first call, on a
/// helper thread so the callback itself never waits.
fn raise_callback_once() {
    thread_local! {
        static RAISED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if !RAISED.replace(true) {
        hestia_stream::thread_priority::raise_in_background(
            "audio playback callback",
            hestia_stream::thread_priority::Role::Audio,
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Output {
    #[cfg(any(target_os = "linux", windows))]
    Surround,
    CpalFixed,
    CpalDefault,
    #[cfg(target_os = "linux")]
    AlsaStereo,
}

impl Output {
    // Some devices accept a fixed buffer but fail as soon as playback starts.
    // If CPAL's default also fails, use ALSA's PCM recovery path on Linux.
    fn fallback(self) -> Self {
        match self {
            #[cfg(any(target_os = "linux", windows))]
            Self::Surround => Self::CpalFixed,
            #[cfg(target_os = "linux")]
            Self::CpalDefault => Self::AlsaStereo,
            _ => Self::CpalDefault,
        }
    }

    fn play(self, reader: &PcmReader, stop: &AtomicBool, started: impl FnOnce()) -> Result<(), String> {
        #[cfg(target_os = "linux")]
        if matches!(self, Self::Surround | Self::AlsaStereo) {
            let channels = if self == Self::Surround { reader.channels() } else { 2 };
            let output = crate::alsa_surround::SurroundOutput::open(channels)?;
            started();
            return output.play(reader, stop).map_err(|e| e.to_string());
        }
        // WASAPI shares the device at the speaker layout set in Windows'
        // sound settings: a 5.1 or 7.1 layout takes the channels in place.
        #[cfg(windows)]
        if self == Self::Surround {
            return play_cpal(reader, stop, true, surround_layouts(reader.channels()), started);
        }
        play_cpal(reader, stop, self == Self::CpalFixed, &[], started)
    }
}

/// Device channel counts that keep a `channels`-channel stream's speaker
/// positions, best first (7.1 folds its side pair into 5.1's surrounds).
#[cfg_attr(not(windows), allow(dead_code))]
fn surround_layouts(channels: usize) -> &'static [u16] {
    match channels {
        8 => &[8, 6],
        6 => &[6],
        _ => &[],
    }
}

const FIRST_RETRY: Duration = Duration::from_millis(100);
const MAX_RETRY: Duration = Duration::from_secs(5);

fn run_output(reader: PcmReader, stop: Arc<AtomicBool>, ready: mpsc::Sender<Result<(), String>>) {
    let mut output = Output::CpalFixed;
    #[cfg(any(target_os = "linux", windows))]
    if reader.channels() > 2 {
        output = Output::Surround;
    }
    let mut ready = Some(ready);
    let mut delay = FIRST_RETRY;
    while !stop.load(Ordering::Relaxed) {
        let mut opened = None;
        let result = output.play(&reader, &stop, || {
            opened = Some(Instant::now());
            if let Some(tx) = ready.take() {
                let _ = tx.send(Ok(()));
            } else {
                reader.stats().reopened.fetch_add(1, Ordering::Relaxed);
            }
        });
        // The old stream and its callback thread are gone before any retry.
        let Err(error) = result else { return };
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let next = output.fallback();
        if let Some(tx) = &ready {
            // Keep setup synchronous. Never make the network thread wait for retries.
            if output == Output::CpalDefault {
                let _ = tx.send(Err(format!("audio output: {error}")));
                return;
            }
            info!("audio output: {output:?} unavailable ({error}), trying {next:?}");
        } else {
            if let Some(start) = opened {
                reader.stats().output_errors.fetch_add(1, Ordering::Relaxed);
                if start.elapsed() >= MAX_RETRY {
                    delay = FIRST_RETRY;
                }
            }
            warn!("audio output: {output:?} failed ({error}), retrying {next:?} in {delay:?}");
            let deadline = Instant::now() + delay;
            while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
                thread::park_timeout(deadline.saturating_duration_since(Instant::now()));
            }
            delay = (delay * 2).min(MAX_RETRY);
        }
        output = next;
    }
}

// CPAL may report POLLERR continuously from its worker. Hand just the first
// failure to the stream owner, which can safely drop and join that worker.
fn error_callback(error: Arc<OnceLock<cpal::StreamError>>) -> impl FnMut(cpal::StreamError) + Send + 'static {
    let owner = thread::current();
    move |e| {
        if error.set(e).is_ok() {
            owner.unpark();
        }
    }
}

/// Plays through cpal's default device. `surround`: device channel counts
/// to take the stream's speakers in place (GameStream order), best first;
/// empty for stereo, which keeps the first two device channels.
fn play_cpal(
    reader: &PcmReader,
    stop: &AtomicBool,
    fixed: bool,
    surround: &[u16],
    started: impl FnOnce(),
) -> Result<(), String> {
    let host = cpal::default_host();
    let Some(device) = host.default_output_device() else {
        return Err("no audio output device".into());
    };
    let wanted = cpal::SampleRate(SAMPLE_RATE);
    let configs = device
        .supported_output_configs()
        .map_err(|e| format!("cannot query output formats: {e}"))?
        .filter(|c| {
            c.min_sample_rate() <= wanted
                && c.max_sample_rate() >= wanted
                && matches!(c.sample_format(), cpal::SampleFormat::F32 | cpal::SampleFormat::I16)
        })
        .collect::<Vec<_>>();
    let float_first = |c: &&cpal::SupportedStreamConfigRange| c.sample_format() != cpal::SampleFormat::F32;
    let chosen = if surround.is_empty() {
        configs
            .iter()
            .min_by_key(|c| (c.channels().abs_diff(2), float_first(c)))
    } else {
        surround.iter().find_map(|&channels| {
            configs
                .iter()
                .filter(|c| c.channels() == channels)
                .min_by_key(float_first)
        })
    };
    let config = chosen.map(|c| c.with_sample_rate(wanted));
    let Some(config) = config else {
        if !surround.is_empty() {
            let offered: Vec<u16> = configs.iter().map(|c| c.channels()).collect();
            return Err(format!(
                "the audio device has no {surround:?}-channel output at 48 kHz (it offers {offered:?}; \
                 set the speakers to 5.1 or 7.1 in Windows' sound settings for surround)"
            ));
        }
        return Err("the audio device does not support 48 kHz output".into());
    };
    let positional = !surround.is_empty();
    let format = config.sample_format();
    let buffer = if fixed {
        device_buffer(config.buffer_size())
    } else {
        cpal::BufferSize::Default
    };
    let mut stream_config: cpal::StreamConfig = config.into();
    stream_config.buffer_size = buffer;
    let channels = stream_config.channels as usize;
    let error = Arc::new(OnceLock::new());
    let on_error = error_callback(error.clone());
    let playback = reader.clone();
    let stream = match format {
        cpal::SampleFormat::I16 => device.build_output_stream(
            &stream_config,
            move |out: &mut [i16], _: &cpal::OutputCallbackInfo| {
                raise_callback_once();
                playback.stats().note_callback((out.len() / channels.max(1)) as u64);
                let convert = |s: f32| (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
                if positional {
                    playback.read(out, channels, convert, 0)
                } else {
                    playback.read_stereo(out, channels, convert, 0)
                }
            },
            on_error,
            None,
        ),
        _ => device.build_output_stream(
            &stream_config,
            move |out: &mut [f32], _: &cpal::OutputCallbackInfo| {
                raise_callback_once();
                playback.stats().note_callback((out.len() / channels.max(1)) as u64);
                if positional {
                    playback.read(out, channels, |s| s, 0.0)
                } else {
                    playback.read_stereo(out, channels, |s| s, 0.0)
                }
            },
            on_error,
            None,
        ),
    }
    .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    info!(
        "audio output: cpal {} (host {} ch, device {channels} ch{}, {format:?}, buffer {:?})",
        device.name().unwrap_or_else(|_| "default".into()),
        reader.channels(),
        if positional { " by speaker position" } else { "" },
        stream_config.buffer_size
    );
    started();
    while !stop.load(Ordering::Relaxed) {
        if let Some(e) = error.get() {
            return Err(e.to_string());
        }
        thread::park_timeout(Duration::from_millis(100));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flood_of_backend_errors_keeps_only_the_first_failure_per_stream() {
        let failure = Arc::new(OnceLock::new());
        let mut report = error_callback(failure.clone());
        thread::spawn(move || {
            report(
                cpal::BackendSpecificError {
                    description: "POLLERR".into(),
                }
                .into(),
            );
            for _ in 0..10_000 {
                report(cpal::StreamError::DeviceNotAvailable);
            }
        })
        .join()
        .unwrap();
        assert!(failure.get().unwrap().to_string().contains("POLLERR"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_retries_stereo_without_returning_to_a_failed_fixed_buffer() {
        use Output::*;
        assert_eq!(Surround.fallback(), CpalFixed);
        assert_eq!(CpalFixed.fallback(), CpalDefault);
        assert_eq!(CpalDefault.fallback(), AlsaStereo);
        assert_eq!(AlsaStereo.fallback(), CpalDefault);
    }

    #[cfg(windows)]
    #[test]
    fn windows_tries_surround_then_falls_back_to_stereo() {
        use Output::*;
        assert_eq!(Surround.fallback(), CpalFixed);
        assert_eq!(CpalFixed.fallback(), CpalDefault);
        assert_eq!(CpalDefault.fallback(), CpalDefault);
        assert_eq!(surround_layouts(8), [8, 6]);
        assert_eq!(surround_layouts(6), [6]);
        assert!(surround_layouts(2).is_empty());
    }

    /// A synthetic 5.1 stream on this machine's default output: plays
    /// silence through the playback buffer, by speaker position where the
    /// device takes six channels (Windows' speaker setup at 5.1), or folded
    /// to stereo otherwise. Either way the output must run without errors.
    #[cfg(windows)]
    #[test]
    #[ignore = "plays half a second of silence on the default audio device"]
    fn synthetic_surround_stream_plays_on_the_default_device() {
        use hestia_stream::{AudioFormat, AudioSink};

        use crate::audio_playback::{AudioDecoder, DecodedAudio, PlaybackSink};

        struct Silence(Vec<f32>);
        impl AudioDecoder for Silence {
            fn configure(&mut self, format: &AudioFormat) -> Result<(), String> {
                self.0 = vec![0.0; 240 * usize::from(format.channels)];
                Ok(())
            }
            fn decode(&mut self, _: &[u8]) -> Result<DecodedAudio<'_>, String> {
                Ok(DecodedAudio {
                    samples: &self.0,
                    channels: self.0.len() / 240,
                    gap_frames: 0,
                })
            }
            fn cleanup(&mut self) {}
        }

        let device = cpal::default_host().default_output_device().expect("an audio device");
        let surround = device
            .supported_output_configs()
            .unwrap()
            .any(|c| c.channels() == 6 && c.min_sample_rate().0 <= SAMPLE_RATE && c.max_sample_rate().0 >= SAMPLE_RATE);
        eprintln!(
            "{}: {}",
            device.name().unwrap_or_default(),
            if surround {
                "6 channels, 5.1 by speaker position"
            } else {
                "no 6-channel mode, 5.1 folded to stereo"
            }
        );
        let mut sink = PlaybackSink::new(Silence(Vec::new()), CpalOutput::default());
        let stats = sink.stats();
        sink.setup(&AudioFormat {
            sample_rate: SAMPLE_RATE,
            channels: 6,
            streams: 4,
            coupled_streams: 2,
            samples_per_frame: 240,
            mapping: [0, 1, 2, 3, 4, 5, 6, 7],
        })
        .expect("5.1 playback starts (surround or stereo)");
        // 5 ms packets, as the host sends them, for half a second.
        for _ in 0..100 {
            sink.submit(&[1]);
            thread::sleep(Duration::from_millis(5));
        }
        drop(sink);
        assert_eq!(stats.output_errors.load(Ordering::Relaxed), 0);
        assert!(stats.decoded.load(Ordering::Relaxed) >= 100);
        assert!(
            stats.max_callback_frames.load(Ordering::Relaxed) > 0,
            "the device pulled audio"
        );
    }

    #[test]
    fn the_device_buffer_is_twenty_milliseconds_within_its_range() {
        let range = |min, max| cpal::SupportedBufferSize::Range { min, max };
        assert_eq!(device_buffer(&range(64, 8192)), cpal::BufferSize::Fixed(960));
        assert_eq!(device_buffer(&range(2048, 8192)), cpal::BufferSize::Fixed(2048));
        assert_eq!(device_buffer(&range(64, 512)), cpal::BufferSize::Fixed(512));
        assert_eq!(
            device_buffer(&cpal::SupportedBufferSize::Unknown),
            cpal::BufferSize::Fixed(960)
        );
    }
}
