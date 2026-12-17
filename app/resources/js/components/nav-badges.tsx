import { usePage } from '@inertiajs/react';
import { createContext, type ReactNode, useContext } from 'react';

type Badges = Record<string, number>;

const NavBadgesContext = createContext<Badges>({});

/**
 * The sidebar's count badges: a live prop the server pushes new counts into over the user's
 * channel, so a stream starting or a download finishing shows without changing pages.
 */
export function NavBadgesProvider({ children }: { children: ReactNode }) {
    const badges = usePage().props.nav_badges ?? {};

    return <NavBadgesContext.Provider value={badges}>{children}</NavBadgesContext.Provider>;
}

/** An entry's count, by its sidebar `href` (0 when nothing is going on). */
export function useNavBadge(href: string): number {
    return useContext(NavBadgesContext)[href] ?? 0;
}
