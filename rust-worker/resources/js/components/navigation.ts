import {
    Activity,
    Blocks,
    Cable,
    CalendarClock,
    CalendarRange,
    Clapperboard,
    CloudDownload,
    Cog,
    Download,
    FileClock,
    Film,
    HardDrive,
    HeartPulse,
    History,
    Image,
    KeyRound,
    LayoutDashboard,
    Library,
    Link,
    ListVideo,
    type LucideIcon,
    Merge,
    MonitorSmartphone,
    Network,
    QrCode,
    Radio,
    Rss,
    Send,
    Server,
    ShieldCheck,
    SlidersHorizontal,
    Sparkles,
    SquarePen,
    Trophy,
    Tv,
    Users,
    Video,
    Workflow,
    Wrench,
} from 'lucide-react';

/** A page. `ported` pages are built; the rest show that they aren't available yet. */
export type NavPage = {
    /** The label, also the translation key. */
    title: string;
    href: string;
    ported?: boolean;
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
                    { title: 'EPGs', href: '/epgs', ported: true },
                    { title: 'Merged EPGs', href: '/merged-epgs', ported: true },
                ],
            },
            { title: 'Media Servers', href: '/media-server-integrations', ported: true, icon: Server },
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
                    { title: 'Channels', href: '/channels', ported: true },
                    { title: 'Groups', href: '/groups', ported: true },
                ],
            },
            {
                title: 'Movies',
                href: '/vods',
                icon: Film,
                ported: true,
                tabs: [
                    { title: 'Movies', href: '/vods', ported: true },
                    { title: 'Groups', href: '/vod-groups', ported: true },
                    { title: 'Dynamic Groups', href: '/vod-dynamic-groups', ported: true },
                ],
            },
            {
                title: 'Series',
                href: '/series',
                icon: Clapperboard,
                ported: true,
                tabs: [
                    { title: 'Series', href: '/series', ported: true },
                    { title: 'Categories', href: '/categories', ported: true },
                    { title: 'Dynamic Groups', href: '/series-dynamic-groups', ported: true },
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
            { title: 'Playlist Aliases', href: '/aliases', icon: Link, ported: true },
            { title: 'Networks', href: '/networks', icon: Rss, ported: true },
            {
                title: 'Access',
                href: '/playlist-auths',
                icon: KeyRound,
                ported: true,
                tabs: [
                    { title: 'Playlist Auths', href: '/playlist-auths', ported: true },
                    { title: 'Playlist Viewers', href: '/playlist-viewers', ported: true },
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
                    { title: 'EPG Maps', href: '/epg-maps', ported: true },
                    { title: 'EPG Channels', href: '/epg-channels', ported: true },
                    { title: 'AED Profiles', href: '/aed-profiles', ported: true },
                ],
            },
            {
                title: 'Recordings',
                href: '/dvr-recordings',
                ported: true,
                icon: Video,
                tabs: [
                    { title: 'Recordings', href: '/dvr-recordings', ported: true },
                    { title: 'Recording Rules', href: '/dvr-recording-rules', ported: true },
                    { title: 'Browse Shows', href: '/browse-shows', ported: true },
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
                    { title: 'Stream Profiles', href: '/stream-profiles', ported: true },
                    { title: 'Stream File Settings', href: '/stream-file-settings', ported: true },
                ],
            },
            {
                title: 'Watch History',
                href: '/watch-history',
                ported: true,
                icon: History,
                tabs: [
                    { title: 'Watch History', href: '/watch-history', ported: true },
                    { title: 'Watch Tracking', href: '/watch-history-integrations', ported: true },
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
                    { title: 'Post Processing', href: '/post-processes', ported: true },
                    { title: 'Channel Scrubbers', href: '/channel-scrubbers', ported: true },
                ],
            },
            { title: 'Assets', href: '/assets', ported: true, icon: Image },
            {
                title: 'Plugins',
                href: '/plugins-dashboard',
                icon: Blocks,
                adminOnly: true,
                tabs: [
                    { title: 'Overview', href: '/plugins-dashboard' },
                    { title: 'Plugins', href: '/plugins' },
                    { title: 'Installs', href: '/plugin-install-reviews' },
                    { title: 'Create Plugin', href: '/create-plugin' },
                ],
            },
            {
                title: 'Logs',
                href: '/log-viewer',
                icon: FileClock,
                tabs: [
                    { title: 'Debug Logs', href: '/log-viewer', ported: true },
                    { title: 'Job Monitor', href: '/queue-monitor/queue-monitors', ported: true },
                    { title: 'Release Logs', href: '/release-logs', ported: true },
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
                    { title: 'Registered Devices', href: '/devices/registered', ported: true },
                    { title: 'Device Pairing', href: '/devices/pairing', ported: true },
                    { title: 'Settings Profiles', href: '/devices/profiles', ported: true },
                    { title: 'Home Screens', href: '/devices/home-screens', ported: true },
                ],
            },
            { title: 'Settings', href: '/settings', ported: true, icon: Cog, adminOnly: true },
        ],
    },
];

/** The Settings pages (the old panel's Settings cluster), in its order. */
export const settingsPages: (NavPage & { slug: string })[] = [
    { slug: 'general', title: 'General', href: '/settings/general', ported: true },
    { slug: 'navigation', title: 'Navigation', href: '/settings/navigation' },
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

/** The sections and entries a user sees. */
export function visibleNavigation(isAdmin: boolean, autoLogin: boolean): NavSection[] {
    return navigation
        .map((section) => ({
            ...section,
            items: section.items.filter(
                (item) =>
                    (isAdmin || !item.adminOnly) &&
                    !(isAdmin && item.nonAdminOnly) &&
                    !(autoLogin && item.hiddenWithAutoLogin),
            ),
        }))
        .filter((section) => section.items.length > 0);
}
