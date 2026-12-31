use std::fmt;
use std::sync::{Arc, Mutex};

use super::pull_backend::{PullAudioBackend, PullAudioOutput, PullBackendSettings};
#[cfg(any(target_os = "horizon", target_os = "vita"))]
use super::switch_backend::SwitchBackend as DeviceBackend;
use anyhow::{Context, Result, anyhow};
use kira::Volume;
#[cfg(all(not(test), not(any(target_os = "horizon", target_os = "vita"))))]
use kira::manager::backend::DefaultBackend as DeviceBackend;
#[cfg(all(test, not(any(target_os = "horizon", target_os = "vita"))))]
use kira::manager::backend::mock::MockBackend as DeviceBackend;
use kira::manager::backend::{Backend, Renderer};
use kira::manager::{AudioManager, AudioManagerSettings};
use kira::sound::static_sound::{StaticSoundData, StaticSoundHandle};
#[cfg(not(target_arch = "wasm32"))]
use kira::sound::streaming::{StreamingSoundData, StreamingSoundHandle};
use kira::track::{TrackBuilder, TrackHandle};
use kira::tween::Tween;

// Use the same owned PCM mixer for upstream embedded sessions and direct
// VM hosts. There is no second mock host mixer or OS-device dependency.
enum PlatformBackend {
    Device(Box<DeviceBackend>, u32),
    Pcm(PullAudioBackend, u32),
}

#[derive(Default)]
enum PlatformSettings {
    #[default]
    Device,
    Pcm(PullBackendSettings),
}

impl Backend for PlatformBackend {
    type Settings = PlatformSettings;
    type Error = String;

    fn setup(settings: Self::Settings) -> Result<(Self, u32), Self::Error> {
        match settings {
            PlatformSettings::Device => DeviceBackend::setup(Default::default())
                .map(|(b, rate)| (Self::Device(Box::new(b), rate), rate))
                .map_err(|err| format!("{err:?}")),
            PlatformSettings::Pcm(settings) => PullAudioBackend::setup(settings)
                .map(|(b, rate)| (Self::Pcm(b, rate), rate))
                .map_err(|err| format!("{err:?}")),
        }
    }

    fn start(&mut self, renderer: Renderer) -> Result<(), Self::Error> {
        match self {
            Self::Device(backend, _) => backend.start(renderer).map_err(|err| format!("{err:?}")),
            Self::Pcm(backend, _) => backend.start(renderer).map_err(|err| format!("{err:?}")),
        }
    }
}

impl PlatformBackend {
    fn sample_rate(&self) -> u32 {
        match self {
            Self::Device(_, rate) | Self::Pcm(_, rate) => *rate,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackKind {
    Bgm,
    Se,
    Pcm,
    Koe,
    Mov,
}

// Script CHECK/WAIT and the actual pull-driven mixer have different clocks.
// READY must be silent from the very first sample; the default Kira tween
// fades for ten milliseconds even when a sound has never started.
pub(crate) fn immediate_tween() -> Tween {
    Tween {
        duration: std::time::Duration::ZERO,
        ..Tween::default()
    }
}

pub(crate) fn playback_has_mixer_work(
    state: kira::sound::PlaybackState,
    command_pending: bool,
) -> bool {
    use kira::sound::PlaybackState;
    match state {
        PlaybackState::Playing | PlaybackState::Pausing | PlaybackState::Stopping => true,
        PlaybackState::Paused => command_pending,
        PlaybackState::Stopped => false,
    }
}

// Retain a stopped/replaced script owner until the actual mixer has retired
// its voice. Both static and streaming handles can own an audible taper;
// streaming additionally retains decoder resources. Do not spend script time
// to simulate mixer completion. All categories share this lifecycle.
pub(crate) trait MixerRetainedHandle {
    fn mixer_state(&self) -> kira::sound::PlaybackState;
    fn mixer_stop_immediately(&mut self);
}

impl MixerRetainedHandle for StaticSoundHandle {
    fn mixer_state(&self) -> kira::sound::PlaybackState {
        self.state()
    }
    fn mixer_stop_immediately(&mut self) {
        self.stop(immediate_tween());
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<E: Send + 'static> MixerRetainedHandle for StreamingSoundHandle<E> {
    fn mixer_state(&self) -> kira::sound::PlaybackState {
        self.state()
    }
    fn mixer_stop_immediately(&mut self) {
        stop_stream_immediately(self);
    }
}

#[derive(Debug)]
pub(crate) struct RetiredHandles<H: MixerRetainedHandle> {
    handles: Vec<H>,
}

impl<H: MixerRetainedHandle> Default for RetiredHandles<H> {
    fn default() -> Self {
        Self {
            handles: Vec::new(),
        }
    }
}

impl<H: MixerRetainedHandle> RetiredHandles<H> {
    pub(crate) fn hold(&mut self, handle: H) {
        self.reap();
        if handle.mixer_state() != kira::sound::PlaybackState::Stopped {
            self.handles.push(handle);
        }
    }
    pub(crate) fn reap(&mut self) {
        self.handles
            .retain(|handle| handle.mixer_state() != kira::sound::PlaybackState::Stopped);
    }
    pub(crate) fn has_pending_work(&mut self) -> bool {
        self.reap();
        !self.handles.is_empty()
    }
}

impl<H: MixerRetainedHandle> Drop for RetiredHandles<H> {
    fn drop(&mut self) {
        for handle in &mut self.handles {
            handle.mixer_stop_immediately();
        }
    }
}

pub(crate) type RetiredStatic = RetiredHandles<StaticSoundHandle>;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) type RetiredStreams<E> = RetiredHandles<StreamingSoundHandle<E>>;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn stop_stream_immediately<E: Send + 'static>(handle: &mut StreamingSoundHandle<E>) {
    handle.stop(immediate_tween());
}

/// Shared Kira backend.
///
/// Kira 0.9 uses `AudioManager::play` plus `StaticSoundData::output_destination(&track)`.
/// We keep one sub-track per Siglus category (BGM/SE/PCM).
pub struct AudioHub {
    manager: Option<AudioManager<PlatformBackend>>,
    host_output: bool,
    renderer_slot: Arc<Mutex<Option<Renderer>>>,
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

// The test device mock has no callback. Drain queued stop commands before
// dropping it. PullAudioBackend already detaches/drains its own stream owner.
#[cfg(all(test, not(any(target_os = "horizon", target_os = "vita"))))]
impl Drop for AudioHub {
    fn drop(&mut self) {
        self.drain_test_device();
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
        Self::with_output(cfg!(all(
            feature = "pull-audio",
            not(feature = "device-audio")
        )))
    }

    pub fn new_with_sample_rate(sample_rate: u32) -> Self {
        Self::with_backend(
            sample_rate,
            cfg!(feature = "pull-audio"),
            Arc::new(Mutex::new(None)),
        )
    }

    pub(crate) fn with_output(host_output: bool) -> Self {
        Self::with_backend(48_000, host_output, Arc::new(Mutex::new(None)))
    }

    fn with_backend(
        sample_rate: u32,
        host_output: bool,
        renderer_slot: Arc<Mutex<Option<Renderer>>>,
    ) -> Self {
        let effective_rate = sample_rate.max(8_000);
        let backend_settings = if host_output {
            PlatformSettings::Pcm(PullBackendSettings {
                sample_rate: effective_rate,
                renderer_slot: Arc::clone(&renderer_slot),
            })
        } else {
            PlatformSettings::Device
        };
        // Unscoped virtual-clock replays must not drive a real device.
        let manager = if !host_output
            && cfg!(feature = "virtual-clock")
            && !cfg!(all(
                test,
                not(any(target_os = "horizon", target_os = "vita"))
            )) {
            Err(anyhow!("virtual clock: audio off"))
        } else {
            AudioManager::<PlatformBackend>::new(AudioManagerSettings {
                backend_settings,
                ..AudioManagerSettings::default()
            })
            .map_err(|err| anyhow!("{err:?}"))
        };

        match manager {
            Ok(mut manager) => {
                let bgm = manager.add_sub_track(TrackBuilder::default()).ok();
                let se = manager.add_sub_track(TrackBuilder::default()).ok();
                let pcm = manager.add_sub_track(TrackBuilder::default()).ok();
                let koe = manager.add_sub_track(TrackBuilder::default()).ok();
                let mov = manager.add_sub_track(TrackBuilder::default()).ok();
                let sample_rate = manager.backend_mut().sample_rate();
                Self {
                    manager: Some(manager),
                    host_output,
                    renderer_slot,
                    sample_rate,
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
                    host_output,
                    renderer_slot,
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

    /// Rebuild all tracks retaining the selected backend and owner's output.
    /// Stop commands reach the old mixer before a replacement claims its slot.
    pub fn reset(&mut self) {
        #[cfg(all(test, not(any(target_os = "horizon", target_os = "vita"))))]
        self.drain_test_device();
        drop(self.manager.take());
        *self = Self::with_backend(
            self.sample_rate,
            self.host_output,
            Arc::clone(&self.renderer_slot),
        );
    }

    #[cfg(all(test, not(any(target_os = "horizon", target_os = "vita"))))]
    fn drain_test_device(&mut self) {
        if let Some(manager) = self.manager.as_mut()
            && let PlatformBackend::Device(backend, _) = manager.backend_mut()
        {
            backend.on_start_processing();
            let _ = backend.process();
        }
    }

    pub(crate) fn uses_host_output(&self) -> bool {
        self.host_output
    }

    /// Upstream host PCM output and the direct VM ABI share this same mixer.
    pub fn render_host_pcm(&mut self, output: &mut [[f32; 2]]) -> Result<()> {
        anyhow::ensure!(self.host_output, "audio is routed to a platform device");
        self.manager.as_ref().context("audio mixer unavailable")?;
        anyhow::ensure!(
            super::pull_backend::pull_renderer_stereo(&self.renderer_slot, output),
            "audio mixer unavailable"
        );
        Ok(())
    }

    pub fn pull_output(&self) -> PullAudioOutput {
        PullAudioOutput(Arc::clone(&self.renderer_slot))
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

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
        // An explicit script volume command can interrupt an in-flight fade
        // even when its requested target already matches the stored base.
        // Only the redundant periodic master updates below can be elided.
        *self.track_base_mut(kind) = volume_raw;
        self.apply_track_volume(kind);
    }

    pub fn set_track_master_volume_raw(&mut self, kind: TrackKind, volume_raw: u8) {
        let slot = self.track_master_mut(kind);
        if *slot == volume_raw {
            return;
        }
        *slot = volume_raw;
        self.apply_track_volume(kind);
    }

    pub fn set_track_volume_raw_fade(&mut self, kind: TrackKind, volume_raw: u8, fade_ms: i64) {
        *self.track_base_mut(kind) = volume_raw;
        self.apply_track_volume_fade(kind, fade_ms);
    }
}

#[cfg(all(test, not(any(target_os = "horizon", target_os = "vita"))))]
mod unified_host_output_tests {
    use super::*;

    fn generated_signal(rate: u32) -> StaticSoundData {
        StaticSoundData {
            sample_rate: rate,
            frames: vec![
                kira::Frame {
                    left: 0.5,
                    right: -0.25
                };
                2048
            ]
            .into(),
            settings: Default::default(),
            slice: None,
        }
    }

    #[test]
    fn explicit_same_target_volume_interrupts_fade_but_repeated_master_does_not() {
        // The old explicit script setter applies the selected target with
        // its default tween even if the target equals an in-flight fade.
        // Periodic unchanged Syscom master volume must not cancel that fade.
        let rate = 44_100;
        let pair = || AudioHub::with_backend(rate, true, Arc::new(Mutex::new(None)));
        let mut a = pair();
        let mut b = pair();
        let _playing_a = a.play_static(TrackKind::Se, generated_signal(rate)).unwrap();
        let _playing_b = b.play_static(TrackKind::Se, generated_signal(rate)).unwrap();
        let mut before_a = [[0.0; 2]; 128];
        let mut before_b = [[0.0; 2]; 128];
        a.render_host_pcm(&mut before_a).unwrap();
        b.render_host_pcm(&mut before_b).unwrap();
        assert_eq!(before_a, before_b);
        assert!(before_a.iter().any(|p| p[0] > 0.0));
        a.set_track_volume_raw_fade(TrackKind::Se, 0, 1000);
        b.set_track_volume_raw_fade(TrackKind::Se, 0, 1000);
        a.set_track_master_volume_raw(TrackKind::Se, 255);
        a.render_host_pcm(&mut before_a).unwrap();
        b.render_host_pcm(&mut before_b).unwrap();
        assert_eq!(before_a, before_b, "unchanged periodic master cancelled fade");
        a.set_track_volume_raw(TrackKind::Se, 0);
        b.apply_track_volume(TrackKind::Se); // exact prior explicit setter behavior
        let mut after_a = [[0.0; 2]; 1024];
        let mut after_b = [[0.0; 2]; 1024];
        a.render_host_pcm(&mut after_a).unwrap();
        b.render_host_pcm(&mut after_b).unwrap();
        let max_delta = after_a.iter().zip(after_b.iter()).map(|(x,y)| (x[0]-y[0]).abs().max((x[1]-y[1]).abs())).fold(0.0_f32,f32::max);
        eprintln!("EXPLICIT_TRACK_TARGET_WITNESS max_pcm_delta={max_delta:.6}");
        assert_eq!(max_delta, 0.0, "explicit unchanged target did not interrupt an active fade");
        assert!(after_b[960..].iter().all(|p| p[0].abs()<0.00001 && p[1].abs()<0.00001));
    }

    #[test]
    fn upstream_stereo_and_direct_abi_share_the_same_owner_mixer() {
        let rate = 44_100;
        let mut a = AudioHub::with_backend(rate, true, Arc::new(Mutex::new(None)));
        let mut b = AudioHub::with_backend(rate, true, Arc::new(Mutex::new(None)));
        assert_eq!(a.sample_rate(), rate);
        assert_eq!(b.sample_rate(), rate);
        let retained = a.pull_output();
        let _playing_a = a
            .play_static(TrackKind::Se, generated_signal(rate))
            .unwrap();
        let _playing_b = b
            .play_static(TrackKind::Se, generated_signal(rate))
            .unwrap();
        let mut raw = [[0.0; 2]; 128];
        let mut interleaved = [0.0; 256];
        a.render_host_pcm(&mut raw).unwrap();
        assert_eq!(b.pull_output().pull_f32(&mut interleaved, 2), raw.len());
        assert!(raw.iter().any(|p| p[0] > 0.0 && p[1] < 0.0));
        for (pair, flat) in raw.iter().zip(interleaved.chunks_exact(2)) {
            assert_eq!(*pair, [flat[0], flat[1]]);
        }
        a.reset();
        assert!(a.uses_host_output());
        assert_eq!(a.sample_rate(), rate);
        assert_eq!(retained.pull_f32(&mut interleaved, 2), raw.len());
        assert!(interleaved.iter().all(|v| *v == 0.0));
        b.render_host_pcm(&mut raw).unwrap();
        assert!(raw.iter().any(|p| p[0] > 0.0 && p[1] < 0.0));
        let mut device = AudioHub::with_output(false);
        assert!(device.render_host_pcm(&mut raw).is_err());
    }
}
