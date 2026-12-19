//! Hardware H.264, HEVC and AV1 decoding on Windows: FFmpeg's D3D11VA
//! hwaccels drive the GPU's video decoder through Direct3D 11, on any
//! NVIDIA, AMD or Intel GPU and without a codec from the Microsoft Store.
//! FFmpeg is Hestia's own static build (`scripts/build-ffmpeg-windows.sh`),
//! behind the small C interface in `hestia-ffmpeg-sys`.
//!
//! Each picture is copied from the GPU as NV12 and goes to the window's GL
//! renderer as planes, which it converts to RGB while drawing, or to RGBA on
//! the CPU without one: VA-API's copied path on Linux. Sharing the Direct3D
//! texture with OpenGL instead would save the copy.
//!
//! The probe decodes the first pictures of each codec's reference clip once
//! per run and offers the codecs whose pictures came out of the GPU, each
//! from the call that fed it. 8-bit 4:2:0, like VA-API.

use std::ffi::{CStr, c_char};
use std::ptr::NonNull;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use hestia_ffmpeg_sys::win;
use hestia_stream::{EncodedFrame, VideoCodec, VideoFormat};
use log::{debug, info};

use crate::decode::{DecodeStats, DecodedFrame, FrameDecoder, FrameTiming};
use crate::native_picture::{GpuOutput, PlanarOutput, Yuv420Planes};
use crate::video_decoder::DecoderChoice;
use crate::{Colorimetry, benchmark};

const NAME: &str = "D3D11VA (FFmpeg, hardware)";
/// In the platform's order of preference for the host.
const CODECS: [VideoCodec; 3] = [VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Av1];

fn shim_codec(codec: VideoCodec) -> Option<u32> {
    match codec {
        VideoCodec::H264 => Some(win::H264),
        VideoCodec::Hevc => Some(win::HEVC),
        VideoCodec::Av1 => Some(win::AV1),
        VideoCodec::PyroWave => None,
    }
}

/// One FFmpeg decoder on the default adapter.
struct Session {
    handle: NonNull<win::Decoder>,
}

// SAFETY: a decoder is used by one thread at a time (it moves with the
// decoder to the decoding thread); FFmpeg's D3D11 device is created with
// multithread protection.
unsafe impl Send for Session {}

/// One decoded picture, borrowed from its session until the next call.
struct Picture<'a> {
    planes: Yuv420Planes<'a>,
    width: usize,
    height: usize,
}

impl Session {
    fn open(codec: VideoCodec) -> Result<Self, String> {
        let id = shim_codec(codec).ok_or_else(|| format!("{codec:?} is not a D3D11VA codec"))?;
        // SAFETY: no arguments; the shim reports the ABI it was built with.
        let abi = unsafe { win::hestia_ff_abi() };
        if abi != win::ABI {
            return Err(format!("the FFmpeg shim has ABI {abi}, this build needs {}", win::ABI));
        }
        let mut error = [0 as c_char; 256];
        // SAFETY: the shim writes a NUL-terminated message within `error`.
        let handle = unsafe { win::hestia_ff_open(id, -1, error.as_mut_ptr(), error.len()) };
        NonNull::new(handle).map(|handle| Self { handle }).ok_or_else(|| {
            // SAFETY: as above.
            unsafe { CStr::from_ptr(error.as_ptr()) }.to_string_lossy().into_owned()
        })
    }

    /// The decoding GPU's name.
    fn adapter(&self) -> String {
        // SAFETY: the shim keeps a NUL-terminated name for the decoder's life.
        unsafe { CStr::from_ptr(win::hestia_ff_adapter(self.handle.as_ptr())) }
            .to_string_lossy()
            .into_owned()
    }

    fn error(&self) -> String {
        // SAFETY: as above, for the last failure's message.
        unsafe { CStr::from_ptr(win::hestia_ff_error(self.handle.as_ptr())) }
            .to_string_lossy()
            .into_owned()
    }

    fn flush(&mut self) {
        // SAFETY: an open decoder.
        unsafe { win::hestia_ff_flush(self.handle.as_ptr()) };
    }

    /// Decodes one access unit; `None` when no picture came out of it.
    fn decode(&mut self, data: &[u8]) -> Result<Option<Picture<'_>>, String> {
        let mut picture = win::Picture::default();
        // SAFETY: `data` outlives the call (FFmpeg copies it), and the picture
        // stays valid until the next call on this session, which needs
        // `&mut self` while the returned planes borrow `self`.
        match unsafe { win::hestia_ff_decode(self.handle.as_ptr(), data.as_ptr(), data.len(), &mut picture) } {
            1 => {}
            0 => return Ok(None),
            _ => return Err(self.error()),
        }
        if picture.format != win::NV12 {
            return Err("a 10-bit picture in an 8-bit stream".into());
        }
        let (width, height) = (picture.width as usize, picture.height as usize);
        let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
        // `w`: bytes per row.
        let plane = |i: usize, w: usize, h: usize| -> Result<(&[u8], usize), String> {
            let stride = usize::try_from(picture.stride[i]).map_err(|_| "negative stride")?;
            if picture.data[i].is_null() || stride < w || h == 0 {
                return Err(format!("bad plane {i}: {w}x{h}, stride {stride}"));
            }
            // SAFETY: FFmpeg's copy holds `h` rows of `stride` bytes; the
            // last row is only read up to the picture's width.
            Ok((
                unsafe { std::slice::from_raw_parts(picture.data[i], stride * (h - 1) + w) },
                stride,
            ))
        };
        let (y, y_stride) = plane(0, width, height)?;
        let (uv, uv_stride) = plane(1, cw * 2, ch)?;
        Ok(Some(Picture {
            planes: Yuv420Planes::Nv12 {
                y,
                uv,
                y_stride,
                uv_stride,
            },
            width,
            height,
        }))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: the handle came from `open` and is closed once.
        unsafe { win::hestia_ff_close(self.handle.as_ptr()) };
    }
}

/// Whether the GPU decodes the first pictures of `codec`'s reference clip,
/// each from the call that fed it. Returns the GPU's name.
fn trial(codec: VideoCodec) -> Result<String, String> {
    let units = benchmark::reference_access_units(codec, 1280, 720)?;
    let mut session = Session::open(codec)?;
    let adapter = session.adapter();
    for (i, unit) in units.iter().take(2).enumerate() {
        match session.decode(unit).map_err(|e| format!("picture {i}: {e}"))? {
            Some(picture) if (picture.width, picture.height) == (1280, 720) => {}
            Some(picture) => return Err(format!("picture {i} is {}x{}", picture.width, picture.height)),
            None => return Err(format!("no picture came out for access unit {i}")),
        }
    }
    Ok(adapter)
}

/// The codecs this machine's GPU decodes, and its name (checked once per run:
/// the answer doesn't change).
fn supported() -> &'static (Vec<VideoCodec>, String) {
    static FOUND: OnceLock<(Vec<VideoCodec>, String)> = OnceLock::new();
    FOUND.get_or_init(|| {
        let started = Instant::now();
        let mut adapter = String::new();
        let codecs = CODECS
            .into_iter()
            .filter(|&codec| match trial(codec) {
                Ok(name) => {
                    adapter = name;
                    true
                }
                Err(e) => {
                    debug!("D3D11VA {codec:?}: {e}");
                    false
                }
            })
            .collect::<Vec<_>>();
        if codecs.is_empty() {
            info!("D3D11VA decodes none of H.264, HEVC or AV1 here");
        } else {
            info!(
                "D3D11VA decoding on {adapter}: {codecs:?} (checked in {} ms)",
                started.elapsed().as_millis()
            );
        }
        (codecs, adapter)
    })
}

/// The D3D11VA decoder and the formats it offers, or `None` when the GPU
/// decodes none of H.264, HEVC or AV1. `output`: the window's GPU renderer,
/// which converts the pictures' colour while drawing them.
pub fn probe(colorimetry: Colorimetry, output: Option<Arc<GpuOutput>>) -> Option<DecoderChoice> {
    let (codecs, _) = supported();
    if codecs.is_empty() {
        return None;
    }
    let formats = codecs
        .iter()
        .map(|&codec| VideoFormat {
            codec,
            ten_bit: false,
            yuv444: false,
        })
        .collect();
    Some((
        Box::new(D3d11vaDecoder {
            codecs: codecs.clone(),
            codec: None,
            session: None,
            output: PlanarOutput::new(colorimetry, output),
            newer_waiting: false,
            stats: None,
        }),
        formats,
    ))
}

pub struct D3d11vaDecoder {
    codecs: Vec<VideoCodec>,
    codec: Option<VideoCodec>,
    session: Option<Session>,
    output: PlanarOutput,
    /// The next frame is already queued: this picture would be replaced
    /// before it was shown, so it isn't copied into planes.
    newer_waiting: bool,
    /// Where the skipped copies are counted.
    stats: Option<Arc<DecodeStats>>,
}

impl FrameDecoder for D3d11vaDecoder {
    fn name(&self) -> &'static str {
        NAME
    }

    fn supports(&self, format: VideoFormat) -> bool {
        self.codecs.contains(&format.codec) && !format.ten_bit && !format.yuv444
    }

    fn configure(&mut self, format: VideoFormat, _width: u32, _height: u32, _fps: u32) -> Result<(), String> {
        if !self.supports(format) {
            return Err(format!("D3D11VA does not decode {format:?} here"));
        }
        self.codec = Some(format.codec);
        self.session = None;
        let session = Session::open(format.codec)?;
        info!("D3D11VA {:?} decoder on {}", format.codec, session.adapter());
        self.session = Some(session);
        Ok(())
    }

    fn reset(&mut self) -> Result<(), String> {
        if let Some(session) = &mut self.session {
            session.flush();
        }
        Ok(())
    }

    fn set_newer_frame_waiting(&mut self, waiting: bool) {
        self.newer_waiting = waiting;
    }

    fn attach_stats(&mut self, stats: Arc<DecodeStats>) {
        self.stats = Some(stats);
    }

    fn decode(&mut self, frame: &EncodedFrame, out: &mut DecodedFrame) -> Result<bool, String> {
        let now = Instant::now();
        self.decode_timed(frame, out, FrameTiming::new(frame, now, now))
            .map(|t| t.is_some())
    }

    fn decode_timed(
        &mut self,
        frame: &EncodedFrame,
        out: &mut DecodedFrame,
        mut timing: FrameTiming,
    ) -> Result<Option<FrameTiming>, String> {
        if self.session.is_none() {
            // Reopened after a failed configure or a lost device.
            let codec = self.codec.ok_or("the decoder was not configured")?;
            self.session = Some(Session::open(codec)?);
        }
        let skip = self.newer_waiting;
        let output = &self.output;
        let Some(session) = self.session.as_mut() else {
            return Err("no decoder session".into());
        };
        let Some(picture) = session.decode(&frame.data)? else {
            return Ok(None);
        };
        timing.codec_output_at = Instant::now();
        if skip {
            // Decoded (it is a reference for the next one) but not copied
            // into planes: the next picture replaces it before any draw.
            if let Some(stats) = &self.stats {
                stats.copies_skipped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            return Ok(None);
        }
        output.write(picture.planes, picture.width, picture.height, out)?;
        Ok(Some(timing))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(data: &[u8], frame_number: u32) -> EncodedFrame {
        EncodedFrame {
            frame_number,
            keyframe: frame_number == 1,
            data: data.to_vec(),
            received_at: Instant::now(),
            idr_requested_at: None,
            loss_detected_at: None,
            host_latency: None,
        }
    }

    /// Needs a GPU with a Direct3D 11 video decoder:
    /// `cargo test -p hestia-media --features d3d11va d3d11va -- --ignored`.
    #[test]
    #[ignore = "needs a GPU with Direct3D 11 video decoding"]
    fn decodes_every_offered_codec_into_rgba_without_a_renderer() {
        let (mut decoder, formats) = probe(Colorimetry::default(), None).expect("a D3D11VA device");
        assert!(formats.iter().any(|f| f.codec == VideoCodec::H264), "{formats:?}");
        for format in formats {
            decoder.configure(format, 1920, 1080, 60).unwrap();
            let units = benchmark::reference_access_units(format.codec, 1920, 1080).unwrap();
            let mut out = DecodedFrame::default();
            for (i, unit) in units.iter().enumerate() {
                assert!(
                    decoder.decode(&frame(unit, i as u32 + 1), &mut out).unwrap(),
                    "{:?} picture {i}",
                    format.codec
                );
                assert_eq!((out.width, out.height), (1920, 1080));
            }
            let rgba = out.rgba().expect("RGBA without a renderer");
            // The clip's pictures aren't black.
            assert!(
                rgba.as_chunks::<4>()
                    .0
                    .iter()
                    .any(|p| p[0] > 16 || p[1] > 16 || p[2] > 16)
            );
        }
    }

    /// A whole stream without a real host: the fake GameStream host
    /// (`hestia_stream::mock_host`) sends each codec's 1080p reference clip
    /// over UDP, packetized with FEC and one data packet of every frame
    /// lost, through the real session (RTSP, encrypted ENet control, video
    /// reassembly) into the decoding sink, D3D11VA on this GPU and the
    /// planes the window's GL pass takes. A controller state travels back on
    /// the control stream.
    #[test]
    #[ignore = "needs a GPU with Direct3D 11 video decoding"]
    fn synthetic_stream_end_to_end() {
        use std::net::Ipv4Addr;
        use std::sync::Mutex;
        use std::sync::atomic::Ordering;
        use std::time::Duration;

        use hestia_stream::input::{GamepadState, InputEvent, buttons, encode};
        use hestia_stream::mock_host::MockHost;
        use hestia_stream::{
            AudioFormat, AudioSink, SessionListener, SessionUrl, StreamConfig, StreamEvent, StreamSession,
        };

        use crate::decode::{DecodingSink, FrameBuffer};
        use crate::native_picture::{GpuRendererStatus, NativePicture};
        use crate::video_decoder::select_decoder_for_renderer;

        struct NoAudio;
        impl AudioSink for NoAudio {
            fn setup(&mut self, _: &AudioFormat) -> Result<(), String> {
                Ok(())
            }
            fn submit(&mut self, _: &[u8]) {}
        }
        #[derive(Default)]
        struct Events(Mutex<Vec<StreamEvent>>);
        impl SessionListener for Events {
            fn on_event(&self, event: StreamEvent) {
                self.0.lock().unwrap().push(event);
            }
        }

        for (codec, modes) in [
            (VideoCodec::H264, 0x0000_0001),
            (VideoCodec::Hevc, 0x0000_0100),
            (VideoCodec::Av1, 0x0001_0000),
        ] {
            let frames: Vec<Vec<u8>> = benchmark::reference_access_units(codec, 1920, 1080)
                .unwrap()
                .into_iter()
                .map(<[u8]>::to_vec)
                .collect();
            let key = [0x5a; 16];
            let host = MockHost::start_on(Ipv4Addr::LOCALHOST.into(), key, frames.clone(), 1392);

            // The app's path with GPU colour conversion: planes for the GL pass.
            let renderer = Arc::new(GpuRendererStatus::default());
            renderer.ready();
            let gpu = Arc::new(GpuOutput::new(renderer));
            let (decoder, formats) = select_decoder_for_renderer(
                Colorimetry::default(),
                true,
                |colorimetry| probe(colorimetry, Some(gpu.clone())),
                Some(gpu.clone()),
                false,
            )
            .unwrap();
            let format = *formats.iter().find(|f| f.codec == codec).expect("offered");
            let shown = Arc::new(Mutex::new(Vec::new()));
            let presented = shown.clone();
            let presenter = move |frame: &DecodedFrame| {
                let planar = matches!(frame.buffer, FrameBuffer::Native(NativePicture::Planar(_)));
                presented
                    .lock()
                    .unwrap()
                    .push((frame.frame_number, frame.width, frame.height, planar));
            };
            let sink = DecodingSink::new(decoder, Box::new(presenter));
            let stats = sink.stats();
            let events = Arc::new(Events::default());
            let config = StreamConfig {
                session_url: SessionUrl::parse(&format!("rtsp://{}", host.rtsp_addr), "localhost").unwrap(),
                server_codec_modes: modes,
                width: 1920,
                height: 1080,
                fps: 60,
                bitrate_kbps: 20_000,
                packet_size: 1392,
                video_formats: vec![format],
                hdr10plus_codecs: Vec::new(),
                media_encryption: Default::default(),
                hevc_dolby_vision: false,
                hdr_game_peak_nits: None,
                audio_channels: 2,
                audio_channel_mask: 3,
                remote_input_key: key,
                remote_input_key_id: 7,
                streaming_remotely: false,
                show_video_through_loss: false,
            };
            let session = StreamSession::start(config, Box::new(sink), Box::new(NoAudio), events.clone())
                .unwrap_or_else(|e| panic!("{codec:?}: session failed: {e:?}"));
            let pad = GamepadState {
                active_mask: 1,
                buttons: buttons::A | buttons::RIGHT,
                right_trigger: 200,
                left_stick: (12_000, -32_767),
                ..Default::default()
            };
            session.send_input(&InputEvent::Gamepad(pad));

            let deadline = Instant::now() + Duration::from_secs(15);
            let terminated = || {
                events
                    .0
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|e| matches!(e, StreamEvent::Terminated { .. }))
            };
            while !terminated() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            // The decoding thread may still be on the last frames.
            let handled = || stats.decoded.load(Ordering::Relaxed) + stats.copies_skipped.load(Ordering::Relaxed);
            while handled() < frames.len() as u64 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            session.stop();

            let evs = events.0.lock().unwrap().clone();
            assert!(evs.contains(&StreamEvent::FirstFrame), "{codec:?}: {evs:?}");
            assert!(
                evs.iter()
                    .any(|e| matches!(e, StreamEvent::Terminated { graceful: true, .. })),
                "{codec:?}: {evs:?}"
            );
            assert_eq!(*stats.decoder.lock().unwrap(), NAME, "{codec:?}: no fallback");
            assert_eq!(stats.errors.load(Ordering::Relaxed), 0, "{codec:?}: decoder errors");
            assert_eq!(
                handled(),
                frames.len() as u64,
                "{codec:?}: every frame decoded (FEC recovered the lost packets)"
            );
            let shown = shown.lock().unwrap();
            assert!(!shown.is_empty(), "{codec:?}: nothing presented");
            assert!(
                shown.iter().all(|&(_, w, h, planar)| (w, h) == (1920, 1080) && planar),
                "{codec:?}: {shown:?}"
            );
            assert_eq!(
                shown.last().unwrap().0,
                frames.len() as u32,
                "{codec:?}: the newest picture is shown"
            );
            let sent = &encode(&InputEvent::Gamepad(pad))[0].bytes;
            let messages = host.control_messages.lock().unwrap();
            assert!(
                messages
                    .iter()
                    .any(|(t, payload)| *t == hestia_stream::control::PT_INPUT && payload == sent),
                "{codec:?}: the controller state reached the host"
            );
            eprintln!(
                "{codec:?}: {} frames over the fake host, {} decoded, {} copies skipped, {} shown",
                frames.len(),
                stats.decoded.load(Ordering::Relaxed),
                stats.copies_skipped.load(Ordering::Relaxed),
                shown.len()
            );
        }
    }

    /// Decode and GPU read-back time alone, without the colour work.
    #[test]
    #[ignore = "needs a GPU with Direct3D 11 video decoding; prints timings"]
    fn readback_timing() {
        for (codec, height) in [
            (VideoCodec::H264, 1080),
            (VideoCodec::Hevc, 2160),
            (VideoCodec::Av1, 2160),
        ] {
            let width = height * 16 / 9;
            let units = benchmark::reference_access_units(codec, width, height).unwrap();
            let mut session = Session::open(codec).unwrap();
            let mut times = Vec::new();
            for unit in &units {
                let started = Instant::now();
                let picture = session.decode(unit).unwrap().unwrap();
                assert_eq!(picture.width, width as usize);
                times.push(started.elapsed().as_secs_f64() * 1000.0);
            }
            times.sort_by(f64::total_cmp);
            eprintln!(
                "{codec:?} {height}p: decode + read back p50 {:.2} ms, max {:.2} ms",
                times[times.len() / 2],
                times[times.len() - 1]
            );
        }
    }

    #[test]
    fn pyrowave_is_not_a_d3d11va_codec() {
        assert_eq!(shim_codec(VideoCodec::PyroWave), None);
        assert_eq!(shim_codec(VideoCodec::Av1), Some(win::AV1));
    }
}
