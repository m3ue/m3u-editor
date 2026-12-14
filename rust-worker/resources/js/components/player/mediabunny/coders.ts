/**
 * What the `@mediabunny/*` audio extensions import as `mediabunny` (vite.config.ts points them
 * here): Mediabunny itself, plus a record of the coder classes they register. Mediabunny only
 * runs them behind a whole-file demux and mux, whose read-ahead is far too slow to start for a
 * live stream, so `live-audio.ts` drives the same classes one frame at a time. A port of the
 * M3U TV web build's `mediabunny_coders.mjs`.
 */
import {
    type CustomAudioDecoder,
    type CustomAudioEncoder,
    type CustomVideoDecoder,
    type CustomVideoEncoder,
    registerDecoder as baseRegisterDecoder,
    registerEncoder as baseRegisterEncoder,
} from 'mediabunny';

export * from 'mediabunny';

export const decoders: (typeof CustomAudioDecoder)[] = [];
export const encoders: (typeof CustomAudioEncoder)[] = [];

export function registerDecoder(decoder: typeof CustomVideoDecoder | typeof CustomAudioDecoder) {
    decoders.push(decoder as typeof CustomAudioDecoder);
    baseRegisterDecoder(decoder);
}

export function registerEncoder(encoder: typeof CustomVideoEncoder | typeof CustomAudioEncoder) {
    encoders.push(encoder as typeof CustomAudioEncoder);
    baseRegisterEncoder(encoder);
}
