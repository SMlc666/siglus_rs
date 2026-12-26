use std::fmt;

#[cfg(feature = "pull-audio")]
use std::sync::{Arc, Mutex};

#[cfg(feature = "pull-audio")]
use super::pull_backend::{PullAudioBackend as PlatformBackend, PullAudioOutput, PullBackendSettings};
#[cfg(all(
    not(feature = "pull-audio"),
    any(target_os = "horizon", target_os = "vita")
))]
use super::switch_backend::SwitchBackend as PlatformBackend;
use anyhow::{Context, Result, anyhow};
use kira::Volume;
#[cfg(all(
    not(feature = "pull-audio"),
    not(test),
    not(any(target_os = "horizon", target_os = "vita"))
))]
use kira::manager::backend::DefaultBackend as PlatformBackend;
#[cfg(feature = "pull-audio")]
use kira::manager::backend::Renderer;
#[cfg(all(test, not(feature = "pull-audio"), not(any(target_os = "horizon", target_os = "vita"))))]
use kira::manager::backend::mock::MockBackend as PlatformBackend;
use kira::manager::{AudioManager, AudioManagerSettings};
use kira::sound::static_sound::{StaticSoundData, StaticSoundHandle};
#[cfg(not(target_arch = "wasm32"))]
use kira::sound::streaming::{StreamingSoundData, StreamingSoundHandle};
use kira::track::{TrackBuilder, TrackHandle};
use kira::tween::Tween;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackKind {
    Bgm,
    Se,
    Pcm,
    Koe,
    Mov,
}

// A streaming handle must stay owned after an ordinary stop until the mixer
// actually reaches Stopped. Reaping is part of existing producer calls, not
// a new clock or audio callback. On producer teardown, unfinished fades are
// stopped immediately so the pull backend can drain their commands.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
pub(crate) struct RetiredStreams<E: Send + 'static> {
    handles: Vec<StreamingSoundHandle<E>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl<E: Send + 'static> Default for RetiredStreams<E> {
    fn default() -> Self {
        Self { handles: Vec::new() }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<E: Send + 'static> RetiredStreams<E> {
    pub(crate) fn hold(&mut self, handle: StreamingSoundHandle<E>) {
        self.reap();
        if handle.state() != kira::sound::PlaybackState::Stopped {
            self.handles.push(handle);
        }
    }

    pub(crate) fn reap(&mut self) {
        self.handles
            .retain(|handle| handle.state() != kira::sound::PlaybackState::Stopped);
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn stop_stream_immediately<E: Send + 'static>(
    handle: &mut StreamingSoundHandle<E>,
) {
    handle.stop(Tween {
        duration: std::time::Duration::ZERO,
        ..Tween::default()
    });
}

#[cfg(not(target_arch = "wasm32"))]
impl<E: Send + 'static> Drop for RetiredStreams<E> {
    fn drop(&mut self) {
        for handle in &mut self.handles {
            stop_stream_immediately(handle);
        }
    }
}

/// Shared Kira backend.
///
/// Kira 0.9 uses `AudioManager::play` plus `StaticSoundData::output_destination(&track)`.
/// We keep one sub-track per Siglus category (BGM/SE/PCM).
pub struct AudioHub {
    manager: Option<AudioManager<PlatformBackend>>,
    #[cfg(feature = "pull-audio")]
    renderer_slot: Arc<Mutex<Option<Renderer>>>,
    #[cfg(feature = "pull-audio")]
    sample_rate: u32,
    bgm: Option<TrackHandle>,
    se: Option<TrackHandle>,
    pcm: Option<TrackHandle>,
    koe: Option<TrackHandle>,
    mov: Option<TrackHandle>,
    bgm_base: u8,
    se_base: u8,
    pcm_base: u8,
    koe_base: u8,
    mov_base: u8,
    bgm_master: u8,
    se_master: u8,
    pcm_master: u8,
    koe_master: u8,
    mov_master: u8,
}

// The mock has no device callback. Drain queued stop commands before dropping
// the manager so the decoder thread releases its stream, just as on a device.
#[cfg(all(test, not(feature = "pull-audio"), not(any(target_os = "horizon", target_os = "vita"))))]
impl Drop for AudioHub {
    fn drop(&mut self) {
        if let Some(manager) = self.manager.as_mut() {
            manager.backend_mut().on_start_processing();
            let _ = manager.backend_mut().process();
        }
    }
}

impl fmt::Debug for AudioHub {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioHub")
            .field("enabled", &self.manager.is_some())
            .finish()
    }
}

impl Default for AudioHub {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioHub {
    pub fn new() -> Self {
        Self::new_with_sample_rate(48_000)
    }

    pub fn new_with_sample_rate(sample_rate: u32) -> Self {
        #[cfg(feature = "pull-audio")]
        return Self::with_backend(sample_rate, Arc::new(Mutex::new(None)));
        #[cfg(not(feature = "pull-audio"))]
        Self::with_backend(sample_rate)
    }

    fn with_backend(
        sample_rate: u32,
        #[cfg(feature = "pull-audio")] renderer_slot: Arc<Mutex<Option<Renderer>>>,
    ) -> Self {
        #[cfg(feature = "pull-audio")]
        let effective_rate = sample_rate.max(8_000);
        #[cfg(not(feature = "pull-audio"))]
        let _ = sample_rate;

        #[cfg(feature = "pull-audio")]
        let manager = {
            let settings = AudioManagerSettings {
                backend_settings: PullBackendSettings {
                    sample_rate: effective_rate,
                    renderer_slot: Arc::clone(&renderer_slot),
                },
                ..AudioManagerSettings::default()
            };
            AudioManager::<PlatformBackend>::new(settings).map_err(|e| anyhow!("{e}"))
        };

        #[cfg(not(feature = "pull-audio"))]
        // Non-pull virtual-clock replays must not use a live device. The
        // asset-free runtime unit tests use the upstream mock backend.
        let manager = if cfg!(feature = "virtual-clock")
            && !cfg!(all(test, not(any(target_os = "horizon", target_os = "vita")))) {
            Err(anyhow!("virtual clock: audio off"))
        } else {
            AudioManager::<PlatformBackend>::new(AudioManagerSettings::default())
                .map_err(|e| anyhow!("{e:?}"))
        };

        match manager {
            Ok(mut manager) => {
                let bgm = manager.add_sub_track(TrackBuilder::default()).ok();
                let se = manager.add_sub_track(TrackBuilder::default()).ok();
                let pcm = manager.add_sub_track(TrackBuilder::default()).ok();
                let koe = manager.add_sub_track(TrackBuilder::default()).ok();
                let mov = manager.add_sub_track(TrackBuilder::default()).ok();
                Self {
                    manager: Some(manager),
                    #[cfg(feature = "pull-audio")]
                    renderer_slot,
                    #[cfg(feature = "pull-audio")]
                    sample_rate: effective_rate,
                    bgm,
                    se,
                    pcm,
                    koe,
                    mov,
                    bgm_base: 255,
                    se_base: 255,
                    pcm_base: 255,
                    koe_base: 255,
                    mov_base: 255,
                    bgm_master: 255,
                    se_master: 255,
                    pcm_master: 255,
                    koe_master: 255,
                    mov_master: 255,
                }
            }
            Err(e) => {
                eprintln!("kira init failed, audio disabled: {:#}", e);
                Self {
                    manager: None,
                    #[cfg(feature = "pull-audio")]
                    renderer_slot,
                    #[cfg(feature = "pull-audio")]
                    sample_rate: effective_rate,
                    bgm: None,
                    se: None,
                    pcm: None,
                    koe: None,
                    mov: None,
                    bgm_base: 255,
                    se_base: 255,
                    pcm_base: 255,
                    koe_base: 255,
                    mov_base: 255,
                    bgm_master: 255,
                    se_master: 255,
                    pcm_master: 255,
                    koe_master: 255,
                    mov_master: 255,
                }
            }
        }
    }

    /// Rebuild all mixer tracks on scene restart, retaining the host's output
    /// endpoint and sample rate. No callback ever needs a borrow of the VM.
    pub fn reset(&mut self) {
        #[cfg(feature = "pull-audio")]
        {
            // Shut down the old owner before installing the replacement on
            // the host's retained output slot. The backend drains queued
            // immediate stops and detaches its renderer.
            drop(self.manager.take());
            *self = Self::with_backend(self.sample_rate, Arc::clone(&self.renderer_slot));
        }
        #[cfg(not(feature = "pull-audio"))]
        {
            *self = Self::new();
        }
    }

    #[cfg(feature = "pull-audio")]
    pub fn pull_output(&self) -> PullAudioOutput {
        PullAudioOutput(Arc::clone(&self.renderer_slot))
    }

    #[cfg(feature = "pull-audio")]
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    #[cfg(feature = "pull-audio")]
    pub fn pull_pcm_f32(&self, out_interleaved: &mut [f32], channels: u32) -> usize {
        super::pull_backend::pull_renderer_f32(&self.renderer_slot, out_interleaved, channels)
    }

    pub fn is_enabled(&self) -> bool {
        self.manager.is_some()
    }

    fn track_ref(&self, kind: TrackKind) -> Option<&TrackHandle> {
        match kind {
            TrackKind::Bgm => self.bgm.as_ref(),
            TrackKind::Se => self.se.as_ref(),
            TrackKind::Pcm => self.pcm.as_ref(),
            TrackKind::Koe => self.koe.as_ref(),
            TrackKind::Mov => self.mov.as_ref(),
        }
    }

    fn track_mut(&mut self, kind: TrackKind) -> Option<&mut TrackHandle> {
        match kind {
            TrackKind::Bgm => self.bgm.as_mut(),
            TrackKind::Se => self.se.as_mut(),
            TrackKind::Pcm => self.pcm.as_mut(),
            TrackKind::Koe => self.koe.as_mut(),
            TrackKind::Mov => self.mov.as_mut(),
        }
    }

    fn track_base_mut(&mut self, kind: TrackKind) -> &mut u8 {
        match kind {
            TrackKind::Bgm => &mut self.bgm_base,
            TrackKind::Se => &mut self.se_base,
            TrackKind::Pcm => &mut self.pcm_base,
            TrackKind::Koe => &mut self.koe_base,
            TrackKind::Mov => &mut self.mov_base,
        }
    }

    fn track_master_mut(&mut self, kind: TrackKind) -> &mut u8 {
        match kind {
            TrackKind::Bgm => &mut self.bgm_master,
            TrackKind::Se => &mut self.se_master,
            TrackKind::Pcm => &mut self.pcm_master,
            TrackKind::Koe => &mut self.koe_master,
            TrackKind::Mov => &mut self.mov_master,
        }
    }

    fn track_base(&self, kind: TrackKind) -> u8 {
        match kind {
            TrackKind::Bgm => self.bgm_base,
            TrackKind::Se => self.se_base,
            TrackKind::Pcm => self.pcm_base,
            TrackKind::Koe => self.koe_base,
            TrackKind::Mov => self.mov_base,
        }
    }

    fn track_master(&self, kind: TrackKind) -> u8 {
        match kind {
            TrackKind::Bgm => self.bgm_master,
            TrackKind::Se => self.se_master,
            TrackKind::Pcm => self.pcm_master,
            TrackKind::Koe => self.koe_master,
            TrackKind::Mov => self.mov_master,
        }
    }

    fn apply_track_volume(&mut self, kind: TrackKind) {
        let base = self.track_base(kind) as f64 / 255.0;
        let master = self.track_master(kind) as f64 / 255.0;
        let amp = base * master;
        let Some(track) = self.track_mut(kind) else {
            return;
        };
        track.set_volume(Volume::Amplitude(amp), Tween::default());
    }

    fn apply_track_volume_fade(&mut self, kind: TrackKind, fade_ms: i64) {
        let base = self.track_base(kind) as f64 / 255.0;
        let master = self.track_master(kind) as f64 / 255.0;
        let amp = base * master;
        let Some(track) = self.track_mut(kind) else {
            return;
        };
        let tween = if fade_ms > 0 {
            Tween {
                duration: std::time::Duration::from_millis(fade_ms as u64),
                ..Tween::default()
            }
        } else {
            Tween::default()
        };
        track.set_volume(Volume::Amplitude(amp), tween);
    }

    pub fn play_static(
        &mut self,
        kind: TrackKind,
        data: StaticSoundData,
    ) -> Result<StaticSoundHandle> {
        // Decide output destination before taking a mutable borrow of the manager.
        let data = if let Some(track) = self.track_ref(kind) {
            data.output_destination(track)
        } else {
            data
        };

        let manager = self
            .manager
            .as_mut()
            .ok_or_else(|| anyhow!("audio disabled"))?;

        manager.play(data).context("kira: play static sound")
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn play_streaming<E: Send + 'static>(
        &mut self,
        kind: TrackKind,
        data: StreamingSoundData<E>,
    ) -> Result<StreamingSoundHandle<E>> {
        let data = if let Some(track) = self.track_ref(kind) {
            data.output_destination(track)
        } else {
            data
        };
        let manager = self
            .manager
            .as_mut()
            .ok_or_else(|| anyhow!("audio disabled"))?;
        manager
            .play(data)
            .map_err(|_| anyhow!("kira: play streaming sound failed"))
    }

    pub fn set_track_volume_raw(&mut self, kind: TrackKind, volume_raw: u8) {
        *self.track_base_mut(kind) = volume_raw;
        self.apply_track_volume(kind);
    }

    pub fn set_track_master_volume_raw(&mut self, kind: TrackKind, volume_raw: u8) {
        *self.track_master_mut(kind) = volume_raw;
        self.apply_track_volume(kind);
    }

    pub fn set_track_volume_raw_fade(&mut self, kind: TrackKind, volume_raw: u8, fade_ms: i64) {
        *self.track_base_mut(kind) = volume_raw;
        self.apply_track_volume_fade(kind, fade_ms);
    }
}
