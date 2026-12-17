import { usePage } from '@inertiajs/react';
import { createContext, type ReactNode, useContext, useEffect, useState } from 'react';

import { show as liveStatus } from '@/actions/app/http/handlers/ui/live_status';

/** A job in the queue indicator's snapshot. */
export interface QueueJob {
    id: string;
    name: string;
    human_name: string;
    queue: string;
}

/** What the queue is doing (`queue_monitor::Snapshot`). */
export interface QueueSnapshot {
    running: number;
    queued: number;
    running_jobs: QueueJob[];
    upcoming: QueueJob[];
    degraded: boolean;
}

type Badges = Record<string, number>;

interface LiveStatus {
    navBadges: Badges;
    /** Only for an admin with the queue indicator on. */
    queue: QueueSnapshot | null;
    /** Whether the first poll has answered (or failed). */
    loaded: boolean;
    /** Whether the last poll failed. */
    failed: boolean;
}

const LiveStatusContext = createContext<LiveStatus>({ navBadges: {}, queue: null, loaded: false, failed: false });

/**
 * What the app shell follows between page visits, in one request every five seconds while the tab
 * is shown (`/live-status`): the sidebar's counts, which each page also arrives with, and, for an
 * admin with the queue indicator on, the queue's snapshot.
 */
export function LiveStatusProvider({ children }: { children: ReactNode }) {
    const shared = usePage().props.nav_badges;
    const [status, setStatus] = useState<LiveStatus>({ navBadges: shared, queue: null, loaded: false, failed: false });

    useEffect(() => setStatus((current) => ({ ...current, navBadges: shared })), [shared]);

    useEffect(() => {
        let active = true;
        const refresh = async () => {
            try {
                const response = await fetch(liveStatus.url(), { headers: { Accept: 'application/json' } });
                if (!response.ok) {
                    throw new Error();
                }
                const data: { nav_badges: Badges; queue: QueueSnapshot | null } = await response.json();
                if (active) {
                    setStatus({ navBadges: data.nav_badges, queue: data.queue, loaded: true, failed: false });
                }
            } catch {
                // The counts stay as they were until the next poll
                if (active) {
                    setStatus((current) => ({ ...current, loaded: true, failed: true }));
                }
            }
        };
        void refresh();
        // Skip polls while the tab is hidden and catch up as soon as it's shown again
        const timer = setInterval(() => document.hidden || void refresh(), 5000);
        const onVisibilityChange = () => document.hidden || void refresh();
        document.addEventListener('visibilitychange', onVisibilityChange);
        return () => {
            active = false;
            clearInterval(timer);
            document.removeEventListener('visibilitychange', onVisibilityChange);
        };
    }, []);

    return <LiveStatusContext.Provider value={status}>{children}</LiveStatusContext.Provider>;
}

/** The app shell's live status. */
export function useLiveStatus(): LiveStatus {
    return useContext(LiveStatusContext);
}

/** A sidebar entry's count, by its `href` (0 when nothing is going on). */
export function useNavBadge(href: string): number {
    return useLiveStatus().navBadges[href] ?? 0;
}
