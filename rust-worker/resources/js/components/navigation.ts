import {
    Blocks,
    Clapperboard,
    Film,
    LayoutDashboard,
    ListVideo,
    type LucideIcon,
    Network,
    Radio,
    ServerCog,
    Settings,
    Tv,
    Video,
    Wrench,
} from 'lucide-react';

export type NavItem = {
    /** The panel's label, also the translation key. */
    title: string;
    href: string;
    /** Served by this app; the others are still the panel's (a full page load to /prev). */
    ported?: boolean;
};

export type NavGroup = {
    title: string;
    icon: LucideIcon;
    adminOnly?: boolean;
    items: NavItem[];
};

export const dashboard: NavItem & { icon: LucideIcon } = { title: 'Dashboard', href: '/', ported: true, icon: LayoutDashboard };

/** The panel's navigation (`AdminPanelProvider`), group by group. */
export const navigation: NavGroup[] = [
    {
        title: 'Playlist',
        icon: ListVideo,
        items: [
            { title: 'Playlists', href: '/playlists' },
            { title: 'Custom Playlists', href: '/custom-playlists' },
            { title: 'Merged Playlists', href: '/merged-playlists' },
            { title: 'Playlist Aliases', href: '/aliases' },
            { title: 'Playlist Viewers', href: '/playlist-viewers' },
            { title: 'Playlist Auths', href: '/playlist-auths' },
            { title: 'Stream File Settings', href: '/stream-file-settings' },
            { title: 'Channel Scrubbers', href: '/channel-scrubbers' },
            { title: 'Cached Downloads', href: '/cached-downloads' },
        ],
    },
    {
        title: 'Live Channels',
        icon: Tv,
        items: [
            { title: 'Groups', href: '/groups' },
            { title: 'Channels', href: '/channels' },
        ],
    },
    {
        title: 'VOD Channels',
        icon: Film,
        items: [
            { title: 'Groups', href: '/vod-groups' },
            { title: 'Dynamic Groups', href: '/vod-dynamic-groups' },
            { title: 'Channels', href: '/vods' },
        ],
    },
    {
        title: 'Series',
        icon: Clapperboard,
        items: [
            { title: 'Categories', href: '/categories' },
            { title: 'Dynamic Groups', href: '/series-dynamic-groups' },
            { title: 'Series', href: '/series' },
        ],
    },
    {
        title: 'EPG',
        icon: Radio,
        items: [
            { title: 'EPGs', href: '/epgs' },
            { title: 'Merged EPGs', href: '/merged-epgs' },
            { title: 'EPG Channels', href: '/epg-channels' },
            { title: 'EPG Maps', href: '/epg-maps' },
            { title: 'AED Profiles', href: '/aed-profiles' },
        ],
    },
    {
        title: 'DVR',
        icon: Video,
        items: [
            { title: 'Recordings', href: '/dvr-recordings' },
            { title: 'Recording Rules', href: '/dvr-recording-rules' },
            { title: 'Browse Shows', href: '/browse-shows' },
        ],
    },
    {
        title: 'Proxy',
        icon: Network,
        items: [
            { title: 'Stream Profiles', href: '/stream-profiles' },
            { title: 'Stream Monitor', href: '/m3u-proxy-stream-monitor' },
            { title: 'Watch History', href: '/watch-history' },
        ],
    },
    {
        title: 'Integrations',
        icon: ServerCog,
        items: [
            { title: 'Media Servers', href: '/media-server-integrations' },
            { title: 'Watch Tracking', href: '/watch-history-integrations' },
            { title: 'Networks', href: '/networks' },
        ],
    },
    {
        title: 'Plugins',
        icon: Blocks,
        adminOnly: true,
        items: [
            { title: 'Overview', href: '/plugins-dashboard' },
            { title: 'Plugins', href: '/plugins' },
            { title: 'Installs', href: '/plugin-install-reviews' },
            { title: 'Create Plugin', href: '/create-plugin' },
        ],
    },
    {
        title: 'Tools',
        icon: Wrench,
        items: [
            { title: 'API Tokens', href: '/personal-access-tokens' },
            { title: 'Assets', href: '/assets' },
            { title: 'Post Processing', href: '/post-processes' },
            { title: 'Debug Logs', href: '/log-viewer' },
            { title: 'Release Logs', href: '/release-logs' },
            { title: 'System Health', href: '/system-health' },
            { title: 'Backup & Restore', href: '/backups' },
            { title: 'Job Monitor', href: '/queue-monitor/queue-monitors' },
        ],
    },
    {
        title: 'Administration',
        icon: Settings,
        adminOnly: true,
        items: [
            { title: 'Users', href: '/users' },
            { title: 'Devices', href: '/devices' },
            { title: 'Settings', href: '/settings' },
        ],
    },
];
