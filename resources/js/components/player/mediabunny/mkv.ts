/**
 * MKV playback without server transcoding, a port of the M3U TV web build's `mkv_player.mjs`.
 *
 * Browsers don't play Matroska, but most MKVs carry codecs they do play (H.264, HEVC, AV1 or VP9
 * video, AAC, Opus or FLAC audio). Mediabunny reads the MKV over HTTP Range requests and this
 * copies its packets, untouched, into fragmented MP4 that a MediaSource SourceBuffer accepts.
 * AC-3, E-AC-3, DTS and TrueHD audio, which most browsers' MSE rejects, is converted to AAC
 * instead: decoded and re-encoded by Mediabunny's FFmpeg-based WebAssembly extensions, each loaded
 * the first time a file needs it. They don't use WebCodecs, so this works on plain-HTTP installs
 * too. The MediaSource gets the file's full duration up front, so the seek bar spans the whole
 * title: a seek outside what's buffered starts a new copy session at the nearest preceding
 * keyframe, and the fragmented MP4 keeps absolute timestamps, so its media lands in place.
 */
import {
    ALL_FORMATS,
    type AudioSample,
    AudioSampleSink,
    AudioSampleSource,
    type EncodedPacket,
    EncodedAudioPacketSource,
    EncodedPacketSink,
    EncodedVideoPacketSource,
    type InputAudioTrack,
    type InputVideoTrack,
    Input,
    Mp4OutputFormat,
    NullTarget,
    Output,
    UnsupportedInputFormatError,
    UrlSource,
} from 'mediabunny';

// The SourceBuffer budget. Chromium caps a video SourceBuffer at roughly 150 MB, so the copy keeps
// about this much buffered: read-ahead and keep-behind windows are sized from the file's measured
// bytes per media second, up to these limits (a 1080p file gets the full minute ahead, a
// high-bitrate 4K remux less).
const BUFFER_BUDGET_BYTES = 90 * 1024 * 1024;
const MAX_READ_AHEAD_SECONDS = 60;
const MIN_READ_AHEAD_SECONDS = 8;
const MAX_KEEP_BEHIND_SECONDS = 30;
const MIN_KEEP_BEHIND_SECONDS = 3;
// Copied media needed before the byte rate is trusted.
const BYTE_RATE_WARMUP_SECONDS = 4;
// A seek this far past what the session has copied lets it catch up rather than restart.
const SEEK_CONTINUE_WINDOW_SECONDS = 15;

// The audio codecs converted to AAC (each with its decoder extension), and the most channels the
// conversion keeps (7.1 folds down to 5.1). FFmpeg decodes TrueHD's and DTS-HD's core channels,
// so Atmos and DTS:X object data isn't kept.
const AUDIO_DECODERS: Record<string, () => Promise<unknown>> = {
    ac3: () => import('@mediabunny/ac3').then((extension) => extension.registerAc3Decoder()),
    eac3: () => import('@mediabunny/ac3').then((extension) => extension.registerAc3Decoder()),
    dts: () => import('@mediabunny/dts').then((extension) => extension.registerDtsDecoder()),
    truehd: () => import('@mediabunny/truehd').then((extension) => extension.registerTrueHdDecoder()),
};
const MAX_CONVERTED_CHANNELS = 6;
const AAC_CODEC_STRING = 'mp4a.40.2';
const CONVERTED_AAC_BITRATE_PER_CHANNEL = 96_000;

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

// Each extension registers once per page.
const extensionLoads = new Map<string, Promise<unknown>>();

function loadExtension(name: string, load: () => Promise<unknown>) {
    let loading = extensionLoads.get(name);
    if (!loading) {
        loading = load().catch((error: unknown) => {
            extensionLoads.delete(name);
            throw error;
        });
        extensionLoads.set(name, loading);
    }
    return loading;
}

/** Loads the codec's decoder and the AAC encoder. */
function loadAudioConversion(codec: string) {
    const decoder = codec === 'eac3' ? 'ac3' : codec;
    return Promise.all([
        loadExtension(decoder, AUDIO_DECODERS[codec]),
        loadExtension('aac-encoder', () => import('@mediabunny/aac-encoder').then((extension) => extension.registerAacEncoder())),
    ]);
}

export type MkvErrorCode = 'unsupported_video' | 'unsupported_audio' | 'no_video' | 'unreadable' | null;

class CodedError extends Error {
    constructor(
        readonly code: MkvErrorCode,
        message: string,
    ) {
        super(message);
    }
}

function mseSupports(kind: 'video' | 'audio', codecString: string | null) {
    return !!codecString && MediaSource.isTypeSupported(`${kind}/mp4; codecs="${codecString}"`);
}

/** The audio half of a copy session: peek the next item's time, or hand it to the output. */
type AudioFeed = {
    source: EncodedAudioPacketSource | AudioSampleSource;
    hasNext: () => boolean;
    nextTimestamp: () => number;
    addNext: () => Promise<void>;
    dispose: () => Promise<void>;
};

type Session = {
    cancelled: boolean;
    finished?: boolean;
    startSeconds: number;
    copiedUntil: number;
    bytes?: number;
    output: Output | null;
    mimeType?: Promise<string>;
};

type Operation = { session: Session } & ({ type: 'append'; data: Uint8Array<ArrayBuffer> } | { type: 'end' });

export type MkvPlayback = {
    duration: number;
    videoCodec: string | null;
    audioCodec: string | null;
    audioConverted: boolean;
    destroy: () => void;
};

class MkvPlayer {
    private destroyed = false;
    private session: Session | null = null;
    private queue: Operation[] = [];
    private queueRunning = false;
    private sourceBuffer: SourceBuffer | null = null;
    // Shrinks after a QuotaExceededError, so the next windows stay smaller
    private budgetBytes = BUFFER_BUDGET_BYTES;
    private bytesPerSecond: number | null = null;
    private restartToken: object | null = null;
    private input: Input | null = null;
    private videoTrack: InputVideoTrack | null = null;
    private audioTrack: InputAudioTrack | null = null;
    private convertAudio = false;
    private duration = 0;
    private mediaSource: MediaSource | null = null;
    private objectUrl: string | null = null;
    private readonly onSeeking = () => this.handleSeeking();

    constructor(
        private readonly video: HTMLVideoElement,
        private readonly url: string,
        private readonly onError: (message: string) => void,
    ) {}

    async open(startSeconds: number): Promise<MkvPlayback> {
        const input = new Input({
            source: new UrlSource(this.url, { requestInit: { credentials: 'same-origin' } }),
            formats: ALL_FORMATS,
        });
        this.input = input;

        let videoTrack: InputVideoTrack | null;
        try {
            videoTrack = await input.getPrimaryVideoTrack();
        } catch (error) {
            if (error instanceof UnsupportedInputFormatError) throw new CodedError('unreadable', error.message);
            throw error;
        }
        if (!videoTrack) throw new CodedError('no_video', 'No video track');
        this.videoTrack = videoTrack;
        const videoCodecString = await videoTrack.getCodecParameterString();
        if (!mseSupports('video', videoCodecString)) {
            throw new CodedError('unsupported_video', videoTrack.codec ?? videoCodecString ?? 'unknown');
        }

        // The primary audio track (else the first) as it is when the browser plays it, or
        // converted to AAC; other tracks only after that, so a playable commentary never silently
        // replaces the main one. With audio tracks but none usable, fail rather than play silent.
        const audioTracks = await input.getAudioTracks();
        const primaryAudio = await input.getPrimaryAudioTrack();
        const ordered = primaryAudio ? [primaryAudio, ...audioTracks.filter((track) => track !== primaryAudio)] : audioTracks;
        for (const track of ordered) {
            if (mseSupports('audio', await track.getCodecParameterString())) {
                this.audioTrack = track;
                break;
            }
            if (track.codec && Object.hasOwn(AUDIO_DECODERS, track.codec) && mseSupports('audio', AAC_CODEC_STRING)) {
                this.audioTrack = track;
                this.convertAudio = true;
                break;
            }
        }
        if (!this.audioTrack && audioTracks.length > 0) {
            const codecs = [...new Set(audioTracks.map((track) => track.codec ?? 'unknown'))];
            throw new CodedError('unsupported_audio', codecs.join(', '));
        }
        if (this.convertAudio && this.audioTrack?.codec) await loadAudioConversion(this.audioTrack.codec);

        this.duration = (await input.getDurationFromMetadata()) ?? (await input.computeDuration());

        const mediaSource = new MediaSource();
        this.mediaSource = mediaSource;
        this.objectUrl = URL.createObjectURL(mediaSource);
        const opened = new Promise((resolve) => mediaSource.addEventListener('sourceopen', resolve, { once: true }));
        this.video.src = this.objectUrl;
        await opened;
        if (this.destroyed) return this.handle();
        mediaSource.duration = this.duration;
        this.video.addEventListener('seeking', this.onSeeking);

        this.startSession(Math.max(0, startSeconds || 0));
        return this.handle();
    }

    private handle(): MkvPlayback {
        return {
            duration: this.duration,
            videoCodec: this.videoTrack?.codec ?? null,
            audioCodec: this.audioTrack?.codec ?? null,
            audioConverted: this.convertAudio,
            destroy: () => this.destroy(),
        };
    }

    // Copy sessions

    private startSession(fromSeconds: number) {
        const session: Session = { cancelled: false, startSeconds: fromSeconds, copiedUntil: fromSeconds, output: null };
        this.session = session;
        this.runSession(session).catch((error: unknown) => {
            if (session.cancelled || this.destroyed) return;
            this.fail(error);
        });
    }

    private async runSession(session: Session) {
        const videoTrack = this.videoTrack!;
        const videoSink = new EncodedPacketSink(videoTrack);
        const keyPacket = (await videoSink.getKeyPacket(session.startSeconds, { verifyKeyPackets: true })) ?? (await videoSink.getFirstKeyPacket());
        if (!keyPacket || session.cancelled) return;
        session.startSeconds = keyPacket.timestamp;
        session.copiedUntil = keyPacket.timestamp;

        const audioFeed = this.audioTrack ? await this.openAudioFeed(keyPacket.timestamp) : null;
        if (session.cancelled) {
            await audioFeed?.dispose();
            return;
        }

        const output = new Output({
            format: new Mp4OutputFormat({
                fastStart: 'fragmented',
                minimumFragmentDuration: 1,
                onFtyp: (data) => this.enqueueAppend(session, data),
                onMoov: (data) => this.enqueueAppend(session, data),
                onMoof: (data) => this.enqueueAppend(session, data),
                onMdat: (data) => this.enqueueAppend(session, data),
            }),
            target: new NullTarget(),
        });
        session.output = output;
        const videoSource = new EncodedVideoPacketSource(videoTrack.codec!);
        output.addVideoTrack(videoSource);
        if (audioFeed) output.addAudioTrack(audioFeed.source);
        // The muxer emits ftyp during start(), so the queue may already wait on the MIME type.
        // getMimeType() settles only once every track has its first packet, so hand the queue
        // the pending promise rather than awaiting it here, before any packet is added
        let resolveMimeType: (type: Promise<string>) => void = () => {};
        session.mimeType = new Promise((resolve) => {
            resolveMimeType = resolve;
        });
        await output.start();
        resolveMimeType(output.getMimeType());

        const videoConfig = await videoTrack.getDecoderConfig();
        const videoPackets = videoSink.packets(keyPacket);
        let nextVideo = await videoPackets.next();
        let videoMeta: { decoderConfig: VideoDecoderConfig } | null = videoConfig ? { decoderConfig: videoConfig } : null;

        // Both tracks interleaved by timestamp, so fragments stay balanced
        try {
            while (!session.cancelled && (!nextVideo.done || audioFeed?.hasNext())) {
                const takeVideo = !audioFeed?.hasNext() || (!nextVideo.done && nextVideo.value.timestamp <= audioFeed.nextTimestamp());
                const timestamp = takeVideo ? (nextVideo.value as EncodedPacket).timestamp : audioFeed!.nextTimestamp();
                await this.waitForRoom(session, timestamp);
                if (session.cancelled) break;
                if (takeVideo) {
                    await videoSource.add(nextVideo.value as EncodedPacket, videoMeta ?? undefined);
                    videoMeta = null;
                    nextVideo = await videoPackets.next();
                } else {
                    await audioFeed!.addNext();
                }
                session.copiedUntil = Math.max(session.copiedUntil, timestamp);
            }
        } finally {
            await audioFeed?.dispose();
        }

        if (session.cancelled) return;
        await output.finalize();
        session.finished = true;
        this.enqueue({ session, type: 'end' });
    }

    /**
     * The audio half of a session from `startSeconds`: the track's own packets when the browser
     * plays its codec, else its decoded samples re-encoded to AAC.
     */
    private async openAudioFeed(startSeconds: number): Promise<AudioFeed> {
        const track = this.audioTrack!;
        if (!this.convertAudio) {
            const sink = new EncodedPacketSink(track);
            const first = (await sink.getPacket(startSeconds)) ?? (await sink.getFirstPacket());
            const source = new EncodedAudioPacketSource(track.codec!);
            const packets = first ? sink.packets(first) : null;
            let next: IteratorResult<EncodedPacket, void> = packets ? await packets.next() : { done: true, value: undefined };
            const config = await track.getDecoderConfig();
            let meta: { decoderConfig: AudioDecoderConfig } | null = config ? { decoderConfig: config } : null;
            return {
                source,
                hasNext: () => !next.done,
                nextTimestamp: () => (next.value as EncodedPacket).timestamp,
                addNext: async () => {
                    await source.add(next.value as EncodedPacket, meta ?? undefined);
                    meta = null;
                    next = await packets!.next();
                },
                dispose: async () => {
                    await packets?.return();
                },
            };
        }

        const channels = await track.getNumberOfChannels();
        const outputChannels = Math.min(channels, MAX_CONVERTED_CHANNELS);
        const source = new AudioSampleSource({
            codec: 'aac',
            bitrate: outputChannels * CONVERTED_AAC_BITRATE_PER_CHANNEL,
            transform: outputChannels < channels ? { numberOfChannels: outputChannels } : undefined,
        });
        const samples = new AudioSampleSink(track).samples(startSeconds);
        let next: IteratorResult<AudioSample, void> = await samples.next();
        return {
            source,
            hasNext: () => !next.done,
            nextTimestamp: () => (next.value as AudioSample).timestamp,
            addNext: async () => {
                const sample = next.value as AudioSample;
                try {
                    await source.add(sample);
                } finally {
                    sample.close();
                }
                next = await samples.next();
            },
            dispose: async () => {
                if (!next.done) next.value.close();
                await samples.return();
            },
        };
    }

    private async waitForRoom(session: Session, timestamp: number) {
        while (!session.cancelled && !this.destroyed && timestamp - this.video.currentTime > this.readAheadSeconds()) {
            await sleep(500);
        }
    }

    private handleSeeking() {
        if (this.destroyed) return;
        const target = this.video.currentTime;
        if (this.isBuffered(target)) return;
        const session = this.session;
        if (
            session &&
            !session.cancelled &&
            !session.finished &&
            target >= session.startSeconds &&
            target <= session.copiedUntil + SEEK_CONTINUE_WINDOW_SECONDS
        ) {
            return;
        }
        void this.restartAt(target);
    }

    private async restartAt(seconds: number) {
        const previous = this.session;
        if (previous) {
            previous.cancelled = true;
            previous.output?.cancel().catch(() => {});
        }
        this.queue = [];
        const restartToken = {};
        this.restartToken = restartToken;
        await this.whenIdle();
        if (this.destroyed || this.restartToken !== restartToken) return;
        const sourceBuffer = this.sourceBuffer;
        if (sourceBuffer) {
            try {
                // Drop any half-parsed fragment from the cancelled session, then the media it
                // buffered: the new session starts with a fresh init segment
                if (this.mediaSource?.readyState === 'open') sourceBuffer.abort();
                if (sourceBuffer.buffered.length > 0) {
                    sourceBuffer.remove(0, Infinity);
                    await this.whenIdle();
                }
            } catch (error) {
                this.fail(error);
                return;
            }
        }
        if (this.destroyed || this.restartToken !== restartToken) return;
        this.startSession(seconds);
    }

    private isBuffered(seconds: number) {
        const ranges = this.video.buffered;
        for (let i = 0; i < ranges.length; i++) {
            if (seconds >= ranges.start(i) && seconds < ranges.end(i) - 0.25) return true;
        }
        return false;
    }

    // The SourceBuffer queue

    private readAheadSeconds() {
        return this.windowSeconds(0.75, MIN_READ_AHEAD_SECONDS, MAX_READ_AHEAD_SECONDS);
    }

    private keepBehindSeconds() {
        return this.windowSeconds(0.25, MIN_KEEP_BEHIND_SECONDS, MAX_KEEP_BEHIND_SECONDS);
    }

    private windowSeconds(shareOfBudget: number, min: number, max: number) {
        if (!this.bytesPerSecond) return max;
        const seconds = (this.budgetBytes * shareOfBudget) / this.bytesPerSecond;
        return Math.min(max, Math.max(min, seconds));
    }

    private recordCopiedBytes(session: Session, byteLength: number) {
        session.bytes = (session.bytes ?? 0) + byteLength;
        const seconds = session.copiedUntil - session.startSeconds;
        if (seconds >= BYTE_RATE_WARMUP_SECONDS) this.bytesPerSecond = session.bytes / seconds;
    }

    private enqueueAppend(session: Session, data: Uint8Array) {
        this.recordCopiedBytes(session, data.byteLength);
        this.enqueue({ session, type: 'append', data: data.slice() });
    }

    private enqueue(operation: Operation) {
        if (operation.session.cancelled || this.destroyed) return;
        this.queue.push(operation);
        void this.drainQueue();
    }

    private async drainQueue() {
        if (this.queueRunning) return;
        this.queueRunning = true;
        try {
            while (this.queue.length > 0 && !this.destroyed) {
                const operation = this.queue.shift()!;
                if (operation.session.cancelled) continue;
                if (operation.type === 'end') {
                    await this.whenIdle();
                    if (this.mediaSource?.readyState === 'open') this.mediaSource.endOfStream();
                    continue;
                }
                await this.ensureSourceBuffer(operation.session);
                if (operation.session.cancelled) continue;
                await this.append(operation.data, operation.session);
                await this.evictBehindPlayhead();
            }
        } catch (error) {
            if (!this.destroyed) this.fail(error);
        } finally {
            this.queueRunning = false;
        }
    }

    private async ensureSourceBuffer(session: Session) {
        if (this.sourceBuffer) return;
        const mimeType = await session.mimeType!;
        this.sourceBuffer = this.mediaSource!.addSourceBuffer(mimeType);
    }

    /**
     * Appends the fragment, riding out a full SourceBuffer: evict what's behind the playhead,
     * shrink the budget so the copy reads less far ahead from now on, and wait for playback to
     * use up buffered media before retrying. Fails only when next to nothing is left ahead to
     * use up, so the fragment can't fit at all.
     */
    private async append(data: Uint8Array<ArrayBuffer>, session: Session) {
        while (true) {
            await this.whenIdle();
            // A seek may have cancelled this fragment's session while it waited; its media would
            // land as an orphaned range away from the new playhead
            if (session.cancelled || this.destroyed) return;
            try {
                this.sourceBuffer!.appendBuffer(data);
                await this.whenIdle();
                return;
            } catch (error) {
                if ((error as Error | null)?.name !== 'QuotaExceededError') throw error;
            }
            this.budgetBytes = Math.max(BUFFER_BUDGET_BYTES / 4, this.budgetBytes * 0.75);
            await this.evictBehindPlayhead(MIN_KEEP_BEHIND_SECONDS);
            if (this.secondsBufferedAhead() < MIN_KEEP_BEHIND_SECONDS) {
                throw new Error('The video bitrate is too high for this browser to buffer.');
            }
            while (!session.cancelled && !this.destroyed && this.secondsBufferedAhead() > this.readAheadSeconds() / 2) {
                await sleep(500);
            }
            if (session.cancelled || this.destroyed) return;
            await this.evictBehindPlayhead(MIN_KEEP_BEHIND_SECONDS);
        }
    }

    private secondsBufferedAhead() {
        const ranges = this.video.buffered;
        const now = this.video.currentTime;
        for (let i = 0; i < ranges.length; i++) {
            if (now >= ranges.start(i) - 0.5 && now < ranges.end(i)) return ranges.end(i) - now;
        }
        return 0;
    }

    /**
     * Frees buffer the playhead no longer needs: everything more than `keepSeconds` behind it,
     * plus every range it isn't in. Scrubbing leaves such ranges behind (the media around each
     * earlier seek target), and trimming only the front would let them pile up until it's full.
     */
    private async evictBehindPlayhead(keepSeconds = this.keepBehindSeconds()) {
        const sourceBuffer = this.sourceBuffer;
        if (!sourceBuffer) return;
        const now = this.video.currentTime;
        const removals: [number, number][] = [];
        const ranges = sourceBuffer.buffered;
        for (let i = 0; i < ranges.length; i++) {
            const start = ranges.start(i);
            const end = ranges.end(i);
            const holdsPlayhead = now >= start - 0.5 && now < end;
            if (!holdsPlayhead) {
                removals.push([start, end]);
            } else if (now - keepSeconds > start + 1) {
                removals.push([start, now - keepSeconds]);
            }
        }
        for (const [start, end] of removals) {
            await this.whenIdle();
            sourceBuffer.remove(start, end);
        }
        await this.whenIdle();
    }

    private whenIdle(): Promise<void> {
        const sourceBuffer = this.sourceBuffer;
        if (!sourceBuffer || !sourceBuffer.updating) return Promise.resolve();
        return new Promise((resolve) => sourceBuffer.addEventListener('updateend', () => resolve(), { once: true }));
    }

    // Lifecycle

    private fail(error: unknown) {
        if (this.destroyed) return;
        this.onError(error instanceof Error ? error.message : String(error));
    }

    destroy() {
        if (this.destroyed) return;
        this.destroyed = true;
        if (this.session) {
            this.session.cancelled = true;
            this.session.output?.cancel().catch(() => {});
        }
        this.queue = [];
        this.video.removeEventListener('seeking', this.onSeeking);
        try {
            this.input?.dispose();
        } catch {
            // Already disposed
        }
        if (this.objectUrl) {
            this.video.removeAttribute('src');
            this.video.load();
            URL.revokeObjectURL(this.objectUrl);
        }
    }
}

/**
 * Plays the MKV at `url` in `video` from `startSeconds`. Resolves to the playback, or to an error
 * whose `code` says why it can't play here (null for anything else); it never rejects.
 */
export async function openMkv(
    video: HTMLVideoElement,
    url: string,
    startSeconds: number,
    onError: (message: string) => void,
): Promise<MkvPlayback | { error: { code: MkvErrorCode; message: string } }> {
    const player = new MkvPlayer(video, url, onError);
    try {
        return await player.open(startSeconds);
    } catch (error) {
        player.destroy();
        return {
            error: {
                code: error instanceof CodedError ? error.code : null,
                message: error instanceof Error ? error.message : String(error),
            },
        };
    }
}
