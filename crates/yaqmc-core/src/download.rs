//! Explicit, user-requested track download.
//!
//! A download reuses the normal playback pipeline: the active provider resolves
//! a source for the current account, the media preparer downloads the (possibly
//! encrypted) bytes into the cache, and [`open_playback_stream`] yields the
//! already decrypted audio stream. This module only copies that stream into a
//! user-selected file.
//!
//! Only sources the active account is entitled to are accepted. Preview-only
//! sources and protected HLS streams are rejected; nothing here bypasses the
//! provider's entitlement checks.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;
use thiserror::Error;

use crate::audio::{
    open_playback_stream, AudioEngineError, PlaybackStreamLocation, PreparedPlaybackLocation,
};
use crate::media::{MediaPreparer, PlaybackSourceError, PlaybackSourceResolver};
use crate::player::Song;

/// Upper bound for one downloaded audio file. Long lossless tracks stay well
/// below this; the cap only protects against runaway streams.
pub const DOWNLOAD_MAX_BYTES: u64 = 512 * 1024 * 1024;
const COPY_BUFFER_BYTES: usize = 256 * 1024;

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
}

#[derive(Debug, Error)]
pub enum DownloadError {
    #[error(transparent)]
    Source(#[from] PlaybackSourceError),
    #[error("this track is only available as a preview and cannot be downloaded")]
    PreviewUnavailable,
    #[error("this track's protected stream cannot be downloaded")]
    ProtectedStream,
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
/// replaced.
pub async fn download_track(
    resolver: &dyn PlaybackSourceResolver,
    preparer: &dyn MediaPreparer,
    song: &Song,
    destination: &Path,
) -> Result<TrackDownloadResult, DownloadError> {
    validate_destination(destination)?;

    let source = resolver.resolve(song).await?;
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

    Ok(TrackDownloadResult {
        path: destination.to_string_lossy().into_owned(),
        format: format.extension().to_owned(),
        quality_label,
        bytes,
    })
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
    use yaqmc_provider_api::{
        AudioFormat, AudioQuality, AudioQualityPreference, PlaybackEpochGuard, PlaybackLocation,
        PlaybackSourceSelection, ResolvedPlaybackSource,
    };

    struct StaticResolver {
        source: ResolvedPlaybackSource,
    }

    #[async_trait]
    impl PlaybackSourceResolver for StaticResolver {
        async fn resolve(&self, _song: &Song) -> Result<ResolvedPlaybackSource, PlaybackSourceError> {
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
        bytes: usize,
        is_preview: bool,
    ) -> ResolvedPlaybackSource {
        ResolvedPlaybackSource {
            cache_key: "download-test".to_owned(),
            location,
            format: AudioFormat::Flac,
            mime_type: Some("audio/flac".to_owned()),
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

    #[tokio::test]
    async fn copies_local_source_and_reports_result() {
        let directory = tempfile::tempdir().expect("temp dir");
        let source_path = directory.path().join("cached.flac");
        let audio = flac_bytes();
        std::fs::write(&source_path, &audio).expect("write source");
        let destination = directory.path().join("Artist - track-0.flac");
        std::fs::write(&destination, b"stale").expect("write stale destination");

        let resolver = StaticResolver {
            source: resolved_source(
                PlaybackLocation::Local(source_path),
                audio.len(),
                false,
            ),
        };
        let preparer = LocalPreparer;

        let result = download_track(&resolver, &preparer, &sample_song(), &destination)
            .await
            .expect("download");

        assert_eq!(result.bytes, audio.len() as u64);
        assert_eq!(result.format, "flac");
        assert_eq!(result.quality_label, "SQ");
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
        let resolver = StaticResolver {
            source: resolved_source(PlaybackLocation::Local(source_path), 16, true),
        };
        let preparer = LocalPreparer;

        let error = download_track(&resolver, &preparer, &sample_song(), &destination)
            .await
            .expect_err("preview must be rejected");
        assert!(matches!(error, DownloadError::PreviewUnavailable));
        assert!(!destination.exists());
    }

    #[tokio::test]
    async fn rejects_relative_destination() {
        let directory = tempfile::tempdir().expect("temp dir");
        let resolver = StaticResolver {
            source: resolved_source(
                PlaybackLocation::Local(directory.path().join("a.flac")),
                16,
                false,
            ),
        };
        let preparer = LocalPreparer;
        let error = download_track(
            &resolver,
            &preparer,
            &sample_song(),
            Path::new("relative.flac"),
        )
        .await
        .expect_err("relative path must be rejected");
        assert!(matches!(error, DownloadError::InvalidDestination(_)));
    }
}