import { useId, useSyncExternalStore } from 'react';

import { cn } from '@/lib/utils';

/**
 * A point on the isometric floor, as `u = x - y` (across the screen) and `v = x + y` (down it), so a
 * step along either floor axis moves one `u` and one `v`, and a level line keeps its `v`.
 */
type Floor = [number, number];

/**
 * A feed: its input tile (at `input` across, on the level run `inRun`), the port on the core's left
 * edges its trace runs onto, the cell (floor `x`, `y`) that lifts when its pulse lands, and the output
 * tile its result leaves for, off the `exit` port on the right edges.
 */
type FeedSpec = { input: number; inRun: number; port: Floor; cell: Floor; output: number; outRun: number; exit: Floor };

/** Where things go, and how big they are, in one of the artwork's layouts. */
type Layout = {
    /** The drawing's size in its own units; it covers its box, cropped (not stretched) to its shape. */
    view: { width: number; height: number };
    /** Pixels per floor unit, and where the core's center lands. */
    unit: number;
    center: { x: number; y: number };
    /** The pulse cycle, in seconds; every feed runs on it, staggered, so the whole keeps one rhythm. */
    cycle: number;
    /** A streak's length on screen, and the lines' widths. */
    streak: number;
    stroke: number;
    /** How far the brand gradient reaches each side of the center, so the farthest tiles take its ends. */
    reach: number;
    tile: { half: number; depth: number };
    core: { depth: number };
    feeds: FeedSpec[];
};

/**
 * The dashboard greeting's strip. Far wider than any card is for its height, so it always scales to
 * the card's height (nothing cropped above or below) and is only cropped at the sides. A trace passes
 * over the tiles nearer the core than its own, so above the middle the outer trace's tile sits farther
 * out, and below it the inner one's does.
 */
const BANNER: Layout = {
    view: { width: 2400, height: 70 },
    unit: 11,
    center: { x: 1200, y: 34 },
    cycle: 4.8,
    streak: 22,
    stroke: 0.75,
    reach: 370,
    tile: { half: 0.6, depth: 0.3 },
    core: { depth: 0.45 },
    feeds: [
        { input: -32, inRun: -4, port: [-1, -3], cell: [-0.5, -1.5], output: 30, outRun: -4, exit: [1, -3] },
        { input: -18, inRun: -2, port: [-3, -1], cell: [-1.5, 0.5], output: 17, outRun: -2, exit: [3, -1] },
        { input: -38, inRun: 2, port: [-3, 1], cell: [0.5, 0.5], output: 36, outRun: 2, exit: [3, 1] },
        { input: -24, inRun: 4, port: [-1, 3], cell: [1.5, -0.5], output: 23, outRun: 4, exit: [1, 3] },
    ],
};

/**
 * The sign-in page's panel: the same, larger, with five feeds a side whose traces climb and drop
 * further on their way in and out. A port nearer the core's top or bottom corner takes the longer leg,
 * so no trace crosses another.
 */
const HERO: Layout = {
    view: { width: 1000, height: 1000 },
    unit: 27,
    center: { x: 500, y: 440 },
    cycle: 6,
    streak: 54,
    stroke: 1,
    reach: 420,
    tile: { half: 0.7, depth: 0.35 },
    core: { depth: 0.5 },
    feeds: [
        { input: -14, inRun: -13.5, port: [-0.5, -3.5], cell: [-1.5, -1.5], output: 15, outRun: 12.5, exit: [1.5, 2.5] },
        { input: -12, inRun: -8.5, port: [-1.5, -2.5], cell: [0.5, -0.5], output: 12, outRun: -10.5, exit: [0.5, -3.5] },
        { input: -15, inRun: -4, port: [-2.5, -1.5], cell: [-0.5, 1.5], output: 14, outRun: 3, exit: [3.5, 0.5] },
        { input: -13, inRun: 3.5, port: [-3.5, 0.5], cell: [1.5, 0.5], output: 13, outRun: -4.5, exit: [2.5, -1.5] },
        { input: -16, inRun: 10.5, port: [-1.5, 2.5], cell: [-0.5, -0.5], output: 16, outRun: 7.5, exit: [2.5, 1.5] },
    ],
};

const LAYOUTS = { banner: BANNER, hero: HERO } as const;

/** The core: four floor units a side (a four by four grid of cells), its top at the floor. */
const CORE_HALF = 2;
/** The share of a cycle a pulse spends crossing its trace. */
const CROSSING = 0.4;

/** The layout's drawing helpers and its feeds, worked out once. */
function draw(layout: Layout) {
    const { unit, center, tile } = layout;
    const point = ([u, v]: Floor, z = 0): [number, number] => [center.x + u * Math.cos(Math.PI / 6) * unit, center.y + v * 0.5 * unit - z * unit];
    const at = (floor: Floor, z = 0) =>
        point(floor, z)
            .map((value) => value.toFixed(1))
            .join(',');

    /** A square slab's faces: its top, and the two sides that face the viewer. */
    const slab = ([u, v]: Floor, half: number, depth: number, top = 0) => {
        const span = half * 2;
        const left: Floor = [u - span, v];
        const right: Floor = [u + span, v];
        const near: Floor = [u, v + span];
        const far: Floor = [u, v - span];
        const bottom = top - depth;
        return {
            top: [at(far, top), at(right, top), at(near, top), at(left, top)].join(' '),
            leftSide: [at(left, top), at(near, top), at(near, bottom), at(left, bottom)].join(' '),
            rightSide: [at(near, top), at(right, top), at(right, bottom), at(near, bottom)].join(' '),
        };
    };

    /** A trace through floor points, with its length on screen. */
    const route = (floors: Floor[]) => {
        const points = floors.map((floor) => point(floor));
        const length = points.slice(1).reduce((total, [x, y], index) => total + Math.hypot(x - points[index][0], y - points[index][1]), 0);
        return { path: floors.map((floor, index) => `${index === 0 ? 'M' : 'L'}${at(floor)}`).join(' '), length };
    };

    const feeds = layout.feeds.map((feed, index) => {
        const [portU, portV] = feed.port;
        const [exitU, exitV] = feed.exit;
        // The legs: onto an upper edge heading down and right, onto a lower edge heading up and right
        const inLeg = Math.abs(feed.inRun - portV);
        const outLeg = Math.abs(feed.outRun - exitV);
        const [cellX, cellY] = feed.cell;
        const stagger = layout.cycle / layout.feeds.length;
        return {
            input: [feed.input, feed.inRun] as Floor,
            output: [feed.output, feed.outRun] as Floor,
            cell: [cellX - cellY, cellX + cellY] as Floor,
            into: route([
                [feed.input + tile.half * 2, feed.inRun],
                [portU - inLeg, feed.inRun],
                [portU, portV],
            ]),
            out: route([
                [exitU, exitV],
                [exitU + outLeg, feed.outRun],
                [feed.output - tile.half * 2, feed.outRun],
            ]),
            // Feeds take turns; the result leaves once its cell has lifted
            begin: index * stagger,
            leaves: index * stagger + layout.cycle * 0.55,
        };
    });

    return { slab, feeds };
}

const DRAWINGS = { banner: draw(BANNER), hero: draw(HERO) } as const;

function subscribeReducedMotion(onChange: () => void) {
    const query = window.matchMedia('(prefers-reduced-motion: reduce)');
    query.addEventListener('change', onChange);
    return () => query.removeEventListener('change', onChange);
}

/** A streak of light along a trace, once a cycle: it crosses, then waits out the rest of the cycle off the ends. */
function Streak({ trace, begin, layout, gradient }: { trace: { path: string; length: number }; begin: number; layout: Layout; gradient: string }) {
    const { path, length } = trace;
    const { streak } = layout;
    return (
        <path
            d={path}
            fill="none"
            stroke={`url(#${gradient})`}
            strokeWidth={layout.stroke * 2.3}
            strokeLinecap="round"
            strokeDasharray={`${streak} ${length + streak}`}
            strokeDashoffset={streak}
        >
            <animate
                attributeName="stroke-dashoffset"
                values={`${streak};${-length};${-length}`}
                keyTimes={`0;${CROSSING};1`}
                dur={`${layout.cycle}s`}
                begin={`${begin}s`}
                repeatCount="indefinite"
            />
        </path>
    );
}

/** A tile's top lighting up for a moment, `at` a share of the cycle (its pulse leaving or arriving). */
function Flash({ points, begin, at: share, cycle, gradient }: { points: string; begin: number; at: number; cycle: number; gradient: string }) {
    const peak = Math.min(share + 0.04, 0.98);
    const fade = Math.min(share + 0.16, 0.99);
    return (
        <polygon points={points} fill={`url(#${gradient})`} opacity={0}>
            <animate
                attributeName="opacity"
                values="0;0;0.55;0;0"
                keyTimes={`0;${share};${peak};${fade};1`}
                dur={`${cycle}s`}
                begin={`${begin}s`}
                repeatCount="indefinite"
            />
        </polygon>
    );
}

/**
 * A soft glow in the card's own color, for text over the artwork, so it stays readable where they
 * overlap (light in light mode, dark in dark mode). Isolated, so it sits over the artwork and under
 * the text.
 */
export const signalHalo =
    "relative isolate before:pointer-events-none before:absolute before:-inset-x-6 before:-inset-y-4 before:-z-10 before:rounded-full before:bg-card before:opacity-90 before:blur-xl before:content-['']";

/**
 * M3U Editor's artwork, an abstract of what it does: sources come in on the left (plain tiles), run
 * into the core along traces, where a cell lifts as each lands, and leave on the right for the
 * formats and APIs the editor serves (tiles in the brand's colors). Feeds take turns on one steady
 * cycle and the core breathes a ring. The `banner` is the dashboard greeting's strip, the `hero` the
 * sign-in page's panel. Still (no pulses) for reduced motion.
 */
export function SignalFlow({ variant = 'banner', className }: { variant?: keyof typeof LAYOUTS; className?: string }) {
    const id = useId();
    const brand = `${id}-brand`;
    const still = useSyncExternalStore(
        subscribeReducedMotion,
        () => window.matchMedia('(prefers-reduced-motion: reduce)').matches,
        () => true,
    );
    const layout = LAYOUTS[variant];
    const { slab, feeds } = DRAWINGS[variant];
    const { unit, center, cycle } = layout;
    const core = slab([0, 0], CORE_HALF, layout.core.depth);
    // The core's outline around its own center, for the ring it breathes
    const across = CORE_HALF * 2 * Math.cos(Math.PI / 6) * unit;
    const down = CORE_HALF * 2 * 0.5 * unit;
    const ring = `0,${-down} ${across},0 0,${down} ${-across},0`;
    const cells = [-1.5, -0.5, 0.5, 1.5].flatMap((x) => [-1.5, -0.5, 0.5, 1.5].map((y): Floor => [x - y, x + y]));
    const dash = `${unit / 5.5} ${unit / 5.5}`;
    const rise = unit * 0.36;
    const edge = 'stroke-foreground/25';

    return (
        <svg
            aria-hidden
            viewBox={`0 0 ${layout.view.width} ${layout.view.height}`}
            preserveAspectRatio="xMidYMid slice"
            className={cn('pointer-events-none absolute inset-0 size-full', className)}
        >
            <defs>
                <linearGradient id={brand} gradientUnits="userSpaceOnUse" x1={center.x - layout.reach} y1="0" x2={center.x + layout.reach} y2="0">
                    <stop offset="0" stopColor="#f43f5e" />
                    <stop offset="0.5" stopColor="#b3509f" />
                    <stop offset="1" stopColor="#6366f1" />
                </linearGradient>
            </defs>
            <g strokeWidth={layout.stroke} strokeLinejoin="round">
                {/* The traces, under everything */}
                {feeds.map((feed, index) => (
                    <g key={index} fill="none" className="stroke-foreground/15">
                        <path d={feed.into.path} />
                        <path d={feed.out.path} />
                    </g>
                ))}

                {/* The core: brand sides, a dashed grid of cells on top */}
                <polygon points={core.leftSide} fill={`url(#${brand})`} className={edge} />
                <polygon points={core.leftSide} className="fill-black/20" />
                <polygon points={core.rightSide} fill={`url(#${brand})`} className={edge} />
                <polygon points={core.top} className={cn('fill-card', edge)} />
                {cells.map((cell, index) => (
                    <polygon key={index} points={slab(cell, 0.4, 0).top} fill="none" strokeDasharray={dash} className="stroke-foreground/20" />
                ))}
                {!still && (
                    <g transform={`translate(${center.x},${center.y})`}>
                        <polygon points={ring} fill="none" stroke={`url(#${brand})`} strokeWidth={1} vectorEffect="non-scaling-stroke">
                            <animateTransform attributeName="transform" type="scale" values="1;1.7" dur={`${cycle / 2}s`} repeatCount="indefinite" />
                            <animate attributeName="stroke-opacity" values="0.6;0" dur={`${cycle / 2}s`} repeatCount="indefinite" />
                        </polygon>
                    </g>
                )}

                {/* The pulses, and the cells they lift */}
                {!still &&
                    feeds.map((feed, index) => {
                        const lifted = slab(feed.cell, 0.4, 0.3, 0.3);
                        const timing = { dur: `${cycle}s`, begin: `${feed.begin}s`, repeatCount: 'indefinite' } as const;
                        const keyTimes = `0;${CROSSING - 0.02};${CROSSING + 0.04};0.72;0.8;1`;
                        return (
                            <g key={index}>
                                <Streak trace={feed.into} begin={feed.begin} layout={layout} gradient={brand} />
                                <Streak trace={feed.out} begin={feed.leaves} layout={layout} gradient={brand} />
                                <g opacity={0}>
                                    <animate attributeName="opacity" {...timing} values="0;0;1;1;0;0" keyTimes={keyTimes} />
                                    <animateTransform
                                        attributeName="transform"
                                        type="translate"
                                        {...timing}
                                        values={`0,${rise};0,${rise};0,0;0,0;0,${rise};0,${rise}`}
                                        keyTimes={keyTimes}
                                    />
                                    <polygon points={lifted.leftSide} fill={`url(#${brand})`} className={edge} />
                                    <polygon points={lifted.leftSide} className="fill-black/20" />
                                    <polygon points={lifted.rightSide} fill={`url(#${brand})`} className={edge} />
                                    <polygon points={lifted.top} className={cn('fill-card', edge)} />
                                </g>
                            </g>
                        );
                    })}

                {/* The tiles: plain inputs, brand-sided outputs, each lighting up as its pulse leaves or lands */}
                {feeds.map((feed, index) => {
                    const input = slab(feed.input, layout.tile.half, layout.tile.depth);
                    const output = slab(feed.output, layout.tile.half, layout.tile.depth);
                    return (
                        <g key={index}>
                            <polygon points={input.leftSide} className={cn('fill-muted', edge)} />
                            <polygon points={input.rightSide} className={cn('fill-muted', edge)} />
                            <polygon points={input.top} className={cn('fill-card', edge)} />
                            {!still && <Flash points={input.top} begin={feed.begin} at={0} cycle={cycle} gradient={brand} />}
                            <polygon points={output.leftSide} fill={`url(#${brand})`} className={edge} />
                            <polygon points={output.leftSide} className="fill-black/20" />
                            <polygon points={output.rightSide} fill={`url(#${brand})`} className={edge} />
                            <polygon points={output.top} className={cn('fill-card', edge)} />
                            {!still && <Flash points={output.top} begin={feed.leaves} at={CROSSING} cycle={cycle} gradient={brand} />}
                        </g>
                    );
                })}
            </g>
        </svg>
    );
}
