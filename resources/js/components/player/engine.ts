import Hls from 'hls.js';
import mpegts from 'mpegts.js';

import { __ } from '@/lib/i18n';

/** What the player learned about the stream, for its details panel. */
export type StreamDetails = {
    engine: string;
    resolution?: string;
    videoCodec?: string;
    audioCodec?: string;
    audioChannels?: string;
    bitrate?: number;
    framerate?: number;
};

type Callbacks = {
    onReady: () => void;
    onError: (message: string) => void;
    onDetails: (details: Partial<StreamDetails>) => void;
};

/** A stream attached to a video element; `destroy()` lets it go. */
export type Attached = { destroy: () => void };

/**
 * Attaches a stream to a video element (`stream-viewer.js`'s `initPlayer()`): HLS through
 * hls.js (or Safari's own), MPEG-TS through mpegts.js (converting AC-3 audio to AAC when the
 * browser can't play it), a recorded MKV through Mediabunny (as the M3U TV web build plays it),
 * anything else natively. The format the server gave is authoritative; the URL is only sniffed
 * when there's none.
 */
export function attachStream(video: HTMLVideoElement, url: string, format: string, live: boolean, callbacks: Callbacks): Attached {
    // The server hands out site-relative URLs (`/live/...`), which a worker (mpegts.js's demuxer)
    // can't resolve, having no page to resolve them against
    url = new URL(url, window.location.href).href;
    const effective = format || (url.includes('.m3u8') ? 'm3u8' : '');
    if (effective === 'hls' || effective === 'm3u8') {
        return attachHls(video, url, live, callbacks);
    }
    if (effective === 'ts' || effective === 'mpegts') {
        return attachMpegTs(video, url, live, callbacks);
    }
    if (!live && (effective === 'mkv' || (!format && /\.mkv(?:\?|$)/i.test(url)))) {
        return attachMkv(video, url, callbacks);
    }
    return attachNative(video, url, callbacks);
}

const CODEC_NAMES: Record<string, string> = {
    avc: 'H.264',
    hevc: 'HEVC',
    vp8: 'VP8',
    vp9: 'VP9',
    av1: 'AV1',
    aac: 'AAC',
    opus: 'Opus',
    flac: 'FLAC',
    mp3: 'MP3',
    vorbis: 'Vorbis',
    ac3: 'AC-3',
    eac3: 'E-AC-3',
    dts: 'DTS',
    truehd: 'TrueHD',
};

const codecName = (codec: string | null) => (codec ? (CODEC_NAMES[codec] ?? codec.toUpperCase()) : undefined);

/**
 * An MKV's packets copied into fragmented MP4 in the browser (`mediabunny/mkv.ts`), so it plays
 * and seeks like any file without a transcode. Mediabunny loads with the first MKV.
 */
function attachMkv(video: HTMLVideoElement, url: string, callbacks: Callbacks): Attached {
    callbacks.onDetails({ engine: 'MKV (Mediabunny)' });
    let destroyed = false;
    let playback: { destroy: () => void } | null = null;
    void import('@/components/player/mediabunny/mkv').then(
        async ({ openMkv }) => {
            if (destroyed) return;
            const opened = await openMkv(video, url, 0, (message) => callbacks.onError(message));
            if ('error' in opened) {
                if (destroyed) return;
                const detail = opened.error.message;
                callbacks.onError(
                    opened.error.code === 'unsupported_audio'
                        ? __("This video's audio (:codec) can't play in this browser.", { codec: codecName(detail) ?? detail })
                        : opened.error.code === 'unsupported_video'
                          ? __("This video's format (:codec) can't play in this browser.", { codec: codecName(detail) ?? detail })
                          : opened.error.code === 'no_video'
                            ? __('This MKV file has no video track.')
                            : opened.error.code === 'unreadable'
                              ? __("The server didn't return a playable video file. The provider may be down, or this title's link may be broken.")
                              : detail,
                );
                return;
            }
            if (destroyed) {
                opened.destroy();
                return;
            }
            playback = opened;
            const audio = codecName(opened.audioCodec);
            callbacks.onDetails({
                videoCodec: codecName(opened.videoCodec),
                audioCodec: audio && opened.audioConverted ? __(':codec to AAC', { codec: audio }) : audio,
            });
            callbacks.onReady();
        },
        (error: unknown) => callbacks.onError(error instanceof Error ? error.message : String(error)),
    );
    return {
        destroy: () => {
            destroyed = true;
            playback?.destroy();
        },
    };
}

function attachNative(video: HTMLVideoElement, url: string, callbacks: Callbacks): Attached {
    callbacks.onDetails({ engine: 'Native' });
    video.src = url;
    return {
        destroy: () => {
            video.pause();
            video.removeAttribute('src');
            video.load();
        },
    };
}

function attachHls(video: HTMLVideoElement, url: string, live: boolean, callbacks: Callbacks): Attached {
    if (!Hls.isSupported()) {
        if (video.canPlayType('application/vnd.apple.mpegurl')) {
            callbacks.onDetails({ engine: 'HLS (Native)' });
            video.src = url;
            return attachNativeCleanup(video);
        }
        callbacks.onError('HLS is not supported in this browser');
        return { destroy: () => {} };
    }
    callbacks.onDetails({ engine: 'HLS' });
    const hls = new Hls({
        enableWorker: true,
        lowLatencyMode: live,
        backBufferLength: live ? 90 : 30,
        maxBufferLength: live ? 30 : 60,
        maxMaxBufferLength: live ? 600 : 120,
        maxBufferSize: 60 * 1000 * 1000,
        maxBufferHole: 0.5,
        liveSyncDurationCount: live ? 3 : undefined,
        liveMaxLatencyDurationCount: live ? 6 : undefined,
        liveDurationInfinity: live,
        manifestLoadingTimeOut: live ? 10000 : 15000,
        manifestLoadingMaxRetry: live ? 3 : 4,
        manifestLoadingRetryDelay: live ? 1000 : 1500,
        levelLoadingTimeOut: live ? 10000 : 15000,
        levelLoadingMaxRetry: 4,
        levelLoadingRetryDelay: live ? 1000 : 1500,
        fragLoadingTimeOut: live ? 20000 : 30000,
        fragLoadingMaxRetry: 6,
        fragLoadingRetryDelay: live ? 1000 : 1500,
    });
    let fallback: Attached | null = null;
    let fragmentErrors = 0;
    const toNative = () => {
        hls.destroy();
        fallback = attachNative(video, url, callbacks);
    };
    hls.loadSource(url);
    hls.attachMedia(video);
    hls.on(Hls.Events.MANIFEST_PARSED, () => {
        const level = hls.levels[hls.currentLevel] ?? hls.levels[0];
        if (level) {
            callbacks.onDetails({
                resolution: level.width && level.height ? `${level.width}x${level.height}` : undefined,
                bitrate: level.bitrate,
                framerate: level.frameRate,
                videoCodec: level.videoCodec?.split('.')[0],
                audioCodec: level.audioCodec?.split('.')[0],
            });
        }
        callbacks.onReady();
    });
    hls.on(Hls.Events.FRAG_LOADED, () => {
        fragmentErrors = 0;
    });
    hls.on(Hls.Events.LEVEL_SWITCHED, (_, data) => {
        const level = hls.levels[data.level];
        if (level) {
            callbacks.onDetails({ resolution: `${level.width}x${level.height}`, bitrate: level.bitrate, framerate: level.frameRate });
        }
    });
    hls.on(Hls.Events.ERROR, (_, data) => {
        const code = data.response?.code;
        const fragmentError = data.details?.includes('FRAG_LOAD_ERROR');
        // Segments the browser may not fetch through hls.js play natively instead
        if ((code === 401 || code === 403) && fragmentError) {
            toNative();
            return;
        }
        if (data.fatal) {
            if (data.type === Hls.ErrorTypes.NETWORK_ERROR) {
                hls.startLoad();
            } else if (data.type === Hls.ErrorTypes.MEDIA_ERROR) {
                hls.recoverMediaError();
            } else {
                toNative();
            }
        } else if (fragmentError && ++fragmentErrors >= 3) {
            toNative();
        }
    });
    return {
        destroy: () => {
            if (fallback) {
                fallback.destroy();
            } else {
                // hls.js tears its MediaSource down itself; a load() here would race it
                hls.destroy();
                video.removeAttribute('src');
            }
        },
    };
}

type CustomLoader = NonNullable<NonNullable<Parameters<typeof mpegts.createPlayer>[1]>['customLoader']>;

// DOMException's legacy code for NotSupportedError
const NOT_SUPPORTED_ERROR_CODE = 9;

/**
 * MPEG-TS through mpegts.js. When the browser turns a track's codec down (AC-3 audio, usually),
 * it starts again through the loader that converts the audio to AAC (`mediabunny/live-audio.ts`).
 */
function attachMpegTs(video: HTMLVideoElement, url: string, live: boolean, callbacks: Callbacks): Attached {
    if (!mpegts.getFeatureList().mseLivePlayback) {
        return attachNative(video, url, callbacks);
    }
    let current: Attached = { destroy: () => {} };
    let destroyed = false;
    const start = (customLoader?: CustomLoader) => {
        current = startMpegTs(video, url, live, callbacks, customLoader, () => {
            // mpegts.js is still inside the error event it reported this from
            setTimeout(() => {
                if (destroyed) return;
                current.destroy();
                void import('@/components/player/mediabunny/live-audio').then(
                    ({ LiveAudioLoader }) => {
                        if (!destroyed) start(LiveAudioLoader as unknown as CustomLoader);
                    },
                    (error: unknown) => callbacks.onError(error instanceof Error ? error.message : String(error)),
                );
            });
        });
    };
    start();
    return {
        destroy: () => {
            destroyed = true;
            current.destroy();
        },
    };
}

function startMpegTs(
    video: HTMLVideoElement,
    url: string,
    live: boolean,
    callbacks: Callbacks,
    customLoader: CustomLoader | undefined,
    convertAudio: () => void,
): Attached {
    callbacks.onDetails({ engine: customLoader ? __('MPEG-TS (AC-3 to AAC)') : 'MPEG-TS' });
    const player = mpegts.createPlayer(
        { type: 'mpegts', url, isLive: live, cors: true },
        {
            // The converting loader runs on the page, so the demuxer does too
            enableWorker: !customLoader,
            lazyLoad: customLoader ? false : undefined,
            customLoader,
            enableStashBuffer: live,
            // Latency chasing seeks while mpegts.js still has SourceBuffer work queued, which
            // throws; a floating player doesn't need sub-second latency
            liveBufferLatencyChasing: false,
            liveSync: false,
            autoCleanupSourceBuffer: true,
            autoCleanupMaxBackwardDuration: live ? 30 : 60,
            autoCleanupMinBackwardDuration: live ? 15 : 30,
            reuseRedirectedURL: true,
        },
    );
    player.attachMediaElement(video);
    player.load();
    player.on(mpegts.Events.MEDIA_INFO, (info: Record<string, unknown>) => {
        callbacks.onDetails({
            resolution: info.width && info.height ? `${info.width}x${info.height}` : undefined,
            videoCodec: typeof info.videoCodec === 'string' ? info.videoCodec : undefined,
            audioCodec: typeof info.audioCodec === 'string' ? info.audioCodec : undefined,
            audioChannels:
                typeof info.audioChannelCount === 'number' ? (info.audioChannelCount === 2 ? '2.0' : String(info.audioChannelCount)) : undefined,
            framerate: typeof info.fps === 'number' ? info.fps : undefined,
        });
        callbacks.onReady();
    });
    player.on(mpegts.Events.ERROR, (_type: string, details: string, info?: { code?: number }) => {
        // The browser turned a track's codec down. That doesn't say which (Firefox leaves it
        // out), but AC-3 audio is the usual reason
        if (details === 'MediaMSEError' && info?.code === NOT_SUPPORTED_ERROR_CODE) {
            if (!customLoader) {
                convertAudio();
                return;
            }
            callbacks.onError(__("This browser can't play this channel's format."));
            return;
        }
        callbacks.onError(`MPEG-TS: ${details || 'Unknown error'}`);
    });
    return {
        destroy: () => {
            try {
                player.destroy();
            } catch {
                // Already torn down
            }
            video.removeAttribute('src');
        },
    };
}

function attachNativeCleanup(video: HTMLVideoElement): Attached {
    return {
        destroy: () => {
            video.pause();
            video.removeAttribute('src');
            video.load();
        },
    };
}
