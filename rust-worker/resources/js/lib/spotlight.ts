/**
 * Moves a `spotlight` card's glow with the cursor: one listener for the whole page, setting the
 * card's `--spotlight-x` and `--spotlight-y` and `data-spotlight` while the mouse is over it.
 */
let current: HTMLElement | null = null;

function leave() {
    current?.removeAttribute('data-spotlight');
    current = null;
}

export function installSpotlight() {
    if (typeof document === 'undefined') return;
    document.addEventListener(
        'pointermove',
        (event) => {
            if (event.pointerType !== 'mouse') return;
            const card = event.target instanceof Element ? event.target.closest<HTMLElement>('.spotlight') : null;
            if (card !== current) leave();
            if (!card) return;
            const bounds = card.getBoundingClientRect();
            card.style.setProperty('--spotlight-x', `${event.clientX - bounds.left}px`);
            card.style.setProperty('--spotlight-y', `${event.clientY - bounds.top}px`);
            card.setAttribute('data-spotlight', '');
            current = card;
        },
        { passive: true },
    );
    document.documentElement.addEventListener('mouseleave', leave);
    window.addEventListener('blur', leave);
}
