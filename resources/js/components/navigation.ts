import {
    Activity,
    Blocks,
    Cable,
    CalendarClock,
    CalendarRange,
    CircleDot,
    Clapperboard,
    CloudDownload,
    Cog,
    Download,
    Eraser,
    FileClock,
    FileCog,
    Film,
    Folders,
    HardDrive,
    HeartPulse,
    History,
    Image,
    KeyRound,
    Layers,
    LayoutDashboard,
    LayoutGrid,
    Library,
    Link,
    ListChecks,
    ListVideo,
    type LucideIcon,
    Map,
    Merge,
    MonitorSmartphone,
    Network,
    QrCode,
    Radar,
    Radio,
    Rocket,
    Rss,
    ScrollText,
    Search,
    Send,
    Server,
    Settings2,
    ShieldCheck,
    SlidersHorizontal,
    Sparkles,
    SquarePen,
    SquarePlus,
    Tags,
    Trophy,
    Tv,
    Users,
    Video,
    Workflow,
    Wrench,
} from 'lucide-react';

import { type NavLayout } from '@/wayfinder/pages';

/** A page. `ported` pages are built; the rest show that they aren't available yet. */
export type NavPage = {
    /** The label, also the translation key. */
    title: string;
    href: string;
    ported?: boolean;
    /** A tab's icon (page tabs show the icon alone until picked). */
    icon?: LucideIcon;
};

/**
 * A sidebar entry. Related pages are its tabs rather than sidebar entries of their own, so the
 * sidebar stays short: the first tab is where the entry goes, and any tab keeps it highlighted.
 */
export type NavItem = NavPage & {
    icon: LucideIcon;
    adminOnly?: boolean;
    /** Shown to everyone but admins, who reach it from another entry. */
    nonAdminOnly?: boolean;
    /** Hidden with `AUTO_LOGIN` on, where everyone is one user. */
    hiddenWithAutoLogin?: boolean;
    tabs?: NavPage[];
};

export type NavSection = {
    /** Untitled for the top section. */
    title?: string;
    /** The section's icon when the sidebar is collapsed: one per section, its entries in a flyout. */
    icon?: LucideIcon;
    items: NavItem[];
};

export const navigation: NavSection[] = [
    {
        items: [{ title: 'Dashboard', href: '/', ported: true, icon: LayoutDashboard }],
    },
    {
        title: 'Providers',
        icon: Cable,
        items: [
            {
                // The provider playlists (M3U and Xtream), still `/playlists` and the API's playlists
                title: 'Sources',
                href: '/playlists',
                ported: true,
                icon: ListVideo,
            },
            {
                title: 'EPGs',
                href: '/epgs',
                ported: true,
                icon: CalendarRange,
                tabs: [
                    { title: 'EPGs', href: '/epgs', icon: CalendarClock, ported: true },
                    { title: 'Merged EPGs', href: '/merged-epgs', icon: Merge, ported: true },
                ],
            },
            {
                title: 'Media Servers',
                href: '/media-server-integrations',
                ported: true,
                icon: Server,
                tabs: [
                    { title: 'Media Servers', href: '/media-server-integrations', icon: Server, ported: true },
                    { title: 'AIOStreams Profiles', href: '/media-server-integrations/aiostreams-profiles', icon: SlidersHorizontal, ported: true },
                    { title: 'Sonarr & Radarr', href: '/media-server-integrations/arr', icon: Radar, ported: true },
                    { title: 'Request Content', href: '/media-server-integrations/request-content', icon: Search, ported: true },
                ],
            },
        ],
    },
    {
        title: 'Library',
        icon: Library,
        items: [
            { title: 'Easy Editor', href: '/easy-editor', icon: SquarePen, ported: true },
            {
                title: 'Live TV',
                href: '/channels',
                icon: Tv,
                ported: true,
                tabs: [
                    { title: 'Channels', href: '/channels', icon: Tv, ported: true },
                    { title: 'Groups', href: '/groups', icon: Folders, ported: true },
                ],
            },
            {
                title: 'Movies',
                href: '/vods',
                icon: Film,
                ported: true,
                tabs: [
                    { title: 'Movies', href: '/vods', icon: Film, ported: true },
                    { title: 'Groups', href: '/vod-groups', icon: Folders, ported: true },
                    { title: 'Dynamic Groups', href: '/vod-dynamic-groups', icon: Sparkles, ported: true },
                ],
            },
            {
                title: 'Series',
                href: '/series',
                icon: Clapperboard,
                ported: true,
                tabs: [
                    { title: 'Series', href: '/series', icon: Clapperboard, ported: true },
                    { title: 'Categories', href: '/categories', icon: Tags, ported: true },
                    { title: 'Dynamic Groups', href: '/series-dynamic-groups', icon: Sparkles, ported: true },
                ],
            },
            { title: 'Sports', href: '/sports-games', icon: Trophy, ported: true },
            { title: 'Cached Downloads', href: '/cached-downloads', icon: CloudDownload, ported: true },
            { title: 'Download Queue', href: '/download-queue', icon: Download, ported: true },
        ],
    },
    {
        title: 'Publish',
        icon: Send,
        items: [
            { title: 'Custom Playlists', href: '/custom-playlists', icon: Sparkles, ported: true },
            { title: 'Merged Playlists', href: '/merged-playlists', icon: Merge, ported: true },
            {
                title: 'Playlist Aliases',
                href: '/aliases',
                icon: Link,
                ported: true,
                tabs: [
                    { title: 'Playlist Aliases', href: '/aliases', icon: Link, ported: true },
                    { title: 'Bouquets', href: '/aliases/bouquets', icon: Layers, ported: true },
                ],
            },
            { title: 'Networks', href: '/networks', icon: Rss, ported: true },
            {
                title: 'Access',
                href: '/playlist-auths',
                icon: KeyRound,
                ported: true,
                tabs: [
                    { title: 'Playlist Auths', href: '/playlist-auths', icon: KeyRound, ported: true },
                    { title: 'Playlist Viewers', href: '/playlist-viewers', icon: Users, ported: true },
                ],
            },
            // Admins reach it through Devices
            { title: 'Device Pairing', href: '/devices/pairing', ported: true, icon: QrCode, nonAdminOnly: true },
        ],
    },
    {
        title: 'Guide & DVR',
        icon: CalendarClock,
        items: [
            {
                title: 'Guide Mapping',
                href: '/epg-maps',
                ported: true,
                icon: Network,
                tabs: [
                    { title: 'EPG Maps', href: '/epg-maps', icon: Map, ported: true },
                    { title: 'EPG Channels', href: '/epg-channels', icon: ListVideo, ported: true },
                    { title: 'AED Profiles', href: '/aed-profiles', icon: Trophy, ported: true },
                ],
            },
            {
                title: 'Recordings',
                href: '/dvr-recordings',
                ported: true,
                icon: Video,
                tabs: [
                    { title: 'Recordings', href: '/dvr-recordings', icon: CircleDot, ported: true },
                    { title: 'Recording Rules', href: '/dvr-recording-rules', icon: ListChecks, ported: true },
                    { title: 'Browse Shows', href: '/browse-shows', icon: Search, ported: true },
                ],
            },
        ],
    },
    {
        title: 'Streaming',
        icon: Radio,
        items: [
            { title: 'Stream Monitor', href: '/m3u-proxy-stream-monitor', ported: true, icon: Activity },
            {
                title: 'Stream Profiles',
                href: '/stream-profiles',
                ported: true,
                icon: SlidersHorizontal,
                tabs: [
                    { title: 'Stream Profiles', href: '/stream-profiles', icon: SlidersHorizontal, ported: true },
                    { title: 'Stream File Settings', href: '/stream-file-settings', icon: FileCog, ported: true },
                ],
            },
            {
                title: 'Watch History',
                href: '/watch-history',
                ported: true,
                icon: History,
                tabs: [
                    { title: 'Watch History', href: '/watch-history', icon: History, ported: true },
                    { title: 'Watch Tracking', href: '/watch-history-integrations', icon: Activity, ported: true },
                ],
            },
        ],
    },
    {
        title: 'System',
        icon: Wrench,
        items: [
            {
                title: 'Automation',
                href: '/post-processes',
                ported: true,
                icon: Workflow,
                tabs: [
                    { title: 'Post Processing', href: '/post-processes', icon: Workflow, ported: true },
                    { title: 'Channel Scrubbers', href: '/channel-scrubbers', icon: Eraser, ported: true },
                ],
            },
            { title: 'Assets', href: '/assets', ported: true, icon: Image },
            {
                title: 'Plugins',
                href: '/plugins',
                ported: true,
                icon: Blocks,
                adminOnly: true,
                tabs: [
                    { title: 'Plugins', href: '/plugins', icon: Blocks, ported: true },
                    { title: 'Overview', href: '/plugins-dashboard', icon: LayoutDashboard, ported: true },
                    { title: 'Installs', href: '/plugin-install-reviews', icon: Download, ported: true },
                    { title: 'Create Plugin', href: '/create-plugin', icon: SquarePlus, ported: true },
                ],
            },
            {
                title: 'Logs',
                href: '/log-viewer',
                icon: FileClock,
                tabs: [
                    { title: 'Debug Logs', href: '/log-viewer', icon: ScrollText, ported: true },
                    { title: 'Release Logs', href: '/release-logs', icon: Rocket, ported: true },
                    { title: 'Job Monitor', href: '/queue-monitor/queue-monitors', icon: Activity, ported: true },
                ],
            },
            { title: 'System Health', href: '/system-health', icon: HeartPulse, ported: true },
            { title: 'Backup & Restore', href: '/backups', ported: true, icon: HardDrive, adminOnly: true },
        ],
    },
    {
        title: 'Administration',
        icon: ShieldCheck,
        items: [
            { title: 'Users', href: '/users', ported: true, icon: Users, adminOnly: true, hiddenWithAutoLogin: true },
            {
                title: 'Devices',
                href: '/devices',
                ported: true,
                icon: MonitorSmartphone,
                adminOnly: true,
                tabs: [
                    { title: 'Registered Devices', href: '/devices/registered', icon: MonitorSmartphone, ported: true },
                    { title: 'Device Pairing', href: '/devices/pairing', icon: QrCode, ported: true },
                    { title: 'Settings Profiles', href: '/devices/profiles', icon: Settings2, ported: true },
                    { title: 'Home Screens', href: '/devices/home-screens', icon: LayoutGrid, ported: true },
                ],
            },
            { title: 'Settings', href: '/settings', ported: true, icon: Cog, adminOnly: true },
        ],
    },
];

/** The Settings pages (the old panel's Settings cluster), in its order. */
export const settingsPages: (NavPage & { slug: string })[] = [
    { slug: 'general', title: 'General', href: '/settings/general', ported: true },
    { slug: 'navigation', title: 'Navigation', href: '/settings/navigation', ported: true },
    { slug: 'proxy', title: 'Proxy', href: '/settings/proxy', ported: true },
    { slug: 'tv-app', title: 'TV App', href: '/settings/tv-app', ported: true },
    { slug: 'sync', title: 'Sync Options', href: '/settings/sync', ported: true },
    { slug: 'assets', title: 'Assets', href: '/settings/assets', ported: true },
    { slug: 'backups', title: 'Backups', href: '/settings/backups', ported: true },
    { slug: 'smtp', title: 'SMTP', href: '/settings/smtp', ported: true },
    { slug: 'api', title: 'API', href: '/settings/api', ported: true },
    { slug: 'cache', title: 'Cache', href: '/settings/cache', ported: true },
    { slug: 'integrations', title: 'Integrations', href: '/settings/integrations', ported: true },
    { slug: 'ai-copilot', title: 'AI Copilot', href: '/settings/ai-copilot', ported: true },
    { slug: 'alerts', title: 'Alerts', href: '/settings/alerts', ported: true },
];

/** Pages that belong in the user menu rather than the sidebar. */
export const accountPages: NavPage[] = [
    { title: 'Profile', href: '/profile' },
    { title: 'API Tokens', href: '/personal-access-tokens' },
];

export function isCurrent(url: string, href: string): boolean {
    const path = url.split('?')[0];
    return href === '/' ? path === '/' : path === href || path.startsWith(`${href}/`);
}

/** Whether an entry, or any of its tabs, is the current page. */
export function isActive(url: string, item: NavItem): boolean {
    return [item, ...(item.tabs ?? [])].some((page) => isCurrent(url, page.href));
}

/** A section's key in the stored layout: its title's slug (the untitled top section stays put). */
export function sectionKey(section: NavSection): string {
    return (section.title ?? '')
        .toLowerCase()
        .replace(/[^a-z0-9]+/g, '-')
        .replace(/^-|-$/g, '');
}

/** `list` in the stored `order`, the keys it doesn't name after, in their default order. */
function ordered<T>(list: T[], order: string[] | undefined, key: (entry: T) => string): T[] {
    const at = (entry: T) => {
        const index = order?.indexOf(key(entry)) ?? -1;
        return index === -1 ? Number.MAX_SAFE_INTEGER : index;
    };
    return list
        .map((entry, index) => ({ entry, index }))
        .sort((a, b) => at(a.entry) - at(b.entry) || a.index - b.index)
        .map(({ entry }) => entry);
}

/**
 * The sidebar in Settings > Navigation's order (`admin_nav_layout`), the untitled top section
 * first. With `withHidden` the hidden sections and entries stay in, for the page that edits them
 * and for search, which reaches every page.
 */
export function arrangedNavigation(layout: NavLayout | null | undefined, withHidden = false): NavSection[] {
    const [top, ...rest] = navigation;
    const sections = ordered(rest, layout?.groups.order, sectionKey).filter(
        (section) => withHidden || !layout?.groups.hidden.includes(sectionKey(section)),
    );
    return [top, ...sections].map((section) => {
        const items = layout?.items[sectionKey(section)];
        return {
            ...section,
            items: ordered(section.items, items?.order, (item) => item.href).filter((item) => withHidden || !items?.hidden.includes(item.href)),
        };
    });
}

/**
 * An entry without the tabs the user can't open (`unavailable`, the server's `unavailable_pages`),
 * going to its first tab left, or null when none is.
 */
function availableItem(item: NavItem, unavailable: string[]): NavItem | null {
    if (!item.tabs) {
        return unavailable.includes(item.href) ? null : item;
    }
    const tabs = item.tabs.filter((tab) => !unavailable.includes(tab.href));
    if (tabs.length === 0) {
        return null;
    }
    return { ...item, href: tabs[0].href, ported: tabs[0].ported, tabs };
}

/** The sections and entries a user sees, without the pages they can't open (`unavailable`). */
export function visibleNavigation(
    isAdmin: boolean,
    autoLogin: boolean,
    unavailable: string[],
    layout?: NavLayout | null,
    withHidden = false,
): NavSection[] {
    return arrangedNavigation(layout, withHidden)
        .map((section) => ({
            ...section,
            items: section.items
                .filter((item) => (isAdmin || !item.adminOnly) && !(isAdmin && item.nonAdminOnly) && !(autoLogin && item.hiddenWithAutoLogin))
                .map((item) => availableItem(item, unavailable))
                .filter((item): item is NavItem => item !== null),
        }))
        .filter((section) => section.items.length > 0);
}
