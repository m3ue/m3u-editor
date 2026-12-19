import { router } from '@inertiajs/react';

import { type Placeholders } from '@/wayfinder/pages';

/**
 * Broken images show Settings > Assets' placeholders (else the bundled defaults), as the old
 * panel's app.js did: one capturing `error` listener for every `<img>` on the page. An image
 * picks its kind with `data-placeholder="poster"` or `"episode"` (the logo otherwise), or
 * `"none"` to be hidden instead (a decorative backdrop or title logo).
 */
let placeholders: Placeholders = {
    logo: '/placeholder.png',
    poster: '/vod-series-poster-placeholder.png',
    episode: '/episode-placeholder.png',
};

export type PlaceholderKind = keyof Placeholders;

/** The placeholder's URL for a kind of image. */
export function placeholderUrl(kind: PlaceholderKind = 'logo'): string {
    return placeholders[kind];
}

function kindOf(image: HTMLImageElement): PlaceholderKind {
    const kind = image.dataset.placeholder;
    if (kind === 'poster' || kind === 'episode') return kind;
    // The old panel's marker for episode stills
    return image.classList.contains('episode-placeholder') ? 'episode' : 'logo';
}

export function installImageFallback() {
    if (typeof document === 'undefined') return;
    // The shared prop, on the first page and every visit after, so a changed setting applies
    router.on('navigate', (event) => {
        const shared = (event.detail.page.props as { placeholders?: Placeholders }).placeholders;
        if (shared) placeholders = shared;
    });
    document.addEventListener(
        'error',
        (event) => {
            const image = event.target;
            if (!(image instanceof HTMLImageElement)) return;
            if (image.dataset.placeholder === 'none') {
                image.style.visibility = 'hidden';
                return;
            }
            const fallback = new URL(placeholderUrl(kindOf(image)), window.location.href).href;
            // A placeholder that fails too stays broken rather than retrying forever
            if (image.src === fallback) return;
            image.srcset = '';
            image.src = fallback;
        },
        true,
    );
}
