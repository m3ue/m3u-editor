import { useEffect, useId, useState } from 'react';

import { cn } from '@/lib/utils';

type Point = [number, number];

/** Dark, slightly cool grays for the blocks' faces, darkest first. */
const FACES = { top: '#2a2a33', left: '#17171d', right: '#1f1f27', edge: '#3d3d49' } as const;

/** The isometric grid: how many blocks each way, and a block's footprint on screen. */
const GRID = { columns: 11, rows: 11, width: 36, height: 18 } as const;

/** How long the signal takes to reach one block further from the back corner. */
const SPREAD_MS = 70;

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

function Grain({ id }: { id: string }) {
    return (
        <filter id={id} x="0" y="0" width="100%" height="100%" colorInterpolationFilters="sRGB">
            <feTurbulence type="fractalNoise" baseFrequency="0.9" numOctaves="2" stitchTiles="stitch" result="turbulence" />
            <feColorMatrix
                in="turbulence"
                type="matrix"
                values="0.33 0.33 0.33 0 0  0.33 0.33 0.33 0 0  0.33 0.33 0.33 0 0  0 0 0 0 1"
                result="noise"
            />
            <feComposite in="SourceGraphic" in2="noise" operator="arithmetic" k1="0" k2="1" k3="0.35" k4="-0.175" result="speckled" />
            <feComposite in="speckled" in2="SourceGraphic" operator="in" />
        </filter>
    );
}

/**
 * M3U Editor's artwork: an isometric landscape of dark blocks, like a skyline of screens. Moments
 * after it shows, a signal sweeps across from the back corner and each block it reaches lights up in
 * the brand gradient; on hover the blocks lift in a ripple. It's one static SVG animated only by CSS
 * transitions (the grain filter sits on the blocks that never move), and still for reduced motion.
 */
export function SignalArtwork({ className }: { className?: string }) {
    const id = useId();
    const [lit, setLit] = useState(false);

    useEffect(() => {
        const timer = window.setTimeout(() => setLit(true), 250);
        return () => window.clearTimeout(timer);
    }, []);

    return (
        <div className={cn('group/artwork absolute inset-0 overflow-hidden bg-[#0c0c11]', className)}>
            <div className="pointer-events-none absolute inset-0 bg-[radial-gradient(ellipse_at_50%_40%,rgba(179,80,159,0.16)_0%,rgba(0,0,0,0)_60%)]" />
            <svg aria-hidden viewBox={`0 0 ${VIEW_WIDTH} ${VIEW_HEIGHT}`} preserveAspectRatio="xMidYMid slice" className="absolute inset-0 size-full">
                <defs>
                    <Grain id={`${id}-grain`} />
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
                            className="transition-transform duration-500 ease-out group-hover/artwork:-translate-y-1.5 motion-reduce:transition-none"
                        >
                            <g filter={`url(#${id}-grain)`}>
                                <polygon points={block.left} fill={FACES.left} />
                                <polygon points={block.right} fill={FACES.right} />
                                <polygon points={block.top} fill={FACES.top} />
                            </g>
                            <polygon
                                points={block.top}
                                fill={`url(#${id}-signal)`}
                                style={{ ...delay, opacity: lit ? block.glow : 0 }}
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
            <div className="pointer-events-none absolute inset-0 bg-gradient-to-t from-[#0c0c11] via-transparent to-transparent" />
        </div>
    );
}
