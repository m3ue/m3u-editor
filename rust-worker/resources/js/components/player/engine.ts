import Hls from 'hls.js';
import mpegts from 'mpegts.js';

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
 * hls.js (or Safari's own), MPEG-TS through mpegts.js, anything else natively. The format the
 * server gave is authoritative; the URL is only sniffed when there's none.
 */
export function attachStream(video: HTMLVideoElement, url: string, format: string, live: boolean, callbacks: Callbacks): Attached {
    const effective = format || (url.includes('.m3u8') ? 'm3u8' : '');
    if (effective === 'hls' || effective === 'm3u8') {
        return attachHls(video, url, live, callbacks);
    }
    if (effective === 'ts' || effective === 'mpegts') {
        return attachMpegTs(video, url, live, callbacks);
    }
    return attachNative(video, url, callbacks);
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

function attachMpegTs(video: HTMLVideoElement, url: string, live: boolean, callbacks: Callbacks): Attached {
    if (!mpegts.getFeatureList().mseLivePlayback) {
        return attachNative(video, url, callbacks);
    }
    callbacks.onDetails({ engine: 'MPEG-TS' });
    const player = mpegts.createPlayer(
        { type: 'mpegts', url, isLive: live, cors: true },
        {
            enableWorker: true,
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
    player.on(mpegts.Events.ERROR, (_type: string, details: string) => callbacks.onError(`MPEG-TS: ${details || 'Unknown error'}`));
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
