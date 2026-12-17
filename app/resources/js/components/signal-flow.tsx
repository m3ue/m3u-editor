import { useId, useSyncExternalStore } from 'react';

import { cn } from '@/lib/utils';

type Point = [number, number];

/** The drawing's size in its own units; it covers the card, cropped (not stretched) to its shape, so dots stay round. */
const VIEW = { width: 1200, height: 80 } as const;

/** Where the dots sit: the sources on the left, the editor and the proxy in the middle, the apps on the right. */
const NODES = {
    sources: [
        [90, 14],
        [150, 34],
        [70, 52],
        [140, 68],
    ] as Point[],
    editor: [520, 40] as Point,
    proxy: [800, 40] as Point,
    apps: [
        [1060, 18],
        [1110, 42],
        [1050, 64],
    ] as Point[],
} as const;

/** A smooth S-curve between two dots. */
function curve([x1, y1]: Point, [x2, y2]: Point) {
    const middle = (x1 + x2) / 2;
    return `M${x1},${y1} C${middle},${y1} ${middle},${y2} ${x2},${y2}`;
}

/** The links, each with the seconds a pulse takes to cross it and when its first pulse leaves. */
const LINKS = [
    ...NODES.sources.map((source, index) => ({ path: curve(source, NODES.editor), seconds: 3.6 + index * 0.4, offset: index * 1.3 })),
    { path: curve(NODES.editor, NODES.proxy), seconds: 2.4, offset: 0.7 },
    { path: curve(NODES.editor, NODES.proxy), seconds: 2.4, offset: 1.9 },
    ...NODES.apps.map((app, index) => ({ path: curve(NODES.proxy, app), seconds: 2.8 + index * 0.3, offset: 0.4 + index * 1.1 })),
];

/** Seconds between a link's pulses: each link carries one at a time, with a pause after it lands. */
const REST_SECONDS = 1.6;

function subscribeReducedMotion(onChange: () => void) {
    const query = window.matchMedia('(prefers-reduced-motion: reduce)');
    query.addEventListener('change', onChange);
    return () => query.removeEventListener('change', onChange);
}

/**
 * The dashboard greeting's artwork: the editor's signal flow, its sources linked to the editor, the
 * editor to the proxy and the proxy to the apps, with soft pulses traveling along the links like
 * streams through the system, and the editor's dot breathing. Everything is drawn into a mask over
 * one gradient fill, so a pulse takes the color of where it is. Still (no pulses) for reduced motion.
 */
export function SignalFlow({ className }: { className?: string }) {
    const id = useId();
    const still = useSyncExternalStore(
        subscribeReducedMotion,
        () => window.matchMedia('(prefers-reduced-motion: reduce)').matches,
        () => true,
    );
    const dots: [Point, number][] = [
        ...NODES.sources.map((point): [Point, number] => [point, 2.5]),
        [NODES.proxy, 3.5],
        ...NODES.apps.map((point): [Point, number] => [point, 2.5]),
    ];

    return (
        <svg
            aria-hidden
            viewBox={`0 0 ${VIEW.width} ${VIEW.height}`}
            preserveAspectRatio="xMidYMid slice"
            className={cn('pointer-events-none absolute inset-0 size-full', className)}
        >
            <defs>
                <linearGradient id={`${id}-signal`} x1="0" y1="0" x2="1" y2="0">
                    <stop offset="0" stopColor="#f43f5e" />
                    <stop offset="0.5" stopColor="#b3509f" />
                    <stop offset="1" stopColor="#6366f1" />
                </linearGradient>
                <mask id={`${id}-flow`} maskUnits="userSpaceOnUse" x="0" y="0" width={VIEW.width} height={VIEW.height}>
                    {LINKS.map((link, index) => (
                        <path key={index} id={`${id}-link-${index}`} d={link.path} fill="none" stroke="white" strokeOpacity={0.3} strokeWidth={1} />
                    ))}
                    {dots.map(([[x, y], radius], index) => (
                        <circle key={index} cx={x} cy={y} r={radius} fill="white" fillOpacity={0.7} />
                    ))}
                    <circle cx={NODES.editor[0]} cy={NODES.editor[1]} r={4.5} fill="white" />
                    {!still && (
                        <>
                            <circle cx={NODES.editor[0]} cy={NODES.editor[1]} r={4.5} fill="none" stroke="white" strokeWidth={1}>
                                <animate attributeName="r" values="4.5;16" dur="3s" repeatCount="indefinite" />
                                <animate attributeName="stroke-opacity" values="0.6;0" dur="3s" repeatCount="indefinite" />
                            </circle>
                            {LINKS.map((link, index) => {
                                const dur = `${link.seconds + REST_SECONDS}s`;
                                const landed = (link.seconds / (link.seconds + REST_SECONDS)).toFixed(3);
                                const timing = { dur, begin: `${link.offset}s`, repeatCount: 'indefinite' } as const;
                                return (
                                    <g key={index} opacity={0}>
                                        <circle r={6} fill="white" fillOpacity={0.25} />
                                        <circle r={2.2} fill="white" />
                                        <animateMotion {...timing} keyPoints="0;1;1" keyTimes={`0;${landed};1`} calcMode="linear">
                                            <mpath href={`#${id}-link-${index}`} />
                                        </animateMotion>
                                        <animate
                                            attributeName="opacity"
                                            {...timing}
                                            values="0;1;1;0;0"
                                            keyTimes={`0;0.08;${(Number(landed) - 0.06).toFixed(3)};${landed};1`}
                                        />
                                    </g>
                                );
                            })}
                        </>
                    )}
                </mask>
            </defs>
            <rect width={VIEW.width} height={VIEW.height} fill={`url(#${id}-signal)`} mask={`url(#${id}-flow)`} />
        </svg>
    );
}
