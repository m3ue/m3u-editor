import { type CSSProperties, useEffect, useId, useRef, useState } from 'react';

import { cn } from '@/lib/utils';

type Point = [number, number];

/** The blocks' faces, from the theme's `--artwork-*` colors: pale lilac grays in light mode, cool dark grays in dark. */
const FACES = { top: 'var(--artwork-top)', left: 'var(--artwork-left)', right: 'var(--artwork-right)', edge: 'var(--artwork-edge)' } as const;

/** The isometric grid: how many blocks each way, and a block's footprint on screen. */
const GRID = { columns: 11, rows: 11, width: 36, height: 18 } as const;

/** How long the signal takes to reach one block further from the back corner. */
const SPREAD_MS = 70;

/** How long a block takes to lift (its `duration-500`). */
const LIFT_MS = 500;

/** The idle pulse: a ripple every so often while nobody hovers, the first a little after it shows. */
const PULSE = { firstMs: 4000, everyMs: 9000, afterHoverMs: 5000 } as const;

const ORIGIN_X = GRID.rows * (GRID.width / 2);
const TALLEST = 52;
const VIEW_WIDTH = (GRID.columns + GRID.rows) * (GRID.width / 2);
const VIEW_HEIGHT = (GRID.columns + GRID.rows) * (GRID.height / 2) + TALLEST;

/** A rolling landscape: gentle hills, so the field reads as terrain rather than noise. */
function heightAt(column: number, row: number) {
    const hills = Math.sin(column / 1.8) * Math.cos(row / 2.3) + Math.sin((column + row) / 3.1);
    return Math.round(6 + (hills + 2) * 11);
}

/** The blocks, back to front (painter's order), each with its faces as polygon points. */
const BLOCKS = Array.from({ length: GRID.columns * GRID.rows }, (_, index) => {
    const column = index % GRID.columns;
    const row = Math.floor(index / GRID.columns);
    const lift = heightAt(column, row);
    const x = ORIGIN_X + (column - row) * (GRID.width / 2);
    const y = TALLEST + (column + row) * (GRID.height / 2);
    const [w, h] = [GRID.width / 2 - 1, GRID.height / 2 - 0.5];
    const points = (...corners: Point[]) => corners.map(([cx, cy]) => `${cx},${cy}`).join(' ');
    const top: Point[] = [
        [x, y - lift],
        [x + w, y + h - lift],
        [x, y + 2 * h - lift],
        [x - w, y + h - lift],
    ];

    return {
        key: index,
        wave: column + row,
        // Hilltops catch more of the signal than the valleys
        glow: 0.45 + 0.55 * Math.min(1, Math.max(0, (lift - 6) / 44)),
        top: points(...top),
        left: points(top[3], top[2], [x, y + 2 * h], [x - w, y + h]),
        right: points(top[2], top[1], [x + w, y + h], [x, y + 2 * h]),
        ridge: points(top[3], top[0], top[1]),
    };
}).sort((a, b) => a.wave - b.wave || a.key - b.key);

/**
 * How long the pulse holds the blocks up: until the ripple has reached the furthest block and it has
 * risen. Letting go sooner cancels the lift of every block the ripple hasn't reached yet.
 */
const PULSE_HOLD_MS = BLOCKS[BLOCKS.length - 1].wave * SPREAD_MS + LIFT_MS;

/** Film grain over the blocks' faces: subtle on light faces, stronger on dark ones. */
function Grain({ id, strength }: { id: string; strength: number }) {
    return (
        <filter id={id} x="0" y="0" width="100%" height="100%" colorInterpolationFilters="sRGB">
            <feTurbulence type="fractalNoise" baseFrequency="0.9" numOctaves="2" stitchTiles="stitch" result="turbulence" />
            <feColorMatrix
                in="turbulence"
                type="matrix"
                values="0.33 0.33 0.33 0 0  0.33 0.33 0.33 0 0  0.33 0.33 0.33 0 0  0 0 0 0 1"
                result="noise"
            />
            <feComposite in="SourceGraphic" in2="noise" operator="arithmetic" k1="0" k2="1" k3={strength} k4={-strength / 2} result="speckled" />
            <feComposite in="speckled" in2="SourceGraphic" operator="in" />
        </filter>
    );
}

/**
 * M3U Editor's artwork: an isometric landscape of blocks, like a skyline of screens, pale in light
 * mode and dark in dark mode (its colors are the theme's `--artwork-*`). Moments
 * after it shows, a signal sweeps across from the back corner and each block it reaches lights up in
 * the brand gradient; on hover the blocks lift in a ripple. It's one static SVG animated only by CSS
 * transitions (the grain filter sits on the blocks that never move), and still for reduced motion.
 */
export function SignalArtwork({ className }: { className?: string }) {
    const id = useId();
    const ref = useRef<HTMLDivElement>(null);
    const [lit, setLit] = useState(false);
    const pulsing = useIdlePulse(ref);

    useEffect(() => {
        const timer = window.setTimeout(() => setLit(true), 250);
        return () => window.clearTimeout(timer);
    }, []);

    return (
        <div
            ref={ref}
            data-pulse={pulsing || undefined}
            style={{ '--artwork-grain': `url(#${id}-grain)`, '--artwork-grain-dark': `url(#${id}-grain-dark)` } as CSSProperties}
            className={cn('group/artwork absolute inset-0 overflow-hidden bg-(--artwork-bg)', className)}
        >
            <div className="pointer-events-none absolute inset-0 bg-[radial-gradient(ellipse_at_50%_40%,var(--artwork-tint)_0%,transparent_60%)]" />
            <svg aria-hidden viewBox={`0 0 ${VIEW_WIDTH} ${VIEW_HEIGHT}`} preserveAspectRatio="xMidYMid slice" className="absolute inset-0 size-full">
                <defs>
                    <Grain id={`${id}-grain`} strength={0.12} />
                    <Grain id={`${id}-grain-dark`} strength={0.35} />
                    <linearGradient id={`${id}-signal`} gradientUnits="userSpaceOnUse" x1="0" y1="0" x2={VIEW_WIDTH} y2={VIEW_HEIGHT}>
                        <stop offset="0" stopColor="#f43f5e" />
                        <stop offset="0.5" stopColor="#b3509f" />
                        <stop offset="1" stopColor="#6366f1" />
                    </linearGradient>
                </defs>
                {BLOCKS.map((block) => {
                    const delay = { transitionDelay: `${block.wave * SPREAD_MS}ms` };
                    return (
                        <g
                            key={block.key}
                            style={delay}
                            className="transition-transform duration-500 ease-out group-hover/artwork:-translate-y-1.5 group-data-pulse/artwork:-translate-y-1.5 motion-reduce:transition-none"
                        >
                            <g className="[filter:var(--artwork-grain)] dark:[filter:var(--artwork-grain-dark)]">
                                <polygon points={block.left} fill={FACES.left} />
                                <polygon points={block.right} fill={FACES.right} />
                                <polygon points={block.top} fill={FACES.top} />
                            </g>
                            <polygon
                                points={block.top}
                                fill={`url(#${id}-signal)`}
                                style={{
                                    ...delay,
                                    opacity: lit
                                        ? `calc((var(--artwork-glow-floor) + (1 - var(--artwork-glow-floor)) * ${block.glow}) * var(--artwork-glow))`
                                        : 0,
                                }}
                                className="transition-opacity duration-700 ease-out motion-reduce:transition-none"
                            />
                            <polyline
                                points={block.ridge}
                                fill="none"
                                stroke={FACES.edge}
                                strokeOpacity={0.6}
                                strokeWidth={0.6}
                                strokeLinejoin="round"
                            />
                        </g>
                    );
                })}
            </svg>
            <div className="pointer-events-none absolute inset-0 bg-gradient-to-t from-(--artwork-bg) via-transparent to-transparent" />
        </div>
    );
}

/**
 * Whether the blocks should lift now for the idle pulse: briefly, every `PULSE.everyMs`, unless the
 * artwork (or the card it sits in) is hovered or was within `PULSE.afterHoverMs`, the tab is hidden,
 * or the user prefers reduced motion. The lift reuses the hover's ripple, so it rolls across the
 * blocks and settles back the same way.
 */
function useIdlePulse(ref: React.RefObject<HTMLDivElement | null>) {
    const [pulsing, setPulsing] = useState(false);

    useEffect(() => {
        const area = ref.current?.parentElement;
        if (!area || window.matchMedia('(prefers-reduced-motion: reduce)').matches) return;

        let lastHover = 0;
        let hovering = false;
        let release: number | undefined;
        const enter = () => {
            hovering = true;
        };
        const leave = () => {
            hovering = false;
            lastHover = Date.now();
        };
        area.addEventListener('pointerenter', enter);
        area.addEventListener('pointerleave', leave);

        const pulse = () => {
            if (hovering || document.hidden || Date.now() - lastHover < PULSE.afterHoverMs) return;
            setPulsing(true);
            release = window.setTimeout(() => setPulsing(false), PULSE_HOLD_MS);
        };
        let interval: number | undefined;
        const first = window.setTimeout(() => {
            pulse();
            interval = window.setInterval(pulse, PULSE.everyMs);
        }, PULSE.firstMs);

        return () => {
            area.removeEventListener('pointerenter', enter);
            area.removeEventListener('pointerleave', leave);
            window.clearTimeout(first);
            window.clearInterval(interval);
            window.clearTimeout(release);
        };
    }, [ref]);

    return pulsing;
}
