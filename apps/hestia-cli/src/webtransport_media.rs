//! Opt-in routing for paired WebTransport media and its GameStream fallback.

use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use hestia_core::nvhttp::NvHttpClient;
use hestia_core::nvhttp::launch::WebTransportMediaOffer;
use hestia_core::report::StreamReport;
use hestia_core::stream::media_route::{AudioHandoff, Route, VideoAction, VideoRoute};
use hestia_core::stream::sink::HdrMetadataSource;
use hestia_core::stream::video::is_keyframe_bitstream;
use hestia_core::stream::{
    AudioFormat, AudioSink, EncodedFrame, KeyframeCause, KeyframeRequester, SubmitResult, VideoCodec, VideoFormat,
    VideoSink,
};
use hestia_webtransport::media::{
    AudioPlayout, OPUS_DATAGRAM, OpusReorderBuffer, VIDEO_DATAGRAM, VIDEO_REPAIR_DATAGRAM, VideoFrameAssembler,
    parse_opus_datagram,
};
use hestia_webtransport::native::{KeyframeRequests, connect_paired};
use hestia_webtransport::{MediaTicket, attach_media_with_video_repair};
use tokio::sync::oneshot;
use tokio::time::timeout;

pub(super) const MIRROR_FORMAT: VideoFormat = VideoFormat {
    codec: VideoCodec::H264,
    ten_bit: false,
    yuv444: false,
};
const ATTACH_TIMEOUT: Duration = Duration::from_millis(750);
const ROUTE_CHECK_INTERVAL: Duration = Duration::from_millis(50);

type SharedVideo = Arc<Mutex<RoutedVideo>>;
type SharedAudio = Arc<Mutex<RoutedAudio>>;
type WorkerResult<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(|error| error.into_inner())
}

struct RoutedVideo {
    sink: Box<dyn VideoSink>,
    route: VideoRoute,
    mirror_frames: u32,
    repaired_fragments: u64,
    game_frames: u32,
    first_submit: Option<Instant>,
    game_handoff: Option<Instant>,
    on_first_submit: Option<Box<dyn FnOnce() + Send>>,
    closed: bool,
}

impl RoutedVideo {
    fn submit(&mut self, source: Route, mut frame: EncodedFrame) -> SubmitResult {
        if self.closed {
            return SubmitResult::Ok;
        }
        let now = Instant::now();
        match self.route.select(source, frame.keyframe, now) {
            VideoAction::Skip => return SubmitResult::Ok,
            VideoAction::RequestKeyframe => return SubmitResult::NeedKeyframe(KeyframeCause::Error),
            VideoAction::Decode => {}
        }
        if source == Route::GameStream && self.mirror_frames != 0 && self.game_frames == 0 {
            self.game_handoff = Some(now);
        }
        // The transports have independent frame numbers, including at the handoff.
        frame.frame_number = self.mirror_frames.wrapping_add(self.game_frames);
        let count = match source {
            Route::WebTransport => &mut self.mirror_frames,
            Route::GameStream => &mut self.game_frames,
        };
        *count = count.wrapping_add(1);
        if let Some(on_first_submit) = self.on_first_submit.take() {
            self.first_submit = Some(now);
            on_first_submit();
        }
        self.sink.submit(frame)
    }
}

struct GameVideo {
    video: SharedVideo,
    ready: Option<oneshot::Sender<()>>,
}

impl VideoSink for GameVideo {
    fn set_hevc_dolby_vision(&mut self, enabled: bool) {
        lock(&self.video).sink.set_hevc_dolby_vision(enabled);
    }

    fn prepare_format(
        &mut self,
        format: VideoFormat,
        width: u32,
        height: u32,
        fps: u32,
        dolby: bool,
    ) -> Result<(), String> {
        lock(&self.video).sink.prepare_format(format, width, height, fps, dolby)
    }

    fn setup(&mut self, format: VideoFormat, width: u32, height: u32, fps: u32) -> Result<(), String> {
        lock(&self.video).sink.setup(format, width, height, fps)?;
        if let Some(ready) = self.ready.take() {
            let _ = ready.send(());
        }
        Ok(())
    }

    fn attach_keyframe_requester(&mut self, requester: KeyframeRequester) {
        lock(&self.video).sink.attach_keyframe_requester(requester);
    }

    fn attach_hdr_metadata(&mut self, source: HdrMetadataSource) {
        lock(&self.video).sink.attach_hdr_metadata(source);
    }

    fn attach_failure_handler(&mut self, handler: Box<dyn Fn(String) + Send>) {
        lock(&self.video).sink.attach_failure_handler(handler);
    }

    fn submit(&mut self, frame: EncodedFrame) -> SubmitResult {
        lock(&self.video).submit(Route::GameStream, frame)
    }

    fn cleanup(&mut self) {
        let mut video = lock(&self.video);
        video.closed = true;
        video.sink.cleanup();
    }
}

struct RoutedAudio {
    sink: Box<dyn AudioSink>,
    handoff: AudioHandoff,
    mirror_packets: u64,
    game_packets: u64,
    ready: bool,
    mirror_compatible: bool,
    closed: bool,
}

impl RoutedAudio {
    fn submit(&mut self, route: Route, packet: &[u8], video_route: VideoRoute, had_mirror_video: bool) {
        if self.closed || !self.ready {
            return;
        }
        let now = Instant::now();
        if !self.mirror_compatible {
            if route == Route::GameStream {
                self.game_packets += u64::from(!packet.is_empty());
                self.sink.submit(packet);
            }
            return;
        }
        if !self.handoff.accepts(video_route, had_mirror_video, route, now) {
            return;
        }
        match (route, packet.is_empty()) {
            (Route::WebTransport, false) => {
                self.handoff.note_mirror_packet(now);
                self.mirror_packets += 1;
            }
            (Route::GameStream, false) => {
                if self.handoff.start_game_stream(now)
                    && let Err(error) = self.sink.reset_decoder()
                {
                    log::warn!("unable to reset Opus at the GameStream handoff: {error}");
                }
                self.game_packets += 1;
            }
            (Route::WebTransport, true) if self.mirror_packets > 0 => {}
            (Route::GameStream, true) if self.handoff.first_game_packet().is_some() => {}
            _ => return,
        }
        self.sink.submit(packet);
    }

    fn uses_game_stream(&self) -> bool {
        !self.ready || !self.mirror_compatible || self.handoff.first_game_packet().is_some()
    }
}

struct GameAudio {
    audio: SharedAudio,
    video: SharedVideo,
}

impl AudioSink for GameAudio {
    fn setup(&mut self, format: &AudioFormat) -> Result<(), String> {
        let mut audio = lock(&self.audio);
        audio.ready = false;
        audio.sink.setup(format)?;
        audio.ready = true;
        audio.mirror_compatible = *format == AudioFormat::stereo();
        if !audio.mirror_compatible {
            log::info!("The negotiated audio format uses the direct GameStream path");
        }
        Ok(())
    }

    fn submit(&mut self, packet: &[u8]) {
        submit_audio(&self.audio, &self.video, Route::GameStream, packet);
    }

    fn cleanup(&mut self) {
        let mut audio = lock(&self.audio);
        audio.ready = false;
        audio.sink.cleanup();
    }
}

fn submit_audio(audio: &SharedAudio, video: &SharedVideo, route: Route, packet: &[u8]) {
    let (video_route, had_mirror_video) = {
        let video = lock(video);
        (video.route, video.mirror_frames > 0)
    };
    lock(audio).submit(route, packet, video_route, had_mirror_video);
}

pub(super) struct MirrorPlayback {
    audio: Option<SharedAudio>,
    video: SharedVideo,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl MirrorPlayback {
    pub(super) fn start(
        client: NvHttpClient,
        offer: WebTransportMediaOffer,
        sink: Box<dyn VideoSink>,
        audio_sink: Box<dyn AudioSink>,
        mirror_audio: bool,
        on_first_submit: impl FnOnce() + Send + 'static,
    ) -> (Box<dyn VideoSink>, Box<dyn AudioSink>, Self) {
        let video = Arc::new(Mutex::new(RoutedVideo {
            sink,
            route: VideoRoute::new(true),
            mirror_frames: 0,
            repaired_fragments: 0,
            game_frames: 0,
            first_submit: None,
            game_handoff: None,
            on_first_submit: Some(Box::new(on_first_submit)),
            closed: false,
        }));
        let (audio_sink, audio) = if mirror_audio {
            let audio = Arc::new(Mutex::new(RoutedAudio {
                sink: audio_sink,
                handoff: AudioHandoff::default(),
                mirror_packets: 0,
                game_packets: 0,
                ready: false,
                mirror_compatible: false,
                closed: false,
            }));
            let game_audio = GameAudio {
                audio: audio.clone(),
                video: video.clone(),
            };
            (Box::new(game_audio) as Box<dyn AudioSink>, Some(audio))
        } else {
            (audio_sink, None)
        };
        let worker_audio = audio.clone();
        let (ready, sink_ready) = oneshot::channel();
        let (stop, stopping) = oneshot::channel();
        let worker_video = video.clone();
        let thread = std::thread::Builder::new()
            .name("hestia-webtransport-media".into())
            .spawn(move || {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|error| -> Box<dyn std::error::Error + Send + Sync> { error.into() })
                    .and_then(|runtime| {
                        runtime.block_on(async {
                            tokio::select! {
                                _ = stopping => Ok(()),
                                result = receive(client, offer, sink_ready, &worker_video, worker_audio.as_ref()) => result,
                            }
                        })
                    });
                if let Err(error) = result {
                    log::warn!("WebTransport media switched to GameStream: {error}");
                }
                lock(&worker_video).route.mirror_ended();
            });
        let thread = match thread {
            Ok(thread) => Some(thread),
            Err(error) => {
                log::warn!("WebTransport media worker could not start: {error}");
                lock(&video).route.mirror_ended();
                None
            }
        };
        (
            Box::new(GameVideo {
                video: video.clone(),
                ready: Some(ready),
            }),
            audio_sink,
            Self {
                audio,
                video,
                stop: Some(stop),
                thread,
            },
        )
    }

    pub(super) fn record(&self, report: &mut StreamReport, startup: Instant) {
        let video = lock(&self.video);
        report.field("Media route", "WebTransport pictures submitted", video.mirror_frames);
        report.field(
            "Media route",
            "WebTransport video fragments repaired",
            video.repaired_fragments,
        );
        report.field("Media route", "GameStream pictures submitted", video.game_frames);
        if let Some(first) = video.first_submit {
            report.field(
                "Media route",
                "first routed picture submitted",
                format!("{:.2} ms", first.duration_since(startup).as_secs_f64() * 1000.0),
            );
        }
        eprintln!(
            "video sink inputs: {} WebTransport, {} GameStream",
            video.mirror_frames, video.game_frames
        );
        let video_handoff = video.game_handoff;
        drop(video);
        if let Some(audio) = &self.audio {
            let audio = lock(audio);
            report.field(
                "Media route",
                "WebTransport Opus packets submitted",
                audio.mirror_packets,
            );
            report.field("Media route", "GameStream Opus packets submitted", audio.game_packets);
            if let Some(first) = audio.handoff.first_game_packet() {
                report.field(
                    "Media route",
                    "first GameStream Opus submitted",
                    format!("{:.2} ms", first.duration_since(startup).as_secs_f64() * 1000.0),
                );
            }
            if let Some(gap) = audio.handoff.gap() {
                report.field(
                    "Media route",
                    "Opus switch gap",
                    format!("{:.2} ms", gap.as_secs_f64() * 1000.0),
                );
            }
            let lead = video_handoff.and_then(|video| {
                audio
                    .handoff
                    .first_game_packet()
                    .and_then(|opus| video.checked_duration_since(opus))
            });
            if let Some(lead) = lead {
                report.field(
                    "Media route",
                    "Opus resumed before GameStream video",
                    format!("{:.2} ms", lead.as_secs_f64() * 1000.0),
                );
            }
            eprintln!(
                "audio sink inputs: {} WebTransport, {} GameStream",
                audio.mirror_packets, audio.game_packets
            );
        }
    }

    /// Ends playback. GameStream keeps sending until its own session stops, so
    /// both tracks close first: packets from the teardown aren't a fallback.
    pub(super) fn stop(&mut self) {
        lock(&self.video).closed = true;
        if let Some(audio) = &self.audio {
            lock(audio).closed = true;
        }
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for MirrorPlayback {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn receive(
    client: NvHttpClient,
    offer: WebTransportMediaOffer,
    sink_ready: oneshot::Receiver<()>,
    video: &SharedVideo,
    audio: Option<&SharedAudio>,
) -> WorkerResult<()> {
    // Connect alongside RTSP. Claim the encoder only when the negotiated sink is ready.
    let session = timeout(ATTACH_TIMEOUT, connect_paired(&client, offer.endpoint)).await??;
    sink_ready.await?;
    if lock(video).route == VideoRoute::GameStream {
        return Ok(());
    }
    if !timeout(
        ATTACH_TIMEOUT,
        attach_media_with_video_repair(&session, MediaTicket::from_bytes(offer.ticket)),
    )
    .await??
    {
        return Err("media offer declined".into());
    }

    let mut assembler = VideoFrameAssembler::waiting_for_keyframe();
    let mut opus = OpusReorderBuffer::for_live_stream();
    let mut keyframes = KeyframeRequests::after_attach();
    let mut decoder_needs_keyframe = false;
    let mut reported_repairs = 0;
    loop {
        let (closed, game_video) = {
            let video = lock(video);
            (video.closed, video.route == VideoRoute::GameStream)
        };
        if closed || (game_video && audio.is_none_or(|audio| lock(audio).uses_game_stream())) {
            break;
        }
        keyframes.set_needed(!game_video && (decoder_needs_keyframe || assembler.needs_keyframe()));
        tokio::select! {
            // GameStream can take over while the mirror is silent.
            _ = tokio::time::sleep(ROUTE_CHECK_INTERVAL) => {}
            sent = keyframes.advance(&session) => {
                if sent {
                    decoder_needs_keyframe = false;
                }
            }
            data = session.recv_datagram() => {
                let packet = data?;
                if packet.first() == Some(&OPUS_DATAGRAM) {
                    if let Some(audio) = audio
                        && let Ok((sequence, timestamp, payload)) = parse_opus_datagram(&packet)
                        && opus.insert(sequence, timestamp, payload).is_ok()
                    {
                        while let Some(playout) = opus.take_next() {
                            match playout {
                                AudioPlayout::Opus { packet, .. } => {
                                    submit_audio(audio, video, Route::WebTransport, &packet);
                                }
                                AudioPlayout::Gap { .. } => submit_audio(audio, video, Route::WebTransport, &[]),
                            }
                        }
                    }
                    continue;
                }
                if !matches!(packet.first(), Some(&VIDEO_DATAGRAM | &VIDEO_REPAIR_DATAGRAM))
                    || assembler.insert_recovering(&packet).is_err()
                {
                    continue;
                }
                let repaired = assembler.repaired_fragments();
                if repaired != reported_repairs {
                    lock(video).repaired_fragments = repaired;
                    reported_repairs = repaired;
                }
                let keyframe = |bytes: &[u8]| is_keyframe_bitstream(bytes, VideoCodec::H264);
                while let Some(picture) = assembler.take_next_recovering(keyframe) {
                    let is_keyframe = keyframe(&picture.bytes);
                    if is_keyframe {
                        decoder_needs_keyframe = false;
                    }
                    let frame = EncodedFrame {
                        frame_number: picture.number,
                        keyframe: is_keyframe,
                        data: picture.bytes.into(),
                        received_at: Instant::now(),
                        idr_requested_at: None,
                        loss_detected_at: None,
                        host_latency: None,
                    };
                    // This path spaces its requests evenly, whatever the cause.
                    if let SubmitResult::NeedKeyframe(_) = lock(video).submit(Route::WebTransport, frame) {
                        decoder_needs_keyframe = true;
                    }
                }
            }
        }
    }
    session.close(0, "GameStream media selected");
    // The close is only sent while this runtime runs, so wait for the host's
    // answer. The transport gives up after three round trips or 100 ms.
    session.closed().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddr};
    use std::sync::atomic::{AtomicBool, Ordering};

    use hestia_crypto::ClientIdentity;
    use hestia_webtransport::encoded::{EncodedSource, EnqueueError};
    use hestia_webtransport::media::MAX_DATAGRAM_BYTES;
    use hestia_webtransport::native::Listener;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    use tokio::net::UdpSocket;

    use super::*;

    struct NullVideo;
    impl VideoSink for NullVideo {
        fn setup(&mut self, _: VideoFormat, _: u32, _: u32, _: u32) -> Result<(), String> {
            Ok(())
        }
        fn submit(&mut self, _: EncodedFrame) -> SubmitResult {
            SubmitResult::Ok
        }
    }

    struct NullAudio;
    impl AudioSink for NullAudio {
        fn setup(&mut self, _: &AudioFormat) -> Result<(), String> {
            Ok(())
        }
        fn submit(&mut self, _: &[u8]) {}
    }

    /// Playback whose picture and Opus packet last arrived over WebTransport,
    /// long enough ago for either track to fall back.
    fn playback_on_webtransport() -> MirrorPlayback {
        let mut handoff = AudioHandoff::default();
        let last = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
        handoff.note_mirror_packet(last);
        MirrorPlayback {
            audio: Some(Arc::new(Mutex::new(RoutedAudio {
                sink: Box::new(NullAudio),
                handoff,
                mirror_packets: 1,
                game_packets: 0,
                ready: true,
                mirror_compatible: true,
                closed: false,
            }))),
            video: Arc::new(Mutex::new(RoutedVideo {
                sink: Box::new(NullVideo),
                route: VideoRoute::WebTransport(last),
                mirror_frames: 1,
                repaired_fragments: 0,
                game_frames: 0,
                first_submit: None,
                game_handoff: None,
                on_first_submit: None,
                closed: false,
            })),
            stop: None,
            thread: None,
        }
    }

    /// Ends the mirror as its worker does, then delivers one GameStream
    /// picture and packet. Returns the GameStream counts and the switch gap.
    fn gamestream_after_the_mirror_ends(playback: &MirrorPlayback) -> (u32, u64, Option<Duration>) {
        let audio = playback.audio.as_ref().unwrap();
        lock(&playback.video).route.mirror_ended();
        lock(&playback.video).submit(
            Route::GameStream,
            EncodedFrame {
                frame_number: 1,
                keyframe: true,
                data: Vec::new().into(),
                received_at: Instant::now(),
                idr_requested_at: None,
                loss_detected_at: None,
                host_latency: None,
            },
        );
        submit_audio(audio, &playback.video, Route::GameStream, &[1]);
        let audio = lock(audio);
        (
            lock(&playback.video).game_frames,
            audio.game_packets,
            audio.handoff.gap(),
        )
    }

    #[test]
    fn stopping_does_not_count_the_teardown_as_a_fallback() {
        let mut playback = playback_on_webtransport();
        playback.stop();
        assert_eq!(gamestream_after_the_mirror_ends(&playback), (0, 0, None));
    }

    #[test]
    fn a_mirror_lost_during_playback_still_falls_back() {
        let playback = playback_on_webtransport();
        let (pictures, packets, gap) = gamestream_after_the_mirror_ends(&playback);
        assert_eq!((pictures, packets), (1, 1));
        assert!(gap.is_some_and(|gap| gap >= Duration::from_secs(1)));
    }

    struct SavedVideo(std::sync::mpsc::Sender<Vec<u8>>);
    impl VideoSink for SavedVideo {
        fn setup(&mut self, _: VideoFormat, _: u32, _: u32, _: u32) -> Result<(), String> {
            Ok(())
        }
        fn submit(&mut self, frame: EncodedFrame) -> SubmitResult {
            self.0.send(frame.data.to_vec()).unwrap();
            SubmitResult::Ok
        }
    }

    /// Forwards one client's datagrams, losing the first one from the host
    /// that is the size of a full video fragment once `lose` is set.
    async fn lossy_relay(outer: UdpSocket, host: SocketAddr, lose: Arc<AtomicBool>) {
        let inner = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        inner.connect(host).await.unwrap();
        let (mut up, mut down) = ([0; 2048], [0; 2048]);
        let mut client = None;
        loop {
            tokio::select! {
                Ok((size, from)) = outer.recv_from(&mut up) => {
                    client = Some(from);
                    let _ = inner.send(&up[..size]).await;
                }
                Ok(size) = inner.recv(&mut down) => {
                    let fragment = (MAX_DATAGRAM_BYTES..1200).contains(&size);
                    if fragment && lose.swap(false, Ordering::Relaxed) {
                        continue;
                    }
                    let _ = outer.send_to(&down[..size], client.unwrap()).await;
                }
            }
        }
    }

    #[tokio::test]
    async fn a_picture_missing_one_packet_is_repaired() {
        let host = ClientIdentity::generate().unwrap();
        let client = Arc::new(ClientIdentity::generate().unwrap());
        let listener = Listener::bind(
            (Ipv4Addr::LOCALHOST, 0).into(),
            vec![CertificateDer::from(host.cert_der().to_vec())],
            PrivateKeyDer::try_from(host.key_der().to_vec()).unwrap(),
            |_, _| true,
        )
        .unwrap();
        let (ticket, source) = listener.media_offers().prepare(client.cert_der()).unwrap();
        let relay = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let offer = WebTransportMediaOffer {
            endpoint: relay.local_addr().unwrap(),
            ticket: ticket.to_bytes(),
        };
        let lose = Arc::new(AtomicBool::new(false));
        tokio::spawn(lossy_relay(relay, listener.local_addr().unwrap(), lose.clone()));
        tokio::spawn(listener.run(std::future::pending()));

        let (saved, pictures) = std::sync::mpsc::channel();
        let (mut video, _audio, playback) = MirrorPlayback::start(
            NvHttpClient::new("127.0.0.1", 0, client).with_server_cert(Some(host.cert_der().to_vec())),
            offer,
            Box::new(SavedVideo(saved)),
            Box::new(NullAudio),
            false,
            || {},
        );
        video.setup(MIRROR_FORMAT, 1280, 720, 60).unwrap();
        timeout(Duration::from_secs(5), async {
            while !source.take_keyframe_request() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the mirror was not claimed");

        let mut picture = vec![0, 0, 0, 1, 0x65];
        picture.extend((0..5_000).map(|index| (index % 251) as u8 | 1));
        lose.store(true, Ordering::Relaxed);
        source.try_video(0, 0, picture.clone()).unwrap();
        let received = tokio::task::spawn_blocking(move || pictures.recv_timeout(Duration::from_secs(2)))
            .await
            .unwrap();
        assert!(!lose.load(Ordering::Relaxed), "no packet was lost");
        assert_eq!(received, Ok(picture));
        assert_eq!(lock(&playback.video).repaired_fragments, 1);
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Link {
        Open,
        Dropped,
        Slow,
    }

    /// Forwards one client's datagrams until the link is dropped or slowed to 1 Mbps.
    async fn impaired_relay(outer: UdpSocket, host: SocketAddr, link: Arc<Mutex<Link>>) {
        let inner = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        inner.connect(host).await.unwrap();
        let (mut up, mut down) = ([0; 2048], [0; 2048]);
        let mut client = None;
        loop {
            tokio::select! {
                Ok((size, from)) = outer.recv_from(&mut up) => {
                    client = Some(from);
                    if *lock(&link) != Link::Dropped {
                        let _ = inner.send(&up[..size]).await;
                    }
                }
                Ok(size) = inner.recv(&mut down) => {
                    let state = *lock(&link);
                    if state == Link::Slow {
                        tokio::time::sleep(Duration::from_micros(8 * size as u64)).await;
                    }
                    if state != Link::Dropped {
                        let _ = outer.send_to(&down[..size], client.unwrap()).await;
                    }
                }
            }
        }
    }

    struct Mirror {
        source: EncodedSource,
        link: Arc<Mutex<Link>>,
        video: Box<dyn VideoSink>,
        audio: Box<dyn AudioSink>,
        playback: MirrorPlayback,
    }

    fn picture() -> Vec<u8> {
        let mut picture = vec![0, 0, 0, 1, 0x65];
        picture.resize(40_000, 1);
        picture
    }

    async fn start_mirror() -> Mirror {
        let host = ClientIdentity::generate().unwrap();
        let client = Arc::new(ClientIdentity::generate().unwrap());
        let listener = Listener::bind(
            (Ipv4Addr::LOCALHOST, 0).into(),
            vec![CertificateDer::from(host.cert_der().to_vec())],
            PrivateKeyDer::try_from(host.key_der().to_vec()).unwrap(),
            |_, _| true,
        )
        .unwrap();
        let (ticket, source) = listener.media_offers().prepare(client.cert_der()).unwrap();
        let relay = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let offer = WebTransportMediaOffer {
            endpoint: relay.local_addr().unwrap(),
            ticket: ticket.to_bytes(),
        };
        let link = Arc::new(Mutex::new(Link::Open));
        tokio::spawn(impaired_relay(relay, listener.local_addr().unwrap(), link.clone()));
        tokio::spawn(listener.run(std::future::pending()));
        let (mut video, mut audio, playback) = MirrorPlayback::start(
            NvHttpClient::new("127.0.0.1", 0, client).with_server_cert(Some(host.cert_der().to_vec())),
            offer,
            Box::new(NullVideo),
            Box::new(NullAudio),
            true,
            || {},
        );
        audio.setup(&AudioFormat::stereo()).unwrap();
        video.setup(MIRROR_FORMAT, 1280, 720, 60).unwrap();
        Mirror {
            source,
            link,
            video,
            audio,
            playback,
        }
    }

    impl Mirror {
        /// Sends pictures and Opus over the mirror alone until pictures arrive.
        async fn play(&self, first: u32) {
            let before = lock(&self.playback.video).mirror_frames;
            for number in first..first + 300 {
                let _ = self.source.try_video(number, 0, picture());
                let _ = self.source.try_opus(number, 0, [1]);
                tokio::time::sleep(Duration::from_millis(16)).await;
                if lock(&self.playback.video).mirror_frames >= before + 10 {
                    return;
                }
            }
            panic!("the mirror did not play");
        }

        fn is_open(&self) -> bool {
            !self.playback.thread.as_ref().unwrap().is_finished()
                && self.source.try_opus(0, 0, [1]) != Err(EnqueueError::Closed)
        }
    }

    /// Plays both routes, impairs the mirror's link, and keeps both sources
    /// running. Returns the keyframe requests after the fallback, and how long
    /// after it the client's worker and the host's sender ended.
    async fn after_fallback(impaired: Link) -> (u32, Option<Duration>, Option<Duration>) {
        const OBSERVED: Duration = Duration::from_secs(5);
        let Mirror {
            source,
            link,
            mut video,
            mut audio,
            playback,
        } = start_mirror().await;
        let picture = picture();
        let (mut requests, mut client_ended, mut host_ended) = (0, None, None);
        let (mut playing, mut fallback) = (None, None::<Instant>);
        let mut ticks = tokio::time::interval(Duration::from_micros(16_667));
        for number in 0u32.. {
            ticks.tick().await;
            let sent = source.try_video(number, 0, picture.clone());
            let _ = source.try_opus(number, 0, [1]);
            let requested = source.take_keyframe_request();
            let on_mirror = lock(&playback.video).mirror_frames > 0;
            if on_mirror {
                video.submit(EncodedFrame {
                    frame_number: number,
                    keyframe: true,
                    data: picture.clone().into(),
                    received_at: Instant::now(),
                    idr_requested_at: None,
                    loss_detected_at: None,
                    host_latency: None,
                });
                audio.submit(&[1]);
                if playing.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(500) {
                    *lock(&link) = impaired;
                }
            }
            assert!(on_mirror || number < 300, "the mirror never started");
            let Some(fallback) = fallback else {
                let playback_audio = playback.audio.as_ref().unwrap();
                if lock(&playback.video).route == VideoRoute::GameStream && lock(playback_audio).uses_game_stream() {
                    assert!(lock(playback_audio).mirror_packets > 0);
                    assert_ne!(*lock(&link), Link::Open, "fell back on a healthy link");
                    fallback = Some(Instant::now());
                }
                assert!(number < 900, "the client never fell back");
                continue;
            };
            requests += u32::from(requested);
            if playback.thread.as_ref().unwrap().is_finished() {
                client_ended.get_or_insert_with(|| fallback.elapsed());
            }
            if sent == Err(EnqueueError::Closed) {
                host_ended.get_or_insert_with(|| fallback.elapsed());
            }
            if fallback.elapsed() >= OBSERVED {
                break;
            }
        }
        println!("{impaired:?}: {requests} requests, client {client_ended:?}, host {host_ended:?}");
        (requests, client_ended, host_ended)
    }

    #[tokio::test]
    async fn a_fallback_on_a_slow_link_ends_the_mirror() {
        let (requests, client, host) = after_fallback(Link::Slow).await;
        assert!(client.is_some_and(|ended| ended < Duration::from_secs(1)), "{client:?}");
        assert!(host.is_some_and(|ended| ended < Duration::from_secs(1)), "{host:?}");
        assert!(requests <= 4, "{requests} keyframe requests");
    }

    #[tokio::test]
    async fn a_fallback_on_a_dropped_link_ends_the_mirror() {
        let (requests, client, host) = after_fallback(Link::Dropped).await;
        assert!(client.is_some_and(|ended| ended < Duration::from_secs(1)), "{client:?}");
        assert!(host.is_some_and(|ended| ended < Duration::from_secs(3)), "{host:?}");
        assert!(requests <= 10, "{requests} keyframe requests");
    }

    #[tokio::test]
    async fn a_paused_source_or_a_short_outage_keeps_the_mirror() {
        let mirror = start_mirror().await;
        mirror.play(0).await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(mirror.is_open(), "ended while paused");
        mirror.play(1_000).await;

        *lock(&mirror.link) = Link::Dropped;
        for number in 2_000..2_060 {
            let _ = mirror.source.try_video(number, 0, picture());
            tokio::time::sleep(Duration::from_millis(16)).await;
        }
        *lock(&mirror.link) = Link::Open;
        assert!(mirror.is_open(), "ended during a short outage");
        mirror.play(3_000).await;
    }

    #[tokio::test]
    async fn a_video_fallback_keeps_the_mirror_while_audio_uses_it() {
        let mirror = start_mirror().await;
        mirror.play(0).await;
        lock(&mirror.playback.video).route = VideoRoute::WaitingForGameStreamKeyframe;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(mirror.is_open());
        lock(&mirror.playback.video).route = VideoRoute::GameStream;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(mirror.is_open());
    }
}
