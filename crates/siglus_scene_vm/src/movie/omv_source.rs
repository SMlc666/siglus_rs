//! Native OMV resource ownership: one detached resource, independent index,
//! video and audio readers. Legacy scoped providers retain their old video-only
//! compatibility route; nothing opens a scoped display path on a worker.

use super::{MovieAudio, fs, read_movie_bytes};
use anyhow::{Context, Result, anyhow, bail};
use game_fs::{DetachedReadCursor, DetachedReadSource};
use siglus_assets::omv::OmvFile;
use std::io::{self, BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering},
};

enum OmvResource {
    Standalone,
    LegacyScopedVideo(Arc<[u8]>),
    Detached(DetachedReadSource),
}

pub(super) struct OmvSource {
    path: PathBuf,
    resource: OmvResource,
    // The independently scheduled audio and video decoders share the exact
    // parsed index and native file. No repeated owner reads or duplicated table.
    index: OnceLock<Result<Arc<OmvFile>, String>>,
}

impl OmvSource {
    pub(super) fn acquire(path: PathBuf) -> Result<Arc<Self>> {
        let resource = if game_fs::scoped_provider_active() {
            match game_fs::open_detached_read(&path) {
                Ok(source) => OmvResource::Detached(source),
                Err(err) if err.kind() == io::ErrorKind::Unsupported => {
                    // Compatibility only: a provider without a transferable
                    // regular resource used this video-only route previously.
                    OmvResource::LegacyScopedVideo(Arc::from(read_movie_bytes(&path)?))
                }
                Err(err) => return Err(err).context("open detached OMV resource"),
            }
        } else {
            OmvResource::Standalone
        };
        Ok(Arc::new(Self {
            path,
            resource,
            index: OnceLock::new(),
        }))
    }
    pub(super) fn path(&self) -> &Path {
        &self.path
    }
    pub(super) fn has_detached_audio(&self) -> bool {
        matches!(self.resource, OmvResource::Detached(_))
    }
    pub(super) fn index(&self) -> Result<Arc<OmvFile>> {
        self.index
            .get_or_init(|| {
                let index = match &self.resource {
                    OmvResource::Standalone => OmvFile::open(&self.path),
                    OmvResource::LegacyScopedVideo(bytes) => OmvFile::open_from_bytes(bytes),
                    OmvResource::Detached(source) => OmvFile::open_from_reader(
                        BufReader::new(source.cursor()),
                        &self.path.display().to_string(),
                    ),
                };
                index.map(Arc::new).map_err(|error| format!("{error:#}"))
            })
            .clone()
            .map_err(|error| anyhow!(error))
    }
    pub(super) fn ogg_reader(&self, index: &OmvFile) -> Result<OmvOggReader> {
        Ok(match &self.resource {
            OmvResource::Standalone => {
                OmvOggReader::File(index.open_embedded_ogg_reader(&self.path)?)
            }
            OmvResource::LegacyScopedVideo(bytes) => {
                OmvOggReader::Memory(index.open_embedded_ogg_cursor(Arc::clone(bytes))?)
            }
            OmvResource::Detached(source) => {
                OmvOggReader::Detached(open_detached_ogg(source, index.ogg_data_offset)?)
            }
        })
    }
    /// Only owner-detached GLOBAL.MOV may begin embedded Vorbis playback.
    /// Standalone and legacy scoped video behavior is not changed.
    pub(super) fn probe_audio(&self, cancel: &AtomicBool) -> Result<Option<MovieAudio>> {
        let OmvResource::Detached(source) = &self.resource else {
            return Ok(None);
        };
        if cancel.load(Ordering::Acquire) {
            return Ok(None);
        }
        let index = self.index()?;
        let reader = open_detached_ogg(source, index.ogg_data_offset)?;
        let Some(decoder) = siglus_omv_decoder::VorbisStream::open_initial(reader)? else {
            return Ok(None);
        };
        let (serial, channels, sample_rate) = decoder.audio_info();
        if !matches!(channels, 1 | 2) || sample_rate == 0 {
            bail!("unsupported OMV Vorbis channel count or sample rate");
        }
        drop(decoder);
        let end = siglus_omv_decoder::probe_vorbis_end_granule(
            BufReader::new(source.cursor()),
            index.ogg_data_offset,
            serial,
            cancel,
        )?;
        if cancel.load(Ordering::Acquire) {
            return Ok(None);
        }
        let num_frames = usize::try_from(end.context("OMV Vorbis EOS granule unavailable")?)
            .context("OMV Vorbis length exceeds native sample index")?;
        if num_frames == 0 {
            return Ok(None);
        }
        let duration_ms = ((num_frames as u128 * 1000).div_ceil(sample_rate as u128))
            .min(u64::MAX as u128) as u64;
        Ok(Some(MovieAudio {
            samples: Arc::new(Vec::new()),
            mpeg_stream: None,
            wmv_stream: None,
            omv_stream: Some(OmvStreamAudio {
                source: source.clone(),
                ogg_offset: index.ogg_data_offset,
                serial,
                channels,
                sample_rate,
                num_frames,
            }),
            channels,
            sample_rate,
            start_ms: 0,
            duration_ms: Some(duration_ms),
        }))
    }
}

type DetachedOggReader = BufReader<DetachedReadCursor>;
fn open_detached_ogg(source: &DetachedReadSource, offset: u64) -> Result<DetachedOggReader> {
    let mut reader = BufReader::new(source.cursor());
    reader.seek(SeekFrom::Start(offset))?;
    Ok(reader)
}

pub(super) enum OmvOggReader {
    File(BufReader<fs::File>),
    Memory(Cursor<Arc<[u8]>>),
    Detached(DetachedOggReader),
}
impl Read for OmvOggReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::File(r) => r.read(buf),
            Self::Memory(r) => r.read(buf),
            Self::Detached(r) => r.read(buf),
        }
    }
}
impl Seek for OmvOggReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        match self {
            Self::File(r) => r.seek(pos),
            Self::Memory(r) => r.seek(pos),
            Self::Detached(r) => r.seek(pos),
        }
    }
}

/// Exact duration and access capability for one verified hosted Vorbis stream.
#[derive(Debug, Clone)]
pub struct OmvStreamAudio {
    source: DetachedReadSource,
    ogg_offset: u64,
    serial: u32,
    channels: u16,
    sample_rate: u32,
    num_frames: usize,
}
#[cfg(not(target_arch = "wasm32"))]
impl OmvStreamAudio {
    fn open_decoder(&self) -> Result<siglus_omv_decoder::VorbisStream<DetachedOggReader>> {
        let reader = open_detached_ogg(&self.source, self.ogg_offset)?;
        let decoder = siglus_omv_decoder::VorbisStream::open_initial(reader)?
            .context("previously admitted OMV Vorbis stream missing")?;
        if decoder.audio_info() != (self.serial, self.channels, self.sample_rate) {
            bail!("OMV Vorbis stream identity changed");
        }
        Ok(decoder)
    }
}
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct OmvMovieAudioDecoder {
    info: OmvStreamAudio,
    decoder: siglus_omv_decoder::VorbisStream<DetachedOggReader>,
    produced: usize,
}
#[cfg(not(target_arch = "wasm32"))]
impl OmvMovieAudioDecoder {
    pub(super) fn new(info: OmvStreamAudio) -> Result<Self> {
        let decoder = info.open_decoder()?;
        Ok(Self {
            info,
            decoder,
            produced: 0,
        })
    }
}
#[cfg(not(target_arch = "wasm32"))]
impl kira::sound::streaming::Decoder for OmvMovieAudioDecoder {
    type Error = anyhow::Error;
    fn sample_rate(&self) -> u32 {
        self.info.sample_rate
    }
    fn num_frames(&self) -> usize {
        self.info.num_frames
    }
    fn decode(&mut self) -> Result<Vec<kira::Frame>> {
        let count = self.info.num_frames.saturating_sub(self.produced).min(4096);
        if count == 0 {
            return Ok(Vec::new());
        }
        let channels = self.info.channels as usize;
        let mut samples = vec![0.0; count * channels];
        let read = self.decoder.read_samples(&mut samples)?;
        if read == 0 || read % channels != 0 {
            bail!("OMV Vorbis ended before the verified PCM length");
        }
        // Never manufacture missing samples or expose codec terminal padding
        // beyond the exact EOS granule.
        let frames = super::convert_movie_audio_chunk_to_frames(
            &samples[..read],
            self.info.channels,
            self.info.sample_rate,
            self.info.sample_rate,
        );
        self.produced += frames.len();
        Ok(frames)
    }
    fn seek(&mut self, index: usize) -> Result<usize> {
        let target = index.min(self.info.num_frames.saturating_sub(1));
        if target < self.produced {
            // Re-prime Vorbis window state from the same file, never its path.
            self.decoder = self.info.open_decoder()?;
            self.produced = 0;
        }
        // Kira's scheduler decodes forward from the returned exact position.
        // A rewind/loop therefore has correct codec state and bounded memory.
        Ok(self.produced)
    }
}

#[cfg(all(test, feature = "pull-audio", not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use game_fs::{GameFsProvider, ReadSeek};
    use kira::sound::streaming::Decoder;
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, Instant};

    #[derive(Clone, Copy)]
    enum Grant {
        Detached,
        Legacy,
        Denied,
    }

    struct AuthoredProvider {
        path: PathBuf,
        grant: Grant,
        owner: std::thread::ThreadId,
        opens: Arc<AtomicUsize>,
        reads: Arc<AtomicUsize>,
    }

    impl GameFsProvider for AuthoredProvider {
        fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
            assert!(
                matches!(self.grant, Grant::Legacy),
                "unexpected whole-resource read"
            );
            assert_eq!(path, self.path);
            assert_eq!(std::thread::current().id(), self.owner);
            self.reads.fetch_add(1, Ordering::SeqCst);
            std::fs::read(path)
        }
        fn write(&self, _: &Path, _: &[u8]) -> io::Result<()> {
            Err(io::ErrorKind::Unsupported.into())
        }
        fn create_dir_all(&self, _: &Path) -> io::Result<()> {
            Err(io::ErrorKind::Unsupported.into())
        }
        fn remove_file(&self, _: &Path) -> io::Result<()> {
            Err(io::ErrorKind::Unsupported.into())
        }
        fn remove_dir_all(&self, _: &Path) -> io::Result<()> {
            Err(io::ErrorKind::Unsupported.into())
        }
        fn read_dir(&self, _: &Path) -> io::Result<game_fs::ReadDir> {
            Err(io::ErrorKind::Unsupported.into())
        }
        fn is_file(&self, path: &Path) -> bool {
            matches!(self.grant, Grant::Legacy) && path == self.path
        }
        fn is_dir(&self, _: &Path) -> bool {
            false
        }
        fn file_len(&self, _: &Path) -> io::Result<u64> {
            Err(io::ErrorKind::Unsupported.into())
        }
        fn open(&self, _: &Path) -> io::Result<Box<dyn ReadSeek>> {
            panic!("owner stream fallback")
        }
        fn canonicalize(&self, _: &Path) -> io::Result<PathBuf> {
            Err(io::ErrorKind::Unsupported.into())
        }
        fn open_detached_read(&self, path: &Path) -> io::Result<Box<dyn ReadSeek + Send>> {
            assert_eq!(path, self.path);
            assert_eq!(std::thread::current().id(), self.owner);
            self.opens.fetch_add(1, Ordering::SeqCst);
            match self.grant {
                Grant::Detached => Ok(Box::new(std::fs::File::open(path)?)),
                Grant::Legacy => Err(io::ErrorKind::Unsupported.into()),
                Grant::Denied => Err(io::ErrorKind::PermissionDenied.into()),
            }
        }
    }

    fn acquire(
        path: &Path,
        grant: Grant,
    ) -> (Result<Arc<OmvSource>>, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let opens = Arc::new(AtomicUsize::new(0));
        let reads = Arc::new(AtomicUsize::new(0));
        let provider = Arc::new(AuthoredProvider {
            path: path.to_owned(),
            grant,
            owner: std::thread::current().id(),
            opens: opens.clone(),
            reads: reads.clone(),
        });
        // Provider and owner callback context disappear before worker reads.
        let source = game_fs::with_provider(provider, || OmvSource::acquire(path.to_owned()));
        (source, opens, reads)
    }

    #[test]
    #[ignore = "requires the generated 1.2s stereo OMV fixture authored by Urgal CI"]
    fn generated_owned_vorbis_seek_loop() {
        let path = PathBuf::from(
            std::env::var_os("URGAL_AUTHORED_OMV_FIXTURE")
                .expect("provide generated indexed equal-duration OMV"),
        );
        let (source, opens, reads) = acquire(&path, Grant::Detached);
        let source = source.unwrap();
        let index = source.index().unwrap();
        assert_eq!(index.packets.len(), 30);
        let mut video =
            siglus_omv_decoder::TheoraVideoStream::open(source.ogg_reader(&index).unwrap())
                .unwrap();
        assert!(video.read_video_frame().unwrap().is_some());
        let track = source
            .probe_audio(&AtomicBool::new(false))
            .unwrap()
            .unwrap();
        assert!(
            track.samples.is_empty(),
            "source must remain compressed and streaming"
        );
        assert_eq!(track.duration_ms, Some(1200));
        let info = track.omv_stream.as_ref().unwrap().clone();
        assert_eq!(info.num_frames, 57_600);
        let mut decoder = OmvMovieAudioDecoder::new(info).unwrap();
        let first = decoder.decode().unwrap();
        let second = decoder.decode().unwrap();
        assert_eq!(first.len(), 4096);
        assert_eq!(second.len(), 4096);
        assert!(
            first
                .iter()
                .any(|f| f.left.abs() > 0.01 || f.right.abs() > 0.01)
        );
        assert_eq!(decoder.seek(0).unwrap(), 0);
        assert_eq!(decoder.decode().unwrap(), first);
        assert_eq!(decoder.seek(8192).unwrap(), 4096);
        assert_eq!(decoder.decode().unwrap(), second);
        let mut count = 8192;
        loop {
            let frames = decoder.decode().unwrap();
            if frames.is_empty() {
                break;
            }
            count += frames.len();
        }
        assert_eq!(count, 57_600, "exact EOS granule, no terminal padding");
        assert_eq!(decoder.seek(4096).unwrap(), 0);
        assert_eq!(decoder.decode().unwrap(), first);
        assert_eq!(decoder.decode().unwrap(), second);

        let mut ctx = crate::runtime::CommandContext::new(path.parent().unwrap().to_owned());
        let id = ctx
            .movie
            .start_audio(&mut ctx.audio, &track, 200, true)
            .unwrap();
        let output = ctx.audio.pull_output();
        let mut samples = [0.0f32; 2048];
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut previous = 0;
        let mut peak = 0.0f32;
        let mut wrapped = false;
        while Instant::now() < deadline && (!wrapped || peak <= 0.01) {
            assert_eq!(output.pull_f32(&mut samples, 2), 1024);
            peak = samples.iter().fold(peak, |peak, v| peak.max(v.abs()));
            let at = ctx
                .movie
                .audio_playback_position_ms(id)
                .expect("actual looping movie handle");
            wrapped |= previous > at + 300;
            previous = at;
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            wrapped && peak > 0.01,
            "actual Vorbis mixer must wrap and produce the authored waveform"
        );
        assert!(ctx.movie.has_audio_work());
        ctx.movie.stop_audio(id);
        let deadline = Instant::now() + Duration::from_millis(500);
        while ctx.movie.has_audio_work() && Instant::now() < deadline {
            assert_eq!(output.pull_f32(&mut samples, 2), 1024);
        }
        assert!(!ctx.movie.has_audio_work());
        assert_eq!(ctx.movie.audio_playback_position_ms(id), None);
        assert_eq!(opens.load(Ordering::SeqCst), 1);
        assert_eq!(reads.load(Ordering::SeqCst), 0);
        drop((ctx, decoder, video, source, track));
        assert_eq!(output.pull_f32(&mut samples, 2), 1024);
        assert!(samples.iter().all(|sample| *sample == 0.0));

        // The upstream idle worker now waits for new frame requests. Run
        // the actual detached source through its sleeping video worker,
        // seek forward/backward, and retire the unpolled stream. The
        // caller-owned provider must open exactly once and never be used
        // from a worker. This deliberately uses the same authored fixture.
        let wake_opens = Arc::new(AtomicUsize::new(0));
        let wake_reads = Arc::new(AtomicUsize::new(0));
        let provider = Arc::new(AuthoredProvider {
            path: path.clone(), grant: Grant::Detached,
            owner: std::thread::current().id(),
            opens: wake_opens.clone(), reads: wake_reads.clone(),
        });
        let state = game_fs::with_provider(provider, || {
            super::super::spawn_omv_stream_state(path.clone())
        }).unwrap();
        let owner = state.source.clone();
        let mut manager = super::super::MovieManager::new(path.parent().unwrap().to_owned());
        manager.omv_streams.insert(path.clone(), state);
        let settle = |state: &mut super::super::OmvStreamState, desired: usize| {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                super::super::drain_omv_stream_state(&path, state, Some(desired), false, true).unwrap();
                if state.frames.iter().any(|(index, _)| *index == desired)
                    && state.decoded_frames >= desired + super::super::OMV_STREAM_DECODE_LEAD_FRAMES + 1 {
                    break;
                }
                assert!(Instant::now() < deadline, "actual OMV worker did not deliver requested frame {desired}");
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let state = manager.omv_streams.get_mut(&path).unwrap();
        settle(state, 0);
        let first_decoded = state.decoded_frames;
        std::thread::sleep(Duration::from_millis(30));
        super::super::drain_omv_stream_state(&path, state, Some(0), false, true).unwrap();
        assert_eq!(state.decoded_frames, first_decoded, "idle stream ran beyond its lead");
        for desired in [20, 2] {
            state.request_frame.store(desired, Ordering::Release);
            state.notify_worker();
            settle(state, desired);
        }
        assert_eq!(wake_opens.load(Ordering::SeqCst), 1);
        assert_eq!(wake_reads.load(Ordering::SeqCst), 0);
        for _ in 0..=super::super::MOVIE_STREAM_IDLE_FRAMES {
            manager.evict_idle_streams();
        }
        assert!(!manager.omv_streams.contains_key(&path));
        let deadline = Instant::now() + Duration::from_secs(2);
        while Arc::strong_count(&owner) > 1 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(Arc::strong_count(&owner), 1, "idle OMV wake worker retained detached resource");
        eprintln!("GENERATED_OMV_WAKE=PASS REQUESTS=0,20,2 IDLE_DROP=PASS DETACHED_OPENS=1 BULK_READS=0");

        let (legacy, legacy_opens, legacy_reads) = acquire(&path, Grant::Legacy);
        let legacy = legacy.unwrap();
        assert!(!legacy.has_detached_audio());
        assert_eq!(legacy.index().unwrap().packets.len(), 30);
        assert!(
            legacy
                .probe_audio(&AtomicBool::new(false))
                .unwrap()
                .is_none()
        );
        assert_eq!(legacy_opens.load(Ordering::SeqCst), 1);
        assert_eq!(legacy_reads.load(Ordering::SeqCst), 1);
        let (denied, _, denied_reads) = acquire(&path, Grant::Denied);
        assert!(denied.is_err());
        assert_eq!(denied_reads.load(Ordering::SeqCst), 0);
    }
}
