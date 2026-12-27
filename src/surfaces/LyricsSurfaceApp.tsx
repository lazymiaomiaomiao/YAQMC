import {
  AlignCenter,
  AlignLeft,
  AlignRight,
  Contrast,
  GripHorizontal,
  Lock,
  Palette,
  Pause,
  Play,
  Settings2,
  SkipBack,
  SkipForward,
  Unlock,
  X,
} from 'lucide-react';
import { lazy, Suspense, useEffect, useMemo, useRef, useState, type CSSProperties } from 'react';
import { useTranslation } from 'react-i18next';
import {
  closeLyricsSurface,
  estimatedSurfacePosition,
  setLyricsSurfaceInteraction,
  showLyricsSettings,
  useLyricsSurfaceRuntime,
  useProjectedLyrics,
  type TimedProjection,
} from '../application/lyrics-surface-runtime';
import {
  usePreferencesRuntime,
  usePreferencesStore,
  type LyricSurfaceSettings,
  type SurfaceKind,
} from '../application/preferences';
import { wordProgress } from '../application/lyrics-timing';
import { presentLyricLine } from '../application/lyrics-text';
import { useLyricTextScript } from '../application/use-lyric-text-script';
import { shouldShowLyricSecondary } from '../application/lyrics-presentation';
import {
  visibleSurfaceInteractionState,
  pointerInsideSurface,
} from '../application/lyrics-surface-interaction';
import {
  drivePercentageClock,
  freezePercentageClock,
  subscribeSurfaceVisualActive,
  surfaceVisualActive,
} from '../application/lyrics-surface-visual';
import { usePlatformDiagnosticsRuntime } from '../application/platform-integration';
import type { LyricDocument, LyricLine, LyricWord } from '../domain/music';
import { joinArtistNames } from '../utils/format';
import { IconButton } from '../components/ui/IconButton';
import { resolveArtworkSource } from '../application/artwork-resolver';
import { useSafeArtworkSource } from '../application/artwork-source';
import { getYaqmcClient } from '../application/yaqmc-runtime';

const SurfacePlaybackDiagnostics = __YAQMC_QA_BUILD__
  ? lazy(async () => {
      const module = await import('../development/PlaybackDiagnostics');
      return { default: module.SurfacePlaybackDiagnostics };
    })
  : null;

export interface SurfaceProps {
  kind: SurfaceKind;
  settings: LyricSurfaceSettings;
  projection: TimedProjection | null;
  document: LyricDocument | null;
  current: LyricLine | null;
  next: LyricLine | null;
  wordIndex: number;
}

export function LyricsUnlockControl({ kind }: { kind: SurfaceKind }) {
  const { t } = useTranslation('settings', { keyPrefix: 'surfaces' });
  const [pending, setPending] = useState(false);
  const [failed, setFailed] = useState(false);

  usePlatformDiagnosticsRuntime();
  useEffect(() => {
    getYaqmcClient();
  }, []);

  const unlock = async () => {
    if (pending) return;
    setPending(true);
    setFailed(false);
    try {
      await getYaqmcClient().invoke('lyrics_surface_unlock', { kind });
    } catch {
      setFailed(true);
    } finally {
      setPending(false);
    }
  };

  return (
    <main className="lyrics-unlock-root">
      <button
        type="button"
        className="lyrics-unlock-button yaqmc-no-drag"
        aria-label={t('unlockSurface', { name: t(kind) })}
        title={t('unlockSurface', { name: t(kind) })}
        data-failed={failed || undefined}
        disabled={pending}
        onClick={() => void unlock()}
      >
        <Unlock size={18} />
      </button>
    </main>
  );
}

type SurfaceStyle = CSSProperties & {
  '--surface-lyric-primary': string;
  '--surface-lyric-secondary': string;
  '--surface-window-opacity': string;
  '--surface-font-size': string;
  '--surface-secondary-font-size': string;
  '--surface-font-family': string;
  '--surface-text-align': string;
};

function fontFamily(settings: LyricSurfaceSettings): string {
  if (settings.fontMode === 'application') return 'var(--font-display)';
  if (settings.fontMode === 'custom' && settings.customFontFamily.trim()) {
    const family = settings.customFontFamily.replace(/["'\\;]/g, '').trim();
    return `"${family}", 'SF Pro Display', 'SF Pro', 'Segoe UI Variable Display', 'Segoe UI', 'PingFang SC', 'Noto Sans CJK SC', 'Noto Sans SC', sans-serif`;
  }
  return 'system-ui, -apple-system, BlinkMacSystemFont, sans-serif';
}

function useSurfaceHover(interactive: boolean, rootRef: { current: HTMLElement | null }) {
  const [hovered, setHovered] = useState(false);
  const leaveTimer = useRef<number | null>(null);

  const cancelLeave = () => {
    if (leaveTimer.current !== null) {
      window.clearTimeout(leaveTimer.current);
      leaveTimer.current = null;
    }
  };
  const confirmPointer = (clientX: number, clientY: number) => {
    if (!interactive) return false;
    if (!pointerInsideSurface(rootRef.current, clientX, clientY)) return false;
    cancelLeave();
    setHovered(true);
    return true;
  };
  const onPointerEnter = (event: { clientX: number; clientY: number }) => {
    confirmPointer(event.clientX, event.clientY);
    cancelLeave();
    if (interactive) setHovered(true);
  };
  const onPointerMove = (event: { clientX: number; clientY: number }) => {
    confirmPointer(event.clientX, event.clientY);
  };
  const onPointerLeave = (event: { clientX: number; clientY: number }) => {
    const x = event.clientX;
    const y = event.clientY;
    cancelLeave();
    leaveTimer.current = window.setTimeout(() => {
      if (pointerInsideSurface(rootRef.current, x, y)) {
        setHovered(true);
        return;
      }
      setHovered(false);
    }, 90);
  };

  useEffect(
    () => () => {
      if (leaveTimer.current !== null) window.clearTimeout(leaveTimer.current);
    },
    [],
  );

  useEffect(() => {
    if (!interactive || !hovered) return;
    const onMove = (event: PointerEvent) => {
      if (pointerInsideSurface(rootRef.current, event.clientX, event.clientY)) {
        cancelLeave();
        setHovered(true);
      }
    };
    window.addEventListener('pointermove', onMove);
    return () => window.removeEventListener('pointermove', onMove);
  }, [hovered, interactive, rootRef]);

  return {
    hovered: interactive && hovered,
    onPointerEnter,
    onPointerMove,
    onPointerLeave,
  };
}

function SurfaceWord({
  word,
  clockRevision,
  projection,
  documentOffsetMs,
  presentationOffsetMs,
  jump,
}: {
  word: LyricWord;
  clockRevision: number;
  projection: TimedProjection;
  documentOffsetMs: number;
  presentationOffsetMs: number;
  jump: boolean;
}) {
  const element = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    let animation: Animation | undefined;
    const apply = () => {
      animation?.cancel();
      animation = undefined;
      const node = element.current;
      if (!node) return;
      const position =
        estimatedSurfacePosition(projection) + presentationOffsetMs - documentOffsetMs;
      const progress = position >= word.endMs ? 1 : wordProgress(word, position);
      node.dataset.state =
        progress >= 1 ? 'complete' : position >= word.startMs ? 'current' : 'future';
      const remaining = Math.max(0, word.endMs - position);
      const active = surfaceVisualActive();
      if (node.dataset.state !== 'current' || !projection.value.isPlaying || !active) {
        freezePercentageClock(node, '--word-progress', progress);
      } else {
        drivePercentageClock(
          node,
          '--word-progress',
          progress,
          remaining,
          word.endMs - word.startMs,
        );
      }
      if (
        jump &&
        active &&
        node.dataset.state === 'current' &&
        node.animate &&
        !window.matchMedia?.('(prefers-reduced-motion: reduce)').matches
      ) {
        animation = node.animate(
          [
            { transform: 'translateY(0)' },
            { transform: 'translateY(-0.1em)', offset: 0.35 },
            { transform: 'translateY(0)' },
          ],
          { duration: Math.max(1, word.endMs - word.startMs), easing: 'ease-in-out' },
        );
        animation.currentTime = Math.max(0, position - word.startMs);
        if (!projection.value.isPlaying) animation.pause();
      }
    };
    apply();
    const stopVisual = subscribeSurfaceVisualActive(apply);
    return () => {
      stopVisual();
      animation?.cancel();
    };
  }, [clockRevision, documentOffsetMs, jump, presentationOffsetMs, projection, word]);
  return (
    <span
      ref={element}
      className="surface-word"
      style={{ '--word-progress': '0%' } as CSSProperties}
    >
      <span>{word.text}</span>
      <span aria-hidden="true">{word.text}</span>
    </span>
  );
}

function SurfaceLine({
  line: sourceLine,
  wordIndex,
  projection,
  active,
  document,
}: {
  line: LyricLine;
  wordIndex: number;
  projection: TimedProjection | null;
  active: boolean;
  document: LyricDocument | null;
}) {
  const lyrics = usePreferencesStore((state) => state.lyrics);
  const chineseScript = useLyricTextScript();
  const line = useMemo(
    () => presentLyricLine(sourceLine, chineseScript),
    [chineseScript, sourceLine],
  );
  const primary =
    active && projection && document?.syncMode === 'word' && line.words.length > 0
      ? line.words.map((word, index) => (
          <SurfaceWord
            key={`${word.startMs}-${index}`}
            word={word}
            clockRevision={wordIndex}
            projection={projection}
            documentOffsetMs={document.metadata.offsetMs}
            presentationOffsetMs={lyrics.timingOffsetMs}
            jump={lyrics.wordEffect === 'jump'}
          />
        ))
      : line.text;
  return (
    <span key={line.id} className="lyrics-surface__line" data-active={active || undefined}>
      <span className="lyrics-surface__primary">{primary}</span>
      {shouldShowLyricSecondary(
        lyrics.romanization,
        line.romanization,
        line.text,
        'romanization',
      ) && <small>{line.romanization}</small>}
      {shouldShowLyricSecondary(lyrics.translation, line.translation, line.text, 'translation') && (
        <small>{line.translation}</small>
      )}
    </span>
  );
}

const DESKTOP_STYLE_PRESETS = [
  { id: 'white', label: 'White', primaryColor: '#FFFFFF', secondaryColor: '#C7CBC2' },
  { id: 'qq-green', label: 'Green', primaryColor: '#1ECE9A', secondaryColor: '#BFEFE0' },
  { id: 'sky-blue', label: 'Blue', primaryColor: '#5CC8FF', secondaryColor: '#C6EAFF' },
  { id: 'warm-gold', label: 'Gold', primaryColor: '#FFD166', secondaryColor: '#F7E3B5' },
  { id: 'sakura-pink', label: 'Pink', primaryColor: '#FF8FAB', secondaryColor: '#FFD6E0' },
  { id: 'lilac', label: 'Violet', primaryColor: '#C792EA', secondaryColor: '#E5D0F5' },
] as const;

function DesktopStyleBar({ settings }: { settings: LyricSurfaceSettings }) {
  const { t: surfaces } = useTranslation('settings', { keyPrefix: 'surfaces' });
  const updateSurface = usePreferencesStore((state) => state.updateSurface);

  const changeFontSize = (delta: number) => {
    const fontSize = Math.max(18, Math.min(56, Math.round(settings.fontSize) + delta));
    const secondaryFontSize = Math.max(10, Math.min(28, Math.round(fontSize * 52) / 100));
    updateSurface('desktop', { fontSize, secondaryFontSize });
  };

  const toggleLineMode = () => {
    updateSurface('desktop', {
      lineMode: settings.lineMode === 'single' ? 'double' : 'single',
    });
  };

  const cycleAlignment = () => {
    const next =
      settings.alignment === 'left'
        ? 'center'
        : settings.alignment === 'center'
          ? 'right'
          : 'left';
    updateSurface('desktop', { alignment: next });
  };

  const toggleBackground = () => {
    const next =
      settings.backgroundOpacity === 0 ? 55 : settings.backgroundOpacity < 75 ? 82 : 0;
    updateSurface('desktop', { backgroundOpacity: next });
  };

  const AlignmentIcon =
    settings.alignment === 'left'
      ? AlignLeft
      : settings.alignment === 'right'
        ? AlignRight
        : AlignCenter;

  return (
    <div
      className="lyrics-surface__style-bar yaqmc-no-drag"
      role="toolbar"
      aria-label={surfaces('quickStyle')}
    >
      {DESKTOP_STYLE_PRESETS.map((preset) => {
        const active = settings.primaryColor.toUpperCase() === preset.primaryColor;
        return (
          <button
            key={preset.id}
            type="button"
            className="lyrics-surface__swatch yaqmc-no-drag"
            style={{ backgroundColor: preset.primaryColor }}
            aria-label={surfaces('styleColorPreset', { name: preset.label })}
            aria-pressed={active}
            data-active={active || undefined}
            onClick={() =>
              updateSurface('desktop', {
                primaryColor: preset.primaryColor,
                secondaryColor: preset.secondaryColor,
              })
            }
          />
        );
      })}
      <span className="lyrics-surface__divider" aria-hidden="true" />
      <button
        type="button"
        className="lyrics-surface__style-btn yaqmc-no-drag"
        aria-label={surfaces('decreaseFontSize')}
        title={surfaces('decreaseFontSize')}
        onClick={() => changeFontSize(-2)}
      >
        A-
      </button>
      <button
        type="button"
        className="lyrics-surface__style-btn yaqmc-no-drag"
        aria-label={surfaces('increaseFontSize')}
        title={surfaces('increaseFontSize')}
        onClick={() => changeFontSize(2)}
      >
        A+
      </button>
      <button
        type="button"
        className="lyrics-surface__style-btn yaqmc-no-drag"
        aria-label={surfaces('toggleLineMode')}
        title={surfaces('toggleLineMode')}
        data-active={settings.lineMode === 'double' || undefined}
        onClick={toggleLineMode}
      >
        {settings.lineMode === 'double' ? '2L' : '1L'}
      </button>
      <button
        type="button"
        className="lyrics-surface__style-btn yaqmc-no-drag"
        aria-label={surfaces('cycleAlignment')}
        title={surfaces('cycleAlignment')}
        onClick={cycleAlignment}
      >
        <AlignmentIcon size={13} />
      </button>
      <button
        type="button"
        className="lyrics-surface__style-btn yaqmc-no-drag"
        aria-label={surfaces('toggleBackground')}
        title={surfaces('toggleBackground')}
        data-active={settings.backgroundOpacity > 0 || undefined}
        onClick={toggleBackground}
      >
        <Contrast size={13} />
      </button>
    </div>
  );
}

function SurfaceControls({
  kind,
  projection,
  styleOpen,
  onToggleStyle,
}: {
  kind: SurfaceKind;
  projection: TimedProjection | null;
  styleOpen?: boolean;
  onToggleStyle?: () => void;
}) {
  const { t } = useTranslation('player');
  const { t: navigation } = useTranslation('navigation');
  const { t: common } = useTranslation('common');
  const { t: surfaces } = useTranslation('settings', { keyPrefix: 'surfaces' });
  return (
    <div className="lyrics-surface__controls yaqmc-no-drag">
      <span className="lyrics-surface__drag yaqmc-drag">
        <GripHorizontal size={15} />
      </span>
      <IconButton
        label={t('previous')}
        size="small"
        className="yaqmc-no-drag"
        onClick={() => void getYaqmcClient().player.previous()}
      >
        <SkipBack size={14} fill="currentColor" />
      </IconButton>
      <IconButton
        label={projection?.value.isPlaying ? common('pause') : common('play')}
        size="small"
        className="yaqmc-no-drag"
        onClick={() => void getYaqmcClient().player.toggle()}
      >
        {projection?.value.isPlaying ? <Pause size={14} /> : <Play size={14} fill="currentColor" />}
      </IconButton>
      <IconButton
        label={t('next')}
        size="small"
        className="yaqmc-no-drag"
        onClick={() => void getYaqmcClient().player.next()}
      >
        <SkipForward size={14} fill="currentColor" />
      </IconButton>
      <span className="lyrics-surface__divider" aria-hidden="true" />
      {kind === 'desktop' && onToggleStyle && (
        <IconButton
          label={surfaces('quickStyle')}
          size="small"
          className="yaqmc-no-drag"
          aria-pressed={styleOpen}
          onClick={onToggleStyle}
        >
          <Palette size={14} />
        </IconButton>
      )}
      <IconButton
        label={surfaces('lock')}
        size="small"
        className="yaqmc-no-drag"
        onClick={() => void setLyricsSurfaceInteraction(kind, 'passive-locked')}
      >
        <Lock size={14} />
      </IconButton>
      <IconButton
        label={navigation('settings')}
        size="small"
        className="yaqmc-no-drag"
        onClick={() => void showLyricsSettings()}
      >
        <Settings2 size={14} />
      </IconButton>
      <IconButton
        label={common('close')}
        size="small"
        className="lyrics-surface__close yaqmc-no-drag"
        onClick={() => void closeLyricsSurface(kind)}
      >
        <X size={14} />
      </IconButton>
    </div>
  );
}

function EmptyLyric() {
  const { t } = useTranslation('lyrics');
  return <span className="lyrics-surface__empty">{t('timingUnavailable')}</span>;
}

export function DesktopSurface(props: SurfaceProps) {
  const { settings, projection, document, current, next, wordIndex } = props;
  const interactive = settings.interaction === 'interactive';
  const rootRef = useRef<HTMLElement | null>(null);
  const hover = useSurfaceHover(interactive, rootRef);
  const [pinned, setPinned] = useState(false);
  const [styleOpen, setStyleOpen] = useState(false);

  useEffect(() => {
    if (!interactive) return;
    const collapse = () => {
      setPinned(false);
      setStyleOpen(false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') collapse();
    };
    window.addEventListener('blur', collapse);
    window.addEventListener('keydown', onKeyDown);
    return () => {
      window.removeEventListener('blur', collapse);
      window.removeEventListener('keydown', onKeyDown);
    };
  }, [interactive]);

  const controlsVisible = hover.hovered || (interactive && (pinned || styleOpen));
  const interactionState = visibleSurfaceInteractionState(settings.interaction, controlsVisible);
  const line = current ?? projection?.value.currentLine ?? null;

  const handleSurfaceClick = (event: { target: EventTarget | null }) => {
    if (!interactive) return;
    const target = event.target as HTMLElement | null;
    if (target?.closest('.lyrics-surface__controls, .lyrics-surface__style-bar, button, .yaqmc-drag')) {
      return;
    }
    if (pinned && styleOpen) {
      setPinned(false);
      setStyleOpen(false);
    } else {
      setPinned(true);
      setStyleOpen(true);
    }
  };

  return (
    <section
      ref={rootRef}
      className={
        interactive
          ? 'lyrics-surface lyrics-surface--desktop lyrics-surface--interactive'
          : 'lyrics-surface lyrics-surface--desktop'
      }
      data-interaction-state={interactionState}
      data-style-open={(interactive && styleOpen) || undefined}
      data-presentation-background={settings.backgroundOpacity > 0 || undefined}
      onPointerEnter={hover.onPointerEnter}
      onPointerMove={hover.onPointerMove}
      onPointerLeave={hover.onPointerLeave}
      onClick={handleSurfaceClick}
    >
      {interactive && (
        <SurfaceControls
          kind="desktop"
          projection={projection}
          styleOpen={styleOpen}
          onToggleStyle={() => {
            const nextOpen = !styleOpen;
            setStyleOpen(nextOpen);
            setPinned(nextOpen);
          }}
        />
      )}
      {interactive && styleOpen && <DesktopStyleBar settings={settings} />}
      <div className="lyrics-surface__drag-region" />
      <div className="desktop-lyrics__content">
        {line ? (
          <>
            <SurfaceLine
              line={line}
              wordIndex={wordIndex}
              projection={projection}
              document={document}
              active
            />
            {settings.lineMode === 'double' && next && (
              <SurfaceLine
                line={next}
                wordIndex={-1}
                projection={projection}
                document={document}
                active={false}
              />
            )}
          </>
        ) : (
          <EmptyLyric />
        )}
      </div>
    </section>
  );
}

export function IslandSurface(props: SurfaceProps) {
  const { settings, projection, document, current, next, wordIndex } = props;
  const interactive = settings.interaction === 'interactive';
  const rootRef = useRef<HTMLElement | null>(null);
  const hover = useSurfaceHover(interactive, rootRef);
  const interactionState = visibleSurfaceInteractionState(settings.interaction, hover.hovered);
  const track = projection?.value.currentTrack;
  const artworkSource = useSafeArtworkSource(
    track ? resolveArtworkSource(track.artwork, 'small') : null,
    { pendingRemote: 'hide' },
  );
  const duration = projection?.value.playbackDurationMs ?? track?.durationMs ?? 0;
  const line = current ?? projection?.value.currentLine ?? null;
  const translation = usePreferencesStore((state) => state.lyrics.translation);
  const romanization = usePreferencesStore((state) => state.lyrics.romanization);
  const secondaryLines = line
    ? Number(shouldShowLyricSecondary(translation, line.translation, line.text, 'translation')) +
      Number(shouldShowLyricSecondary(romanization, line.romanization, line.text, 'romanization'))
    : 0;
  const idleHeight = Math.max(
    64,
    Math.ceil(
      settings.fontSize * 1.37 + secondaryLines * (settings.secondaryFontSize * 1.25 + 1) + 18,
    ),
  );
  const progressRef = useRef<HTMLSpanElement>(null);

  useEffect(() => {
    const node = progressRef.current;
    if (!node) return;
    let timer: number | null = null;
    const apply = () => {
      const position = projection ? estimatedSurfacePosition(projection) : 0;
      const progress = duration > 0 ? Math.min(1, position / duration) : 0;
      freezePercentageClock(node, '--island-progress', progress);
    };
    const arm = () => {
      if (timer !== null) {
        window.clearInterval(timer);
        timer = null;
      }
      apply();
      if (!projection?.value.isPlaying || !surfaceVisualActive()) return;
      timer = window.setInterval(apply, 250);
    };
    arm();
    const stopVisual = subscribeSurfaceVisualActive(arm);
    return () => {
      stopVisual();
      if (timer !== null) window.clearInterval(timer);
    };
  }, [duration, projection]);

  return (
    <section
      ref={rootRef}
      className={
        interactive
          ? 'lyrics-surface lyrics-surface--island lyrics-surface--interactive'
          : 'lyrics-surface lyrics-surface--island'
      }
      data-interaction-state={interactionState}
      onPointerEnter={hover.onPointerEnter}
      onPointerMove={hover.onPointerMove}
      onPointerLeave={hover.onPointerLeave}
    >
      <div
        className="island-card"
        style={{ '--island-idle-height': `${idleHeight}px` } as CSSProperties}
      >
        <span className="island-card__artwork" aria-hidden="true">
          {artworkSource && (
            <img src={artworkSource} alt="" draggable={false} referrerPolicy="no-referrer" />
          )}
        </span>
        <span
          className="island-card__state"
          data-playing={projection?.value.isPlaying || undefined}
        />
        <div className="island-card__copy">
          {line ? (
            <SurfaceLine
              line={line}
              wordIndex={wordIndex}
              projection={projection}
              document={document}
              active
            />
          ) : (
            <EmptyLyric />
          )}
          <div className="island-card__expanded">
            {track && (
              <p>
                <strong>{track.title}</strong>
                <span>{joinArtistNames(track.artists)}</span>
              </p>
            )}
            {settings.lineMode === 'double' && next && (
              <SurfaceLine
                line={next}
                wordIndex={-1}
                projection={projection}
                document={document}
                active={false}
              />
            )}
          </div>
        </div>
        {interactive && <SurfaceControls kind="island" projection={projection} />}
        <span ref={progressRef} className="island-card__progress" />
      </div>
    </section>
  );
}

export function LyricsSurfaceApp({ kind }: { kind: SurfaceKind }) {
  usePlatformDiagnosticsRuntime();
  usePreferencesRuntime(false);
  useEffect(() => subscribeSurfaceVisualActive(() => undefined), []);
  useEffect(() => {
    document.documentElement.dataset.surfaceCommits = String(
      Number(document.documentElement.dataset.surfaceCommits ?? '0') + 1,
    );
  });
  const settings = usePreferencesStore((state) => state.surfaces[kind]);
  const runtime = useLyricsSurfaceRuntime();
  const projected = useProjectedLyrics(runtime.projection, runtime.document);
  const style = {
    '--surface-lyric-primary': settings.primaryColor,
    '--surface-lyric-secondary': settings.secondaryColor,
    '--surface-window-opacity': String(settings.backgroundOpacity / 100),
    '--surface-font-size': `${settings.fontSize}px`,
    '--surface-secondary-font-size': `${settings.secondaryFontSize}px`,
    '--surface-font-family': fontFamily(settings),
    '--surface-text-align': settings.alignment,
  } as SurfaceStyle;
  const props: SurfaceProps = {
    kind,
    settings,
    projection: runtime.projection,
    document: runtime.document,
    current: projected.current,
    next: projected.next,
    wordIndex: projected.wordIndex,
  };
  return (
    <main className="lyrics-surface-root" data-kind={kind} style={style}>
      {SurfacePlaybackDiagnostics && (
        <Suspense fallback={null}>
          <SurfacePlaybackDiagnostics />
        </Suspense>
      )}
      {kind === 'desktop' ? (
        <DesktopSurface key={settings.interaction} {...props} />
      ) : (
        <IslandSurface key={settings.interaction} {...props} />
      )}
    </main>
  );
}
