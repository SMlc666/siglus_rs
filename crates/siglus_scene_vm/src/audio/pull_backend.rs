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
    owns_renderer: bool,
}

impl Backend for PullAudioBackend {
    type Settings = PullBackendSettings;
    type Error = &'static str;

    fn setup(settings: Self::Settings) -> Result<(Self, u32), Self::Error> {
        let rate = settings.sample_rate.max(8_000);
        Ok((
            Self {
                renderer_slot: settings.renderer_slot,
                owns_renderer: false,
            },
            rate,
        ))
    }

    fn start(&mut self, renderer: Renderer) -> Result<(), Self::Error> {
        let mut slot = self
            .renderer_slot
            .lock()
            .map_err(|_| "pull audio renderer mutex poisoned")?;
        if self.owns_renderer || slot.is_some() {
            return Err("pull audio renderer slot already occupied");
        }
        *slot = Some(renderer);
        self.owns_renderer = true;
        Ok(())
    }
}

impl Drop for PullAudioBackend {
    fn drop(&mut self) {
        if !self.owns_renderer {
            return;
        }
        // Detach from host pulls first. No mixer processing or decoder work
        // happens while holding the shared output lock.
        let old = match self.renderer_slot.lock() {
            Ok(mut slot) => slot.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        if let Some(mut renderer) = old {
            // BGM's Drop queued immediate stops. A pull backend has no
            // device callback to apply them when the host stops pulling.
            // As with the mock backend, one discarded sample publishes the
            // stopped state to the decoder thread before releasing it.
            renderer.on_start_processing();
            let _ = renderer.process();
        }
    }
}

// Every host output advances the same owner mixer. The ABI can clamp or
// downmix its interleaved presentation without changing native stereo PCM.
fn pull_renderer_frames(
    renderer_slot: &Mutex<Option<Renderer>>,
    frames: usize,
    mut output: impl FnMut(usize, f32, f32),
) -> bool {
    let Ok(mut slot) = renderer_slot.lock() else {
        return false;
    };
    let Some(renderer) = slot.as_mut() else {
        return false;
    };
    renderer.on_start_processing();
    for i in 0..frames {
        let frame = renderer.process();
        output(i, frame.left, frame.right);
    }
    true
}

pub(crate) fn pull_renderer_stereo(
    renderer_slot: &Mutex<Option<Renderer>>,
    output: &mut [[f32; 2]],
) -> bool {
    pull_renderer_frames(renderer_slot, output.len(), |i, left, right| {
        output[i] = [left, right];
    })
}

/// Pull interleaved IEEE-754 float32 PCM frames from a `PullAudioBackend` renderer slot.
/// Returns the number of frames rendered, or silent frames if detached.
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
    pull_renderer_frames(renderer_slot, frames, |frame_idx, left, right| {
        let base = frame_idx * ch;
        if ch == 1 {
            out_interleaved[base] = (0.5 * (left + right)).clamp(-1.0, 1.0);
        } else {
            out_interleaved[base] = left.clamp(-1.0, 1.0);
            out_interleaved[base + 1] = right.clamp(-1.0, 1.0);
        }
    });
    frames
}

#[cfg(test)]
mod tests {
    use super::*;
    use kira::manager::{AudioManager, AudioManagerSettings};

    #[test]
    fn failing_second_owner_does_not_clear_live_renderer() {
        let slot = Arc::new(Mutex::new(None));
        let make = || {
            AudioManager::<PullAudioBackend>::new(AudioManagerSettings {
                backend_settings: PullBackendSettings {
                    sample_rate: 48_000,
                    renderer_slot: Arc::clone(&slot),
                },
                ..Default::default()
            })
        };
        let first = make().unwrap();
        assert!(slot.lock().unwrap().is_some());
        assert!(make().is_err());
        assert!(slot.lock().unwrap().is_some());
        drop(first);
        assert!(slot.lock().unwrap().is_none());
        let replacement = make().unwrap();
        assert!(slot.lock().unwrap().is_some());
        drop(replacement);
        assert!(slot.lock().unwrap().is_none());
    }
}
