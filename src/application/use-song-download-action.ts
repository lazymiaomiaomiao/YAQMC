import { useCallback, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { hasHostCapability } from './host-capabilities';
import { pushPluginNotice } from './plugin-notifications';
import { getYaqmcClient } from './yaqmc-runtime';
import type { Song } from '../domain/music';

const DOWNLOAD_NOTICE_SOURCE = 'app.download';

/**
 * Download one track's decrypted audio to a file chosen in the host save dialog.
 * Only available when the shell can write exported files.
 */
export function useSongDownloadAction(song: Song): {
  available: boolean;
  downloading: boolean;
  download: () => Promise<void>;
} {
  const { t } = useTranslation('player');
  const [downloading, setDownloading] = useState(false);
  const available = hasHostCapability('fileExport');

  const download = useCallback(async () => {
    if (!available || downloading) return;
    setDownloading(true);
    try {
      const result = await getYaqmcClient().player.downloadTrack(song);
      if (!result) return;
      notify(
        'success',
        t('downloadTrackSaved', { format: result.format.toUpperCase(), path: result.path }),
      );
    } catch (error) {
      const reason = error instanceof Error && error.message ? error.message : String(error);
      notify('error', t('downloadTrackFailed', { reason }));
    } finally {
      setDownloading(false);
    }
  }, [available, downloading, song, t]);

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