//! Short local cues for keyboard, gamepad and remote navigation.

use std::f32::consts::TAU;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use hestia_media::audio_fifo::SAMPLE_RATE;
use hestia_media::audio_playback::{PcmOutput, SoundBuffer};
use slint::ComponentHandle;

use crate::{AppWindow, MenuSound, Nav};

#[cfg(target_os = "android")]
use hestia_media::aaudio::AAudioOutput as Output;
#[cfg(not(target_os = "android"))]
use hestia_media::audio_out::CpalOutput as Output;

pub(crate) fn install(ui: &AppWindow) {
    // Opening and closing a device can block. Keep both off the UI thread.
    let (tx, rx) = mpsc::sync_channel(4);
    if let Err(error) = std::thread::Builder::new()
        .name("hestia-menu-audio".into())
        .spawn(move || run(rx))
    {
        log::warn!("could not start menu audio: {error}");
        return;
    }
    ui.global::<Nav>().on_play_sound(move |cue| {
        let _ = tx.try_send((cue, Instant::now()));
    });
}

fn run(rx: mpsc::Receiver<(MenuSound, Instant)>) {
    let navigate = chime(&[(0, 38, 784.0, 0.058)]);
    let confirm = chime(&[(0, 66, 659.25, 0.075), (39, 85, 987.77, 0.078)]);
    let back = chime(&[(0, 60, 659.25, 0.070), (35, 80, 440.0, 0.075)]);
    let samples = |cue| match cue {
        MenuSound::Navigate => &navigate,
        MenuSound::Confirm => &confirm,
        MenuSound::Back => &back,
    };
    let mut output = Output::default();
    let mut retry_at = Instant::now();
    while let Ok((cue, pressed)) = rx.recv() {
        if Instant::now() < retry_at || pressed.elapsed() > Duration::from_millis(150) {
            continue;
        }
        let buffer = SoundBuffer::default();
        // Have the first note ready for the very first device callback.
        buffer.play(samples(cue));
        if let Err(error) = output.start(buffer.reader()) {
            output.stop();
            log::debug!("menu audio unavailable: {error}");
            retry_at = Instant::now() + Duration::from_secs(2);
            continue;
        }
        // Release the device when navigation stops, including on launch.
        while let Ok((cue, pressed)) = rx.recv_timeout(Duration::from_secs(1)) {
            if pressed.elapsed() <= Duration::from_millis(150) {
                output.maintain();
                buffer.play(samples(cue));
            }
        }
        output.stop();
    }
}

// A soft attack and a decaying second harmonic give each note a little
// definition without a click at either end.
fn chime(notes: &[(usize, usize, f32, f32)]) -> Vec<f32> {
    const MS: usize = SAMPLE_RATE as usize / 1000;
    let mut samples = Vec::new();
    for &(start, length, frequency, gain) in notes {
        let end = (start + length) * MS;
        samples.resize(samples.len().max(end), 0.0);
        for (i, sample) in samples[start * MS..end].iter_mut().enumerate() {
            let phase = TAU * frequency * i as f32 / SAMPLE_RATE as f32;
            let attack = (i as f32 / (3 * MS) as f32).min(1.0);
            let decay = 1.0 - i as f32 / (length * MS - 1) as f32;
            *sample += gain * attack * decay * decay * (phase.sin() + 0.18 * decay * (2.0 * phase).sin());
        }
    }
    samples
}
