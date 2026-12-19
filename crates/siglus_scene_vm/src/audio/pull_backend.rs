//! Per-instance pull-mode Kira backend (zero `cpal`, zero OS audio device).
//!
//! Kira continues to decode (WAV/OGG/FLAC/MP3/NWA), schedule, tween, and mix
//! every Siglus track (BGM/SE/PCM/KOE/MOV). Host runtimes (such as Urgal +
//! Godot `AudioStreamGenerator`) pull interleaved IEEE-754 float32 PCM frames
//! directly from each instance's own `Renderer`.

use std::sync::{Arc, Mutex};

use kira::manager::backend::{Backend, Renderer};

/// Cloneable sample output for one VM. It does not expose, borrow or drive the VM.
#[derive(Clone)]
pub struct PullAudioOutput(pub(crate) Arc<Mutex<Option<Renderer>>>);

impl PullAudioOutput {
    pub fn pull_f32(&self, out: &mut [f32], channels: u32) -> usize {
        pull_renderer_f32(&self.0, out, channels)
    }
}

pub struct PullBackendSettings {
    pub sample_rate: u32,
    pub renderer_slot: Arc<Mutex<Option<Renderer>>>,
}

impl Default for PullBackendSettings {
    fn default() -> Self {
        Self {
            sample_rate: 48_000,
            renderer_slot: Arc::new(Mutex::new(None)),
        }
    }
}

pub struct PullAudioBackend {
    renderer_slot: Arc<Mutex<Option<Renderer>>>,
}

impl Backend for PullAudioBackend {
    type Settings = PullBackendSettings;
    type Error = &'static str;

    fn setup(settings: Self::Settings) -> Result<(Self, u32), Self::Error> {
        let rate = settings.sample_rate.max(8_000);
        Ok((
            Self {
                renderer_slot: settings.renderer_slot,
            },
            rate,
        ))
    }

    fn start(&mut self, renderer: Renderer) -> Result<(), Self::Error> {
        let mut slot = self
            .renderer_slot
            .lock()
            .map_err(|_| "pull audio renderer mutex poisoned")?;
        *slot = Some(renderer);
        Ok(())
    }
}

/// Pull interleaved IEEE-754 float32 PCM frames from a `PullAudioBackend` renderer slot.
/// Returns the number of frames rendered.
pub fn pull_renderer_f32(
    renderer_slot: &Mutex<Option<Renderer>>,
    out_interleaved: &mut [f32],
    channels: u32,
) -> usize {
    let ch = channels.max(1) as usize;
    let frames = out_interleaved.len() / ch;
    if frames == 0 {
        return 0;
    }
    out_interleaved.fill(0.0);
    let Ok(mut slot) = renderer_slot.lock() else {
        return frames;
    };
    let Some(renderer) = slot.as_mut() else {
        return frames;
    };
    renderer.on_start_processing();
    for frame_idx in 0..frames {
        let frame = renderer.process();
        let base = frame_idx * ch;
        if ch == 1 {
            out_interleaved[base] = (0.5 * (frame.left + frame.right)).clamp(-1.0, 1.0);
        } else {
            out_interleaved[base] = frame.left.clamp(-1.0, 1.0);
            out_interleaved[base + 1] = frame.right.clamp(-1.0, 1.0);
        }
    }
    frames
}
