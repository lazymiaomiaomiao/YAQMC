//! Explicit, user-requested track download.
//!
//! A download reuses the normal playback pipeline: the active provider resolves
//! a source for the current account, the media preparer downloads the (possibly
//! encrypted) bytes into the cache, and [`open_playback_stream`] yields the
//! already decrypted audio stream. This module only copies that stream into a
//! user-selected file, optionally next to an `.lrc` lyrics file.
//!
//! Only sources the active account is entitled to are accepted. Preview-only
//! sources and protected HLS streams are rejected; nothing here bypasses the
//! provider's entitlement checks. The requested audio format is honoured by
//! asking the provider's resolver for the matching quality tier (MP3: 320 kbps
//! then 128 kbps; FLAC: lossless) and by rejecting a resolved source whose real
//! format differs from the requested one.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use yaqmc_provider_api::{
    AudioFormat, AudioQualityPreference, LyricDocument, LyricSyncMode,
};

use crate::audio::{
    open_playback_stream, AudioEngineError, PlaybackStreamLocation, PreparedPlaybackLocation,
};
use crate::media::{MediaPreparer, PlaybackSourceError, PlaybackSourceResolver};
use crate::player::Song;

/// Upper bound for one downloaded audio file. Long lossless tracks stay well
/// below this; the cap only protects against runaway streams.
pub const DOWNLOAD_MAX_BYTES: u64 = 512 * 1024 * 1024;
const COPY_BUFFER_BYTES: usize = 256 * 1024;

/// Audio container the user asked to save.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DownloadAudioFormat {
    Flac,
    Mp3,
}

impl DownloadAudioFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Flac => "flac",
            Self::Mp3 => "mp3",
        }
    }
}

/// Per-download options chosen in the renderer dialog.
#[derive(Clone, Copy, Debug, Default)]
pub struct TrackDownloadOptions {
    /// `None` keeps the currently resolved playback source (legacy behaviour).
    pub format: Option<DownloadAudioFormat>,
    pub include_lyrics: bool,
}

/// Result of a completed track download.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackDownloadResult {
    /// Absolute path of the written audio file.
    pub path: String,
    /// File extension of the written audio (`flac`, `mp3`, `m4a`, `wav`).
    pub format: String,
    /// Provider quality label of the resolved source (for example `SQ`).
    pub quality_label: String,
    /// Number of plaintext audio bytes written.
    pub bytes: u64,
    /// Absolute path of the written `.lrc` file, when lyrics were requested
    /// and available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lyrics_path: Option<String>,
}

#[derive(Debug, Error)]
pub enum DownloadError {
    #[error(transparent)]
    Source(#[from] PlaybackSourceError),
    #[error("this track is only available as a preview and cannot be downloaded")]
    PreviewUnavailable,
    #[error("this track's protected stream cannot be downloaded")]
    ProtectedStream,
    #[error("this track has no downloadable {0} source")]
    FormatUnavailable(&'static str),
    #[error("the destination path is invalid: {0}")]
    InvalidDestination(&'static str),
    #[error("the downloaded audio exceeded the size limit")]
    TooLarge,
    #[error("the downloaded audio ended early ({actual} of {expected} bytes)")]
    Incomplete { expected: u64, actual: u64 },
    #[error("the resolved source produced no audio data")]
    EmptySource,
    #[error("the download was interrupted")]
    Cancelled,
    #[error("writing the downloaded audio failed: {0}")]
    Io(#[from] io::Error),
}

impl From<AudioEngineError> for DownloadError {
    fn from(error: AudioEngineError) -> Self {
        match error {
            AudioEngineError::SourceCancelled | AudioEngineError::StaleCommand => Self::Cancelled,
            AudioEngineError::DecryptionFailed => Self::Source(PlaybackSourceError::DecryptionFailed),
            _ => Self::Source(PlaybackSourceError::CacheFailure),
        }
    }
}

/// Resolve `song` through the playback pipeline and write the decrypted audio
/// to `destination`.
///
/// The file is written to a sibling temporary file first and only moved into
/// place after the whole stream has been copied, so a failed download never
/// leaves a truncated audio file behind. An existing file at `destination` is
/// replaced. When `options.include_lyrics` is set and `lyrics` is present, an
/// `.lrc` file with the same base name is written next to the audio file.
pub async fn download_track(
    resolver: &dyn PlaybackSourceResolver,
    preparer: &dyn MediaPreparer,
    song: &Song,
    destination: &Path,
    options: TrackDownloadOptions,
    lyrics: Option<&LyricDocument>,
) -> Result<TrackDownloadResult, DownloadError> {
    validate_destination(destination)?;

    let source = resolve_for_download(resolver, song, options.format).await?;
    if source.is_preview || source.selection.preview {
        return Err(DownloadError::PreviewUnavailable);
    }
    let source_quality_label = source.quality_label.clone();

    let prepared = preparer.prepare(source).await?;
    if prepared.is_preview {
        return Err(DownloadError::PreviewUnavailable);
    }
    if matches!(
        &prepared.location,
        PreparedPlaybackLocation::ProtectedHls(_)
    ) {
        return Err(DownloadError::ProtectedStream);
    }
    let format = prepared.format;
    if let Some(expected) = options.format {
        let actual = match format {
            AudioFormat::Flac => Some(DownloadAudioFormat::Flac),
            AudioFormat::Mp3 => Some(DownloadAudioFormat::Mp3),
            AudioFormat::Aac | AudioFormat::Wav => None,
        };
        if actual != Some(expected) {
            return Err(DownloadError::FormatUnavailable(expected.extension()));
        }
    }

    let quality_label = if source_quality_label.trim().is_empty() {
        format.as_str().to_owned()
    } else {
        source_quality_label
    };

    // The save dialog cannot know which quality the account resolves to, so
    // the written file always carries the extension of the real audio format.
    let destination = normalized_destination(destination, format.extension());
    validate_destination(&destination)?;

    let parent = destination
        .parent()
        .filter(|directory| !directory.as_os_str().is_empty())
        .ok_or(DownloadError::InvalidDestination(
            "the destination has no parent directory",
        ))?;
    if !parent.is_dir() {
        return Err(DownloadError::InvalidDestination(
            "the destination directory does not exist",
        ));
    }

    let stream = open_playback_stream(&prepared)?;
    let temp_path = temporary_path(&destination);
    let copy_temp = temp_path.clone();
    let copied = tokio::task::spawn_blocking(move || write_stream_to_file(stream, &copy_temp))
        .await
        .map_err(|_| DownloadError::Cancelled)?;

    let bytes = match copied {
        Ok(bytes) => bytes,
        Err(error) => {
            let _ = std::fs::remove_file(&temp_path);
            return Err(error);
        }
    };

    if let Err(error) = replace_file(&temp_path, &destination) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(error);
    }

    let mut lyrics_path = None;
    if options.include_lyrics {
        if let Some(document) = lyrics {
            let lrc_destination = destination.with_extension("lrc");
            match write_lrc_file(&lrc_destination, &render_lrc(song, document)) {
                Ok(()) => lyrics_path = Some(lrc_destination.to_string_lossy().into_owned()),
                Err(error) => {
                    tracing::warn!(
                        target: "download",
                        error = %error,
                        "the audio file was saved but the lyrics file could not be written"
                    );
                }
            }
        }
    }

    Ok(TrackDownloadResult {
        path: destination.to_string_lossy().into_owned(),
        format: format.extension().to_owned(),
        quality_label,
        bytes,
        lyrics_path,
    })
}

async fn resolve_for_download(
    resolver: &dyn PlaybackSourceResolver,
    song: &Song,
    format: Option<DownloadAudioFormat>,
) -> Result<yaqmc_provider_api::ResolvedPlaybackSource, DownloadError> {
    match format {
        None => Ok(resolver.resolve(song).await?),
        Some(DownloadAudioFormat::Flac) => resolver
            .resolve_with_quality(song, Some(AudioQualityPreference::Lossless))
            .await
            .map_err(|error| match error {
                PlaybackSourceError::EntitlementInsufficient
                | PlaybackSourceError::MembershipRequired
                | PlaybackSourceError::PurchaseRequired
                | PlaybackSourceError::UrlUnavailable
                | PlaybackSourceError::ProviderFailure
                | PlaybackSourceError::DecoderUnsupported => {
                    DownloadError::FormatUnavailable("flac")
                }
                other => DownloadError::Source(other),
            }),
        Some(DownloadAudioFormat::Mp3) => {
            match resolver
                .resolve_with_quality(song, Some(AudioQualityPreference::High))
                .await
            {
                Ok(source) => Ok(source),
                Err(_) => resolver
                    .resolve_with_quality(song, Some(AudioQualityPreference::Standard))
                    .await
                    .map_err(|error| match error {
                        PlaybackSourceError::EntitlementInsufficient
                        | PlaybackSourceError::MembershipRequired
                        | PlaybackSourceError::PurchaseRequired
                        | PlaybackSourceError::UrlUnavailable
                        | PlaybackSourceError::ProviderFailure
                        | PlaybackSourceError::DecoderUnsupported => {
                            DownloadError::FormatUnavailable("mp3")
                        }
                        other => DownloadError::Source(other),
                    }),
            }
        }
    }
}

/// Render a provider lyric document as a standard LRC file using the most
/// widely accepted encoding for desktop players: UTF-8 without BOM and CRLF
/// line endings (some Windows players such as older PotPlayer builds fail to
/// recognize BOM-prefixed or LF-only `.lrc` files).
///
/// Line-level timestamps become `[mm:ss.xx]` tags; translations, when present,
/// are emitted on the following line with the same timestamp. Unsynchronized
/// lyrics keep their plain text lines after the metadata header.
pub fn render_lrc(song: &Song, document: &LyricDocument) -> String {
    const EOL: &str = "\r\n";
    let mut output = String::new();
    output.push_str(&format!("[ti:{}]{EOL}", sanitize_metadata(&song.title)));
    let artists = song
        .artists
        .iter()
        .map(|artist| artist.name.as_str())
        .collect::<Vec<_>>()
        .join("/");
    if !artists.trim().is_empty() {
        output.push_str(&format!("[ar:{}]{EOL}", sanitize_metadata(&artists)));
    }
    if !song.album.title.trim().is_empty() {
        output.push_str(&format!(
            "[al:{}]{EOL}",
            sanitize_metadata(&song.album.title)
        ));
    }

    let synced = document.sync_mode != LyricSyncMode::Unsynchronized;
    let offset_ms = document.metadata.offset_ms;
    for line in &document.lines {
        let text = line.text.trim_end_matches(['\r', '\n']);
        let Some(start_ms) = line.start_ms.filter(|_| synced) else {
            if !text.trim().is_empty() {
                output.push_str(&sanitize_metadata(text));
                output.push_str(EOL);
            }
            continue;
        };
        let time_ms = shift_offset(start_ms, offset_ms);
        let timestamp = format_lrc_time(time_ms);
        output.push_str(&format!("[{timestamp}]{text}{EOL}"));
        if let Some(translation) = line
            .translation
            .as_deref()
            .map(sanitize_metadata)
            .filter(|value| !value.trim().is_empty())
        {
            output.push_str(&format!("[{timestamp}]{translation}{EOL}"));
        }
    }
    output
}

fn sanitize_metadata(value: &str) -> String {
    value
        .replace(['\r', '\n'], " ")
        .trim()
        .to_owned()
}

fn shift_offset(start_ms: u64, offset_ms: i64) -> u64 {
    if offset_ms >= 0 {
        start_ms.saturating_add(offset_ms as u64)
    } else {
        start_ms.saturating_sub(offset_ms.unsigned_abs())
    }
}

fn format_lrc_time(ms: u64) -> String {
    let total_seconds = ms / 1_000;
    let minutes = total_seconds / 60;
    let seconds = total_seconds % 60;
    let centiseconds = (ms % 1_000) / 10;
    format!("{minutes:02}:{seconds:02}.{centiseconds:02}")
}

fn write_lrc_file(destination: &Path, content: &str) -> Result<(), DownloadError> {
    let temp_path = temporary_path(destination);
    let result = (|| -> Result<(), DownloadError> {
        let mut output = File::create(&temp_path)?;
        output.write_all(content.as_bytes())?;
        output.sync_all()?;
        drop(output);
        replace_file(&temp_path, destination)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp_path);
    }
    result
}

fn validate_destination(destination: &Path) -> Result<(), DownloadError> {
    if destination.as_os_str().is_empty() {
        return Err(DownloadError::InvalidDestination("the path is empty"));
    }
    if !destination.is_absolute() {
        return Err(DownloadError::InvalidDestination(
            "the path must be absolute",
        ));
    }
    if destination.file_name().is_none() {
        return Err(DownloadError::InvalidDestination(
            "the path must name a file",
        ));
    }
    if destination.is_dir() {
        return Err(DownloadError::InvalidDestination(
            "the path points to a directory",
        ));
    }
    Ok(())
}

fn normalized_destination(destination: &Path, extension: &str) -> PathBuf {
    match destination.extension().and_then(|value| value.to_str()) {
        Some(existing) if existing.eq_ignore_ascii_case(extension) => destination.to_path_buf(),
        _ => destination.with_extension(extension),
    }
}

fn temporary_path(destination: &Path) -> PathBuf {
    let mut name = destination
        .file_name()
        .map(|part| part.to_os_string())
        .unwrap_or_default();
    name.push(format!(".{}.part", std::process::id()));
    destination.with_file_name(name)
}

fn write_stream_to_file(
    stream: PlaybackStreamLocation,
    temp_path: &Path,
) -> Result<u64, DownloadError> {
    let mut output = File::create(temp_path)?;
    let result = match stream {
        PlaybackStreamLocation::Local(path) => {
            let mut input = File::open(path)?;
            copy_bounded(&mut input, &mut output)
        }
        PlaybackStreamLocation::Stream {
            mut reader,
            content_length,
            monitor,
        } => {
            let copied = copy_bounded(&mut reader, &mut output);
            drop(monitor);
            copied.and_then(|bytes| {
                if content_length > 0 && bytes != content_length {
                    Err(DownloadError::Incomplete {
                        expected: content_length,
                        actual: bytes,
                    })
                } else {
                    Ok(bytes)
                }
            })
        }
    }?;
    output.sync_all()?;
    Ok(result)
}

fn copy_bounded<R: Read + ?Sized>(input: &mut R, output: &mut File) -> Result<u64, DownloadError> {
    let mut buffer = vec![0_u8; COPY_BUFFER_BYTES];
    let mut total: u64 = 0;
    loop {
        let read = input.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        total = total.saturating_add(read as u64);
        if total > DOWNLOAD_MAX_BYTES {
            return Err(DownloadError::TooLarge);
        }
        output.write_all(&buffer[..read])?;
    }
    if total == 0 {
        return Err(DownloadError::EmptySource);
    }
    Ok(total)
}

fn replace_file(temp_path: &Path, destination: &Path) -> Result<(), DownloadError> {
    // `std::fs::rename` cannot replace an existing file on Windows.
    if destination.exists() {
        std::fs::remove_file(destination)?;
    }
    std::fs::rename(temp_path, destination)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::PreparedPlaybackSource;
    use async_trait::async_trait;
    use std::sync::Mutex;
    use yaqmc_provider_api::{
        AudioQuality, LyricLine, LyricMetadata, PlaybackEpochGuard, PlaybackLocation,
        PlaybackSourceSelection, ResolvedPlaybackSource,
    };

    struct StaticResolver {
        source: ResolvedPlaybackSource,
        qualities: Mutex<Vec<Option<AudioQualityPreference>>>,
    }

    impl StaticResolver {
        fn new(source: ResolvedPlaybackSource) -> Self {
            Self {
                source,
                qualities: Mutex::new(Vec::new()),
            }
        }

        fn seen(&self) -> Vec<Option<AudioQualityPreference>> {
            self.qualities.lock().expect("lock").clone()
        }
    }

    #[async_trait]
    impl PlaybackSourceResolver for StaticResolver {
        async fn resolve(&self, _song: &Song) -> Result<ResolvedPlaybackSource, PlaybackSourceError> {
            self.qualities.lock().expect("lock").push(None);
            Ok(self.source.clone())
        }

        async fn resolve_with_quality(
            &self,
            _song: &Song,
            quality: Option<AudioQualityPreference>,
        ) -> Result<ResolvedPlaybackSource, PlaybackSourceError> {
            self.qualities.lock().expect("lock").push(quality);
            if quality == Some(AudioQualityPreference::High) {
                return Err(PlaybackSourceError::UrlExpired);
            }
            Ok(self.source.clone())
        }
    }

    struct LocalPreparer;

    #[async_trait]
    impl MediaPreparer for LocalPreparer {
        async fn prepare(
            &self,
            source: ResolvedPlaybackSource,
        ) -> Result<PreparedPlaybackSource, PlaybackSourceError> {
            let path = match &source.location {
                PlaybackLocation::Local(path) => path.clone(),
                _ => return Err(PlaybackSourceError::ProviderUnsupported),
            };
            Ok(PreparedPlaybackSource {
                location: PreparedPlaybackLocation::Local(path),
                format: source.format,
                timeline_offset_ms: 0,
                timeline_end_ms: None,
                is_preview: source.is_preview,
                cache_key: source.cache_key,
                selection: source.selection,
                epoch_guard: source.epoch_guard,
                load_generation: 1,
            })
        }
    }

    fn sample_song() -> Song {
        serde_json::from_value(serde_json::json!({
            "id": "track-0",
            "title": "track-0",
            "artists": [{ "id": "artist", "name": "Artist" }],
            "album": { "id": "album", "title": "Album" },
            "artwork": { "src": "/cover.svg", "alt": "Cover", "dominantColor": "#000000" },
            "durationMs": 10_000,
            "trackNumber": 1,
            "isFavorite": false,
            "quality": "lossless",
            "availability": { "status": "available" }
        }))
        .expect("sample song")
    }

    fn resolved_source(
        location: PlaybackLocation,
        format: AudioFormat,
        bytes: usize,
        is_preview: bool,
    ) -> ResolvedPlaybackSource {
        ResolvedPlaybackSource {
            cache_key: "download-test".to_owned(),
            location,
            format,
            mime_type: Some(match format {
                AudioFormat::Flac => "audio/flac".to_owned(),
                AudioFormat::Mp3 => "audio/mpeg".to_owned(),
                _ => "application/octet-stream".to_owned(),
            }),
            quality_label: "SQ".to_owned(),
            bitrate_kbps: None,
            sample_rate_hz: None,
            bit_depth: None,
            content_length: Some(bytes as u64),
            supports_range: true,
            expires_at_ms: None,
            timeline_offset_ms: 0,
            timeline_end_ms: None,
            is_preview,
            selection: PlaybackSourceSelection {
                requested_quality: AudioQualityPreference::Automatic,
                resolved_quality: AudioQuality::Lossless,
                fallback_reason: None,
                preview: is_preview,
                quality_capabilities: Vec::new(),
            },
            epoch_guard: PlaybackEpochGuard::unrestricted(),
        }
    }

    fn flac_bytes() -> Vec<u8> {
        let mut bytes = b"fLaC".to_vec();
        bytes.extend(std::iter::repeat_n(0x5a_u8, 32 * 1024));
        bytes
    }

    fn mp3_bytes() -> Vec<u8> {
        let mut bytes = b"ID3".to_vec();
        bytes.extend(std::iter::repeat_n(0x33_u8, 16 * 1024));
        bytes
    }

    fn sample_lyrics() -> LyricDocument {
        serde_json::from_value(serde_json::json!({
            "songId": "track-0",
            "syncMode": "line",
            "metadata": { "sourceLabel": "test", "offsetMs": 0 },
            "lines": [
                { "id": "l1", "startMs": 1500, "endMs": 5000, "text": "First line", "translation": "第一行" },
                { "id": "l2", "startMs": 61040, "endMs": 65000, "text": "Second line" }
            ]
        }))
        .expect("sample lyrics")
    }

    fn options(format: Option<DownloadAudioFormat>, include_lyrics: bool) -> TrackDownloadOptions {
        TrackDownloadOptions {
            format,
            include_lyrics,
        }
    }

    #[tokio::test]
    async fn copies_local_source_and_reports_result() {
        let directory = tempfile::tempdir().expect("temp dir");
        let source_path = directory.path().join("cached.flac");
        let audio = flac_bytes();
        std::fs::write(&source_path, &audio).expect("write source");
        let destination = directory.path().join("Artist - track-0.flac");
        std::fs::write(&destination, b"stale").expect("write stale destination");

        let resolver = StaticResolver::new(resolved_source(
            PlaybackLocation::Local(source_path),
            AudioFormat::Flac,
            audio.len(),
            false,
        ));
        let preparer = LocalPreparer;

        let result = download_track(
            &resolver,
            &preparer,
            &sample_song(),
            &destination,
            options(None, false),
            None,
        )
        .await
        .expect("download");

        assert_eq!(result.bytes, audio.len() as u64);
        assert_eq!(result.format, "flac");
        assert_eq!(result.quality_label, "SQ");
        assert_eq!(result.lyrics_path, None);
        assert_eq!(result.path, destination.to_string_lossy().into_owned());
        assert_eq!(std::fs::read(&destination).expect("read output"), audio);
        assert!(
            std::fs::read_dir(directory.path())
                .expect("read dir")
                .all(|entry| !entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".part")),
            "temporary file must be renamed away"
        );
    }

    #[tokio::test]
    async fn rejects_preview_sources_without_touching_destination() {
        let directory = tempfile::tempdir().expect("temp dir");
        let source_path = directory.path().join("preview.flac");
        std::fs::write(&source_path, flac_bytes()).expect("write source");
        let destination = directory.path().join("preview-out.flac");
        let resolver = StaticResolver::new(resolved_source(
            PlaybackLocation::Local(source_path),
            AudioFormat::Flac,
            16,
            true,
        ));
        let preparer = LocalPreparer;

        let error = download_track(
            &resolver,
            &preparer,
            &sample_song(),
            &destination,
            options(Some(DownloadAudioFormat::Flac), false),
            None,
        )
        .await
        .expect_err("preview must be rejected");
        assert!(matches!(error, DownloadError::PreviewUnavailable));
        assert!(!destination.exists());
    }

    #[tokio::test]
    async fn rejects_relative_destination() {
        let directory = tempfile::tempdir().expect("temp dir");
        let resolver = StaticResolver::new(resolved_source(
            PlaybackLocation::Local(directory.path().join("a.flac")),
            AudioFormat::Flac,
            16,
            false,
        ));
        let preparer = LocalPreparer;
        let error = download_track(
            &resolver,
            &preparer,
            &sample_song(),
            Path::new("relative.flac"),
            options(None, false),
            None,
        )
        .await
        .expect_err("relative path must be rejected");
        assert!(matches!(error, DownloadError::InvalidDestination(_)));
    }

    #[tokio::test]
    async fn flac_request_asks_for_lossless_and_writes_flac() {
        let directory = tempfile::tempdir().expect("temp dir");
        let source_path = directory.path().join("lossless.flac");
        let audio = flac_bytes();
        std::fs::write(&source_path, &audio).expect("write source");
        let destination = directory.path().join("lossless-save.flac");
        let resolver = StaticResolver::new(resolved_source(
            PlaybackLocation::Local(source_path),
            AudioFormat::Flac,
            audio.len(),
            false,
        ));

        let result = download_track(
            &resolver,
            &LocalPreparer,
            &sample_song(),
            &destination,
            options(Some(DownloadAudioFormat::Flac), false),
            None,
        )
        .await
        .expect("flac download");

        assert_eq!(
            resolver.seen(),
            vec![Some(AudioQualityPreference::Lossless)]
        );
        assert_eq!(result.format, "flac");
    }

    #[tokio::test]
    async fn mp3_request_falls_back_from_high_to_standard_and_writes_mp3() {
        let directory = tempfile::tempdir().expect("temp dir");
        let source_path = directory.path().join("standard.mp3");
        let audio = mp3_bytes();
        std::fs::write(&source_path, &audio).expect("write source");
        let destination = directory.path().join("Artist - track-0.flac");
        let resolver = StaticResolver::new(resolved_source(
            PlaybackLocation::Local(source_path),
            AudioFormat::Mp3,
            audio.len(),
            false,
        ));

        let result = download_track(
            &resolver,
            &LocalPreparer,
            &sample_song(),
            &destination,
            options(Some(DownloadAudioFormat::Mp3), false),
            None,
        )
        .await
        .expect("mp3 download");

        assert_eq!(
            resolver.seen(),
            vec![
                Some(AudioQualityPreference::High),
                Some(AudioQualityPreference::Standard),
            ]
        );
        assert_eq!(result.format, "mp3");
        assert!(result.path.ends_with("Artist - track-0.mp3"));
        assert!(directory.path().join("Artist - track-0.mp3").is_file());
        assert_eq!(
            std::fs::read(directory.path().join("Artist - track-0.mp3")).expect("read output"),
            audio
        );
    }

    #[tokio::test]
    async fn rejects_a_source_whose_format_does_not_match_the_request() {
        let directory = tempfile::tempdir().expect("temp dir");
        let source_path = directory.path().join("only-lossless.flac");
        let audio = flac_bytes();
        std::fs::write(&source_path, &audio).expect("write source");
        let destination = directory.path().join("wanted-mp3.mp3");
        let resolver = StaticResolver::new(resolved_source(
            PlaybackLocation::Local(source_path),
            AudioFormat::Flac,
            audio.len(),
            false,
        ));

        let error = download_track(
            &resolver,
            &LocalPreparer,
            &sample_song(),
            &destination,
            options(Some(DownloadAudioFormat::Mp3), false),
            None,
        )
        .await
        .expect_err("format mismatch must be rejected");
        assert!(matches!(error, DownloadError::FormatUnavailable("mp3")));
        assert!(!destination.exists());
    }

    #[tokio::test]
    async fn writes_lrc_next_to_audio_when_lyrics_are_requested() {
        let directory = tempfile::tempdir().expect("temp dir");
        let source_path = directory.path().join("cached.flac");
        let audio = flac_bytes();
        std::fs::write(&source_path, &audio).expect("write source");
        let destination = directory.path().join("Artist - track-0.flac");
        let resolver = StaticResolver::new(resolved_source(
            PlaybackLocation::Local(source_path),
            AudioFormat::Flac,
            audio.len(),
            false,
        ));
        let lyrics = sample_lyrics();

        let result = download_track(
            &resolver,
            &LocalPreparer,
            &sample_song(),
            &destination,
            options(Some(DownloadAudioFormat::Flac), true),
            Some(&lyrics),
        )
        .await
        .expect("download with lyrics");

        let lrc_path = directory.path().join("Artist - track-0.lrc");
        assert_eq!(
            result.lyrics_path,
            Some(lrc_path.to_string_lossy().into_owned())
        );
        let written = std::fs::read_to_string(&lrc_path).expect("read lrc");
        assert!(!written.starts_with('\u{feff}'), "BOM breaks some players");
        assert!(written.contains("[ti:track-0]"));
        assert!(written.contains("[ar:Artist]"));
        assert!(written.contains("[al:Album]"));
        assert!(written.contains("[00:01.50]First line\r\n"));
        assert!(written.contains("[00:01.50]第一行\r\n"));
        assert!(written.contains("[01:01.04]Second line\r\n"));
    }

    #[tokio::test]
    async fn omits_lrc_when_requested_but_unavailable() {
        let directory = tempfile::tempdir().expect("temp dir");
        let source_path = directory.path().join("cached.flac");
        let audio = flac_bytes();
        std::fs::write(&source_path, &audio).expect("write source");
        let destination = directory.path().join("no-lyrics.flac");
        let resolver = StaticResolver::new(resolved_source(
            PlaybackLocation::Local(source_path),
            AudioFormat::Flac,
            audio.len(),
            false,
        ));

        let result = download_track(
            &resolver,
            &LocalPreparer,
            &sample_song(),
            &destination,
            options(Some(DownloadAudioFormat::Flac), true),
            None,
        )
        .await
        .expect("download without lyrics");

        assert_eq!(result.lyrics_path, None);
        assert!(!directory.path().join("no-lyrics.lrc").exists());
    }

    #[test]
    fn renders_unsynchronized_lyrics_and_metadata() {
        let document: LyricDocument = serde_json::from_value(serde_json::json!({
            "songId": "track-0",
            "syncMode": "unsynchronized",
            "metadata": { "sourceLabel": "test", "offsetMs": 0 },
            "lines": [
                { "id": "l1", "startMs": null, "endMs": null, "text": "Plain line" }
            ]
        }))
        .expect("unsynced lyrics");
        let rendered = render_lrc(&sample_song(), &document);
        assert!(!rendered.starts_with('\u{feff}'));
        assert!(rendered.contains("[ti:track-0]\r\n"));
        assert!(rendered.contains("\r\nPlain line\r\n"));
    }
}