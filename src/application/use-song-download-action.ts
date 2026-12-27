import { useCallback, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { hasHostCapability } from './host-capabilities';
import { pushPluginNotice } from './plugin-notifications';
import { getYaqmcClient } from './yaqmc-runtime';
import type { Song } from '../domain/music';

const DOWNLOAD_NOTICE_SOURCE = 'app.download';

export interface SongDownloadOptions {
  format: 'mp3' | 'flac';
  includeLyrics: boolean;
}

/**
 * Download one track's decrypted audio to a file chosen in the host save dialog.
 * Only available when the shell can write exported files.
 */
export function useSongDownloadAction(song: Song): {
  available: boolean;
  downloading: boolean;
  download: (options: SongDownloadOptions) => Promise<void>;
} {
  const { t } = useTranslation('player');
  const [downloading, setDownloading] = useState(false);
  const available = hasHostCapability('fileExport');

  const download = useCallback(
    async (options: SongDownloadOptions) => {
      if (!available || downloading) return;
      setDownloading(true);
      try {
        const result = await getYaqmcClient().player.downloadTrack(song, options);
        if (!result) return;
        const values = { format: result.format.toUpperCase(), path: result.path };
        if (result.lyricsPath) {
          notify(
            'success',
            t('downloadTrackSavedWithLyrics', { ...values, lyricsPath: result.lyricsPath }),
          );
        } else if (options.includeLyrics) {
          notify('success', t('downloadTrackSavedNoLyrics', values));
        } else {
          notify('success', t('downloadTrackSaved', values));
        }
      } catch (error) {
        const reason = error instanceof Error && error.message ? error.message : String(error);
        let friendly = reason;
        if (reason.includes('no downloadable flac source')) {
          friendly = t('downloadFlacUnavailable');
        } else if (reason.includes('no downloadable mp3 source')) {
          friendly = t('downloadMp3Unavailable');
        }
        notify('error', t('downloadTrackFailed', { reason: friendly }));
      } finally {
        setDownloading(false);
      }
    },
    [available, downloading, song, t],
  );

  return { available, downloading, download };
}

function notify(level: 'success' | 'error', message: string): void {
  pushPluginNotice({
    pluginId: DOWNLOAD_NOTICE_SOURCE,
    pluginName: 'YAQMC',
    level,
    message,
  });
}