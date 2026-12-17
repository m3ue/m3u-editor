import { usePage } from '@inertiajs/react';
import { createContext, type ReactNode, useContext, useEffect, useState } from 'react';

import { show as navBadges } from '@/actions/app/http/handlers/ui/nav_badges';

type Badges = Record<string, number>;

const NavBadgesContext = createContext<Badges>({});

/**
 * The sidebar's count badges: those each page arrives with, then polled every ten seconds while the
 * tab is shown, so a stream starting or a download finishing shows without changing pages.
 */
export function NavBadgesProvider({ children }: { children: ReactNode }) {
    const shared = usePage().props.nav_badges;
    const [badges, setBadges] = useState<Badges>(shared);

    useEffect(() => setBadges(shared), [shared]);

    useEffect(() => {
        let active = true;
        const refresh = async () => {
            try {
                const response = await fetch(navBadges.url(), { headers: { Accept: 'application/json' } });
                if (response.ok && active) {
                    setBadges(await response.json());
                }
            } catch {
                // Keep the last counts until the next poll
            }
        };
        // Skip polls while the tab is hidden and catch up as soon as it's shown again
        const timer = setInterval(() => document.hidden || void refresh(), 10000);
        const onVisibilityChange = () => document.hidden || void refresh();
        document.addEventListener('visibilitychange', onVisibilityChange);
        return () => {
            active = false;
            clearInterval(timer);
            document.removeEventListener('visibilitychange', onVisibilityChange);
        };
    }, []);

    return <NavBadgesContext.Provider value={badges}>{children}</NavBadgesContext.Provider>;
}

/** An entry's count, by its sidebar `href` (0 when nothing is going on). */
export function useNavBadge(href: string): number {
    return useContext(NavBadgesContext)[href] ?? 0;
}
