import { useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { useTranslation } from 'react-i18next';
import { Download, LoaderCircle, X } from 'lucide-react';
import { useSongDownloadAction } from '../application/use-song-download-action';
import type { Song } from '../domain/music';
import { IconButton } from './ui/IconButton';

interface TrackDownloadButtonProps {
  track: Song;
  size?: 'small' | 'medium' | 'large';
  iconSize?: number;
  className?: string;
}

/**
 * Standalone download icon with a small options dialog: choose MP3 or FLAC
 * and whether to save a matching `.lrc` lyrics file beside the audio.
 */
export function TrackDownloadButton({
  track,
  size = 'small',
  iconSize = 15,
  className = '',
}: TrackDownloadButtonProps) {
  const { t } = useTranslation('player');
  const { available, downloading, download } = useSongDownloadAction(track);
  const [open, setOpen] = useState(false);
  const [format, setFormat] = useState<'flac' | 'mp3'>('flac');
  const [includeLyrics, setIncludeLyrics] = useState(true);
  const dialogRef = useRef<HTMLDivElement>(null);
  const confirmRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        setOpen(false);
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    confirmRef.current?.focus({ preventScroll: true });
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [open]);

  if (!available) return null;

  const label = downloading ? t('downloadTrackBusy') : t('downloadTrack');

  return (
    <>
      <IconButton
        label={label}
        size={size}
        className={`track-download-button ${className}`.trim()}
        aria-haspopup="dialog"
        aria-expanded={open || undefined}
        data-downloading={downloading || undefined}
        disabled={downloading}
        onClick={(event) => {
          event.stopPropagation();
          setOpen(true);
        }}
      >
        {downloading ? (
          <LoaderCircle size={iconSize} className="track-download-button__spin" aria-hidden="true" />
        ) : (
          <Download size={iconSize} aria-hidden="true" />
        )}
      </IconButton>
      {open &&
        createPortal(
          <div
            className="download-dialog-backdrop"
            onPointerDown={(event) => {
              if (event.target === event.currentTarget) setOpen(false);
            }}
          >
            <div
              className="download-dialog"
              role="dialog"
              aria-modal="true"
              aria-labelledby="download-dialog-title"
              ref={dialogRef}
              onPointerDown={(event) => event.stopPropagation()}
            >
              <header className="download-dialog__header">
                <div>
                  <h2 id="download-dialog-title" className="download-dialog__title">
                    {t('downloadDialogTitle')}
                  </h2>
                  <p className="download-dialog__track" title={track.title}>
                    {track.artists.length > 0
                      ? `${track.artists.map((artist) => artist.name).join('、')} - ${track.title}`
                      : track.title}
                  </p>
                </div>
                <IconButton
                  label={t('downloadCancel')}
                  size="small"
                  className="download-dialog__close"
                  onClick={() => setOpen(false)}
                >
                  <X size={16} aria-hidden="true" />
                </IconButton>
              </header>
              <div className="download-dialog__body">
                <fieldset className="download-dialog__fieldset">
                  <legend className="download-dialog__legend">{t('downloadFormatLabel')}</legend>
                  <label
                    className={`download-dialog__option${format === 'flac' ? ' is-selected' : ''}`}
                  >
                    <input
                      type="radio"
                      name={`download-format-${track.id}`}
                      value="flac"
                      checked={format === 'flac'}
                      onChange={() => setFormat('flac')}
                    />
                    <span className="download-dialog__option-text">
                      <span className="download-dialog__option-title">{t('downloadFormatFlac')}</span>
                      <span className="download-dialog__option-hint">
                        {t('downloadFormatFlacDesc')}
                      </span>
                    </span>
                  </label>
                  <label
                    className={`download-dialog__option${format === 'mp3' ? ' is-selected' : ''}`}
                  >
                    <input
                      type="radio"
                      name={`download-format-${track.id}`}
                      value="mp3"
                      checked={format === 'mp3'}
                      onChange={() => setFormat('mp3')}
                    />
                    <span className="download-dialog__option-text">
                      <span className="download-dialog__option-title">{t('downloadFormatMp3')}</span>
                      <span className="download-dialog__option-hint">
                        {t('downloadFormatMp3Desc')}
                      </span>
                    </span>
                  </label>
                </fieldset>
                <label className="download-dialog__lyrics">
                  <input
                    type="checkbox"
                    checked={includeLyrics}
                    onChange={(event) => setIncludeLyrics(event.target.checked)}
                  />
                  <span className="download-dialog__option-text">
                    <span className="download-dialog__option-title">
                      {t('downloadLyricsLabel')}
                    </span>
                    <span className="download-dialog__option-hint">
                      {t('downloadLyricsDesc')}
                    </span>
                  </span>
                </label>
              </div>
              <footer className="download-dialog__footer">
                <button
                  type="button"
                  className="button button--quiet"
                  onClick={() => setOpen(false)}
                >
                  {t('downloadCancel')}
                </button>
                <button
                  ref={confirmRef}
                  type="button"
                  className="button button--primary download-dialog__confirm"
                  onClick={() => {
                    setOpen(false);
                    void download({ format, includeLyrics });
                  }}
                >
                  <Download size={15} aria-hidden="true" />
                  {t('downloadConfirm')}
                </button>
              </footer>
            </div>
          </div>,
          document.body,
        )}
    </>
  );
}