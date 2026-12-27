import {
    FastForward,
    Info,
    Maximize,
    Minimize,
    PictureInPicture2,
    Pause,
    Play,
    RotateCcw,
    RotateCw,
    Subtitles,
    TriangleAlert,
    Volume2,
    VolumeX,
} from 'lucide-react';
import { type Attached, attachStream, type Engine, type PlaybackError, type StreamDetails, type Tracks } from '@m3ue/web';
import { useCallback, useEffect, useRef, useState } from 'react';

import { Button } from '@/components/ui/button';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuLabel,
    DropdownMenuRadioGroup,
    DropdownMenuRadioItem,
    DropdownMenuSeparator,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { Slider } from '@/components/ui/slider';
import { Spinner } from '@/components/ui/spinner';
import { fetchJson } from '@/lib/http';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type PlayerItem } from '@/wayfinder/pages';

/** `m:ss`, or `h:mm:ss` past an hour. */
export function formatSeconds(total: number): string {
    if (!Number.isFinite(total) || total <= 0) return '0:00';
    const seconds = Math.floor(total);
    const hours = Math.floor(seconds / 3600);
    const minutes = Math.floor((seconds % 3600) / 60);
    const rest = String(seconds % 60).padStart(2, '0');
    return hours > 0 ? `${hours}:${String(minutes).padStart(2, '0')}:${rest}` : `${minutes}:${rest}`;
}

type Segment = { start: number; end: number };

/** The progress row a save sends (`WatchProgressController::update()`); an AIOStreams title, with no row of the library's, sends its watch details. */
function progressBody(item: PlayerItem, position: number, duration: number | null) {
    return {
        ...item.aiostreams,
        content_type: item.content_type,
        stream_id: item.stream_id,
        playlist_id: item.playlist_id,
        series_id: item.series_id,
        season_number: item.season_number,
        position_seconds: position,
        duration_seconds: duration,
    };
}

/**
 * Remembers where the viewer is (`stream-viewer.js`'s watch progress): a live channel's
 * tune-in once, else the saved position to offer resuming from, and the position every 15
 * seconds while playing, on pause, at the end and when the player goes away.
 */
function useWatchProgress(item: PlayerItem, video: HTMLVideoElement | null) {
    const [resumeAt, setResumeAt] = useState<number | null>(null);
    const lastSaved = useRef(-1);
    const tracked = (!!item.stream_id && !!item.content_type) || !!item.aiostreams;
    const live = item.content_type === 'live';

    const save = useCallback(
        (force = false, position?: number) => {
            if (!tracked || live || !video) return;
            const at = Math.floor(position ?? video.currentTime ?? 0);
            if (!force && Math.abs(at - lastSaved.current) < 5) return;
            lastSaved.current = at;
            const duration = Number.isFinite(video.duration) ? Math.floor(video.duration) : null;
            fetchJson('/player/progress', { method: 'POST', keepalive: true, body: JSON.stringify(progressBody(item, at, duration)) }).catch(
                () => {},
            );
        },
        [item, tracked, live, video],
    );

    useEffect(() => {
        if (!tracked) return;
        if (live) {
            fetchJson('/player/progress', { method: 'POST', body: JSON.stringify(progressBody(item, 0, null)) }).catch(() => {});
            return;
        }
        const query = new URLSearchParams({
            content_type: item.content_type,
            stream_id: String(item.stream_id ?? ''),
            playlist_id: item.playlist_id ? String(item.playlist_id) : '',
        });
        if (item.aiostreams) {
            query.set('aio_item_id', item.aiostreams.aio_item_id);
            query.set('aio_integration_id', String(item.aiostreams.aio_integration_id));
        }
        let active = true;
        let hide: number | undefined;
        fetchJson(`/player/progress?${query}`)
            .then((response) => (response.ok ? response.json() : null))
            .then((saved: { position_seconds: number; completed: boolean } | null) => {
                if (active && saved && saved.position_seconds > 30 && !saved.completed) {
                    setResumeAt(saved.position_seconds);
                    hide = window.setTimeout(() => setResumeAt(null), 8000);
                }
            })
            .catch(() => {});
        return () => {
            active = false;
            window.clearTimeout(hide);
        };
    }, [item, tracked, live]);

    useEffect(() => {
        if (!video || !tracked || live) return;
        let timer: number | undefined;
        const playing = () => {
            window.clearInterval(timer);
            timer = window.setInterval(() => save(), 15000);
        };
        const stopped = () => {
            window.clearInterval(timer);
            save(true);
        };
        video.addEventListener('playing', playing);
        video.addEventListener('pause', stopped);
        video.addEventListener('ended', stopped);
        return () => {
            window.clearInterval(timer);
            video.removeEventListener('playing', playing);
            video.removeEventListener('pause', stopped);
            video.removeEventListener('ended', stopped);
            if (video.currentTime > 0) save(true);
        };
    }, [video, tracked, live, save]);

    const resume = () => {
        if (video && resumeAt) {
            video.currentTime = resumeAt;
            video.play().catch(() => {});
            save(true, resumeAt);
        }
        setResumeAt(null);
    };

    return { resumeAt, resume, dismiss: () => setResumeAt(null) };
}

/** A recording's commercial breaks (its EDL), and the one playing now. */
function useCommercials(edlUrl: string | null, time: number) {
    const [segments, setSegments] = useState<Segment[]>([]);
    useEffect(() => {
        if (!edlUrl) return;
        let active = true;
        fetchJson(edlUrl)
            .then((response) => (response.ok ? response.json() : []))
            .then((body: Segment[]) => active && Array.isArray(body) && setSegments(body))
            .catch(() => {});
        return () => {
            active = false;
        };
    }, [edlUrl]);
    return segments.find((segment) => time >= segment.start && time < segment.end) ?? null;
}

/**
 * The in-app player: the stream in a video element with inset controls (play, skip back and
 * forward, volume, the seek bar and time for a movie, episode or recording, the stream's
 * details, picture-in-picture and full screen) that fade while it plays undisturbed. It offers
 * to resume where the viewer left off, to skip a recording's commercials, and to retry a
 * stream that failed.
 */
export function VideoPlayer({
    item,
    clientId,
    className,
    autoPlay = true,
}: {
    item: PlayerItem;
    clientId: string;
    className?: string;
    autoPlay?: boolean;
}) {
    const container = useRef<HTMLDivElement>(null);
    const [video, setVideo] = useState<HTMLVideoElement | null>(null);
    const [attempt, setAttempt] = useState(0);
    const [loading, setLoading] = useState(true);
    const [error, setError] = useState<string | null>(null);
    const [details, setDetails] = useState<Partial<StreamDetails>>({});
    const [playing, setPlaying] = useState(false);
    const [time, setTime] = useState(0);
    const [duration, setDuration] = useState(0);
    const [volume, setVolume] = useState(0.8);
    const [muted, setMuted] = useState(false);
    const [idle, setIdle] = useState(false);
    const [fullscreen, setFullscreen] = useState(false);
    const [detailsOpen, setDetailsOpen] = useState(false);
    const [tracksOpen, setTracksOpen] = useState(false);
    const [tracks, setTracks] = useState<Tracks | null>(null);
    const attachedRef = useRef<Attached | null>(null);
    const live = item.content_type === 'live';
    const seekable = !live && Number.isFinite(duration) && duration > 0;
    const progress = useWatchProgress(item, video);
    const commercial = useCommercials(item.edl_url, time);

    // Attach the stream, under the player's client id so the proxy can tell players apart
    useEffect(() => {
        if (!video) return;
        setLoading(true);
        setError(null);
        setTracks(null);
        const url = `${item.url}${item.url.includes('?') ? '&' : '?'}client_id=${encodeURIComponent(clientId)}`;
        const attached: Attached = attachStream(
            video,
            { url, format: item.format, live },
            {
                onReady: () => {
                    setLoading(false);
                    // An engine that attaches its source late (an MKV) starts once it's there
                    if (autoPlay && video.paused) video.play().catch(() => {});
                },
                onError: (failure) => {
                    setLoading(false);
                    setError(errorMessage(failure));
                },
                onDetails: (found) =>
                    setDetails((current) => ({
                        ...current,
                        ...Object.fromEntries(Object.entries(found).filter(([, value]) => value !== undefined)),
                    })),
                onTracks: setTracks,
            },
        );
        attachedRef.current = attached;
        if (autoPlay) video.play().catch(() => {});
        return () => {
            attachedRef.current = null;
            attached.destroy();
        };
    }, [video, item.url, item.format, live, clientId, attempt, autoPlay]);

    // Follow the video element's own state
    useEffect(() => {
        if (!video) return;
        video.volume = volume;
        const events: Record<string, () => void> = {
            playing: () => {
                setPlaying(true);
                setLoading(false);
                if (video.videoWidth)
                    setDetails((current) => ({ ...current, resolution: current.resolution ?? `${video.videoWidth}x${video.videoHeight}` }));
            },
            pause: () => setPlaying(false),
            waiting: () => setLoading(true),
            canplay: () => setLoading(false),
            timeupdate: () => setTime(video.currentTime),
            durationchange: () => setDuration(video.duration),
            volumechange: () => {
                setVolume(video.volume);
                setMuted(video.muted);
            },
            error: () => {
                const failure = video.error;
                if (!failure || failure.code === failure.MEDIA_ERR_ABORTED) return;
                setLoading(false);
                setError(
                    failure.code === failure.MEDIA_ERR_NETWORK
                        ? __('Network error')
                        : failure.code === failure.MEDIA_ERR_DECODE
                          ? __('Decode error')
                          : failure.code === failure.MEDIA_ERR_SRC_NOT_SUPPORTED
                            ? // Browsers also report a source that failed to load (a 503) this way
                              __("This stream couldn't be loaded. The source may be unavailable, or this browser may not support its format.")
                            : __('Playback failed'),
                );
            },
        };
        Object.entries(events).forEach(([name, handler]) => video.addEventListener(name, handler));
        return () => Object.entries(events).forEach(([name, handler]) => video.removeEventListener(name, handler));
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [video]);

    useEffect(() => {
        const change = () => setFullscreen(document.fullscreenElement === container.current);
        document.addEventListener('fullscreenchange', change);
        return () => document.removeEventListener('fullscreenchange', change);
    }, []);

    // The controls fade after a moment without the pointer, while it plays
    const idleTimer = useRef<number | undefined>(undefined);
    const wake = () => {
        setIdle(false);
        window.clearTimeout(idleTimer.current);
        idleTimer.current = window.setTimeout(() => setIdle(true), 2500);
    };
    useEffect(() => () => window.clearTimeout(idleTimer.current), []);

    const toggle = () => {
        if (!video) return;
        if (video.paused) video.play().catch(() => {});
        else video.pause();
    };
    const skip = (seconds: number) => {
        if (video && seekable) video.currentTime = Math.min(Math.max(0, video.currentTime + seconds), duration);
    };
    const togglePip = () => {
        if (!video) return;
        if (document.pictureInPictureElement === video) document.exitPictureInPicture().catch(() => {});
        else video.requestPictureInPicture?.().catch(() => {});
    };
    const toggleFullscreen = () => {
        if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
        else container.current?.requestFullscreen().catch(() => {});
    };

    const hidden = idle && playing && !error;

    // The stream details and tracks close with the controls they open from
    useEffect(() => {
        if (hidden || error) {
            setDetailsOpen(false);
            setTracksOpen(false);
        }
    }, [hidden, error]);

    // Offered when there's a choice: a second audio track, or any subtitles
    const pickable = !!tracks && (tracks.audio.length > 1 || tracks.subtitles.length > 0);

    return (
        <div
            ref={container}
            onMouseMove={wake}
            onMouseLeave={() => playing && setIdle(true)}
            className={cn('group/video-player relative isolate overflow-hidden bg-black', hidden && 'cursor-none', className)}
        >
            {/* Subtitles move up over the controls while they show (Chromium and Safari let the cue box move) */}
            <video
                ref={setVideo}
                playsInline
                onClick={toggle}
                onDoubleClick={toggleFullscreen}
                className={cn(
                    'size-full object-contain [&::-webkit-media-text-track-container]:transition-transform [&::-webkit-media-text-track-container]:duration-300',
                    !hidden && '[&::-webkit-media-text-track-container]:[transform:translateY(-4.5rem)]',
                )}
            />

            {loading && !error && (
                <div className="pointer-events-none absolute inset-0 flex items-center justify-center">
                    <Spinner className="size-8 text-white" />
                </div>
            )}

            {error && (
                <div className="absolute inset-0 flex flex-col items-center justify-center-safe gap-3 overflow-y-auto bg-black/80 p-4 text-center text-sm text-white">
                    <TriangleAlert className="size-6 text-amber-400" />
                    <p className="max-w-xs">{error}</p>
                    <Button size="sm" variant="secondary" onClick={() => setAttempt((count) => count + 1)}>
                        <RotateCcw />
                        {__('Retry')}
                    </Button>
                </div>
            )}

            {progress.resumeAt !== null && (
                <div className="absolute inset-x-2 top-2 flex items-center gap-2 rounded-lg border bg-background/90 p-2 text-xs shadow-lg backdrop-blur">
                    <span className="flex-1 truncate">{__('Resume from :time', { time: formatSeconds(progress.resumeAt) })}</span>
                    <Button size="xs" onClick={progress.resume}>
                        {__('Resume')}
                    </Button>
                    <Button size="xs" variant="ghost" onClick={progress.dismiss}>
                        {__('Start over')}
                    </Button>
                </div>
            )}

            {commercial && !error && (
                <Button
                    size="sm"
                    variant="secondary"
                    className="absolute right-3 bottom-20 shadow-lg"
                    onClick={() => {
                        if (video) {
                            video.currentTime = commercial.end;
                            video.play().catch(() => {});
                        }
                    }}
                >
                    <FastForward />
                    {__('Skip commercial')}
                </Button>
            )}

            <div
                className={cn(
                    'absolute inset-x-2 bottom-2 flex flex-col gap-1.5 rounded-lg border bg-background/85 px-2 py-1.5 shadow-lg backdrop-blur transition-all duration-300',
                    hidden && 'pointer-events-none translate-y-2 opacity-0',
                    // In a small player they'd cover the Retry button
                    error && 'invisible',
                )}
            >
                {seekable && (
                    <Slider
                        aria-label={__('Seek')}
                        value={[time]}
                        max={duration}
                        step={1}
                        onValueChange={([value]) => video && (video.currentTime = value)}
                        className="px-1"
                    />
                )}
                <div className="flex items-center gap-0.5">
                    {seekable && (
                        <Button size="icon-sm" variant="ghost" aria-label={__('Back 10 seconds')} onClick={() => skip(-10)}>
                            <RotateCcw />
                        </Button>
                    )}
                    <Button size="icon-sm" variant="ghost" aria-label={playing ? __('Pause') : __('Play')} onClick={toggle}>
                        {playing ? <Pause /> : <Play />}
                    </Button>
                    {seekable && (
                        <Button size="icon-sm" variant="ghost" aria-label={__('Forward 10 seconds')} onClick={() => skip(10)}>
                            <RotateCw />
                        </Button>
                    )}
                    <div className="group/volume flex items-center">
                        <Button
                            size="icon-sm"
                            variant="ghost"
                            aria-label={muted ? __('Unmute') : __('Mute')}
                            onClick={() => video && (video.muted = !video.muted)}
                        >
                            {muted || volume === 0 ? <VolumeX /> : <Volume2 />}
                        </Button>
                        <Slider
                            aria-label={__('Volume')}
                            value={[muted ? 0 : volume]}
                            max={1}
                            step={0.05}
                            onValueChange={([value]) => {
                                if (!video) return;
                                video.volume = value;
                                video.muted = value === 0;
                            }}
                            className="w-0 opacity-0 transition-all group-hover/volume:mx-1.5 group-hover/volume:w-16 group-hover/volume:opacity-100"
                        />
                    </div>
                    <span className="ml-1 truncate font-mono text-xs text-muted-foreground tabular-nums">
                        {live ? (
                            <span className="inline-flex items-center gap-1.5 font-sans font-medium text-red-500">
                                <span className="size-1.5 rounded-full bg-red-500" />
                                {__('Live')}
                            </span>
                        ) : (
                            `${formatSeconds(time)}${seekable ? ` / ${formatSeconds(duration)}` : ''}`
                        )}
                    </span>
                    <div className="ml-auto flex items-center gap-0.5">
                        {pickable && (
                            <DropdownMenu open={tracksOpen} onOpenChange={setTracksOpen}>
                                <DropdownMenuTrigger asChild>
                                    <Button size="icon-sm" variant="ghost" aria-label={__('Audio and subtitles')}>
                                        <Subtitles />
                                    </Button>
                                </DropdownMenuTrigger>
                                {/* In full screen only the player is drawn, so the menu opens inside it */}
                                <DropdownMenuContent align="end" container={fullscreen ? container.current : undefined} className="max-h-72 w-64">
                                    {tracks.audio.length > 1 && (
                                        <>
                                            <DropdownMenuLabel>{__('Audio')}</DropdownMenuLabel>
                                            <DropdownMenuRadioGroup
                                                value={tracks.audioId ?? ''}
                                                onValueChange={(id) => attachedRef.current?.setAudioTrack(id)}
                                            >
                                                {tracks.audio.map((track) => (
                                                    <DropdownMenuRadioItem key={track.id} value={track.id} title={track.label}>
                                                        <span className="truncate">{track.label}</span>
                                                    </DropdownMenuRadioItem>
                                                ))}
                                            </DropdownMenuRadioGroup>
                                        </>
                                    )}
                                    {tracks.audio.length > 1 && tracks.subtitles.length > 0 && <DropdownMenuSeparator />}
                                    {tracks.subtitles.length > 0 && (
                                        <>
                                            <DropdownMenuLabel>{__('Subtitles')}</DropdownMenuLabel>
                                            <DropdownMenuRadioGroup
                                                value={tracks.subtitleId ?? ''}
                                                onValueChange={(id) => attachedRef.current?.setSubtitleTrack(id || null)}
                                            >
                                                <DropdownMenuRadioItem value="">{__('Off')}</DropdownMenuRadioItem>
                                                {tracks.subtitles.map((track) => (
                                                    <DropdownMenuRadioItem key={track.id} value={track.id} title={track.label}>
                                                        <span className="truncate">{track.label}</span>
                                                    </DropdownMenuRadioItem>
                                                ))}
                                            </DropdownMenuRadioGroup>
                                        </>
                                    )}
                                </DropdownMenuContent>
                            </DropdownMenu>
                        )}
                        <Popover open={detailsOpen} onOpenChange={setDetailsOpen}>
                            <PopoverTrigger asChild>
                                <Button size="icon-sm" variant="ghost" aria-label={__('Stream details')}>
                                    <Info />
                                </Button>
                            </PopoverTrigger>
                            {/* In full screen only the player is drawn, so the details open inside it */}
                            <PopoverContent align="end" container={fullscreen ? container.current : undefined} className="w-60 p-3 text-xs">
                                <StreamDetailsList details={details} format={item.format} />
                            </PopoverContent>
                        </Popover>
                        {document.pictureInPictureEnabled && (
                            <Button size="icon-sm" variant="ghost" aria-label={__('Picture-in-Picture')} onClick={togglePip}>
                                <PictureInPicture2 />
                            </Button>
                        )}
                        <Button
                            size="icon-sm"
                            variant="ghost"
                            aria-label={fullscreen ? __('Exit full screen') : __('Full screen')}
                            onClick={toggleFullscreen}
                        >
                            {fullscreen ? <Minimize /> : <Maximize />}
                        </Button>
                    </div>
                </div>
            </div>
        </div>
    );
}

/** Why the stream can't play, in the user's language where the engine's code says why. */
function errorMessage(error: PlaybackError): string {
    switch (error.code) {
        case 'unsupported_audio':
            return __("This video's audio (:codec) can't play in this browser.", { codec: error.detail ?? '' });
        case 'unsupported_video':
            return __("This video's format (:codec) can't play in this browser.", { codec: error.detail ?? '' });
        case 'no_video':
            return __('This MKV file has no video track.');
        case 'unreadable':
            return __("The server didn't return a playable video file. The provider may be down, or this title's link may be broken.");
        case 'unsupported_format':
            return __("This browser can't play this channel's format.");
        default:
            return error.message;
    }
}

const ENGINE_NAMES: Record<Engine, string> = {
    hls: 'HLS',
    'hls-native': 'HLS (Native)',
    mpegts: 'MPEG-TS',
    mkv: 'MKV (Mediabunny)',
    native: 'Native',
};

/** What the player knows about the stream. */
function StreamDetailsList({ details, format }: { details: Partial<StreamDetails>; format: string }) {
    const engine = !details.engine
        ? undefined
        : details.engine === 'mpegts' && details.audioConverted
          ? __('MPEG-TS (AC-3 to AAC)')
          : ENGINE_NAMES[details.engine];
    // An MKV's audio is converted from the codec it names
    const audioCodec =
        details.engine === 'mkv' && details.audioConverted && details.audioCodec
            ? __(':codec to AAC', { codec: details.audioCodec })
            : details.audioCodec;
    const rows: [string, string | undefined][] = [
        [__('Format'), [engine, format.toUpperCase()].filter(Boolean).join(' / ')],
        [__('Resolution'), details.resolution],
        [__('Video codec'), details.videoCodec],
        [__('Audio codec'), audioCodec],
        [__('Audio channels'), details.audioChannels],
        [__('Bitrate'), details.bitrate ? `${Math.round(details.bitrate / 1000).toLocaleString()} kbps` : undefined],
        [__('Frame rate'), details.framerate ? `${Math.round(details.framerate * 100) / 100} fps` : undefined],
    ];
    return (
        <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1">
            {rows
                .filter(([, value]) => value)
                .map(([label, value]) => (
                    <div key={label} className="contents">
                        <dt className="text-muted-foreground">{label}</dt>
                        <dd className="truncate text-right font-mono">{value}</dd>
                    </div>
                ))}
        </dl>
    );
}
