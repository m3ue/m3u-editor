import { Head, Link, usePage } from '@inertiajs/react';
import {
    ArrowUpCircle,
    ArrowUpRight,
    BookOpen,
    CalendarRange,
    Activity,
    CircleCheck,
    CircleAlert,
    Clock,
    Clapperboard,
    Download,
    Film,
    Inbox,
    type LucideIcon,
    ListVideo,
    NotebookText,
    RefreshCw,
    Settings,
    ShieldAlert,
    Tv,
    VideoOff,
} from 'lucide-react';
import { useEffect, useState } from 'react';

import { DashboardCharts } from '@/components/dashboard-charts';
import { SignalFlow, signalHalo } from '@/components/signal-flow';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type AttentionItem, type EditorVersion, type PageProps, type ProxyStatus, type TvVersion } from '@/wayfinder/pages';

/** Each stat's icon, its tinted chip, and (light mode) a wash of its color across the card. */
const statStyles: Record<string, { icon: LucideIcon; tint: string; wash: string }> = {
    sources: { icon: ListVideo, tint: 'bg-sky-500 text-white dark:bg-sky-500/10 dark:text-sky-500', wash: 'from-sky-500/10' },
    live: { icon: Tv, tint: 'bg-rose-500 text-white dark:bg-rose-500/10 dark:text-rose-500', wash: 'from-rose-500/10' },
    vod: { icon: Film, tint: 'bg-violet-500 text-white dark:bg-violet-500/10 dark:text-violet-500', wash: 'from-violet-500/10' },
    series: { icon: Clapperboard, tint: 'bg-amber-500 text-white dark:bg-amber-500/10 dark:text-amber-500', wash: 'from-amber-500/12' },
    epgs: { icon: CalendarRange, tint: 'bg-emerald-500 text-white dark:bg-emerald-500/10 dark:text-emerald-500', wash: 'from-emerald-500/10' },
};

const attentionIcons: Record<string, LucideIcon> = {
    syncs: RefreshCw,
    recordings: VideoOff,
    stale: Clock,
    requests: Inbox,
    plugins: ShieldAlert,
};

/** The dashboard: a greeting with what needs a look, the user's content at a glance, the apps' versions, and their activity. */
export default function Dashboard({ stats, charts, attention, apps, checked_apps }: PageProps<'Dashboard'>) {
    const { user } = usePage().props;
    const { editor, proxy, tv } = checked_apps ?? apps;

    return (
        <>
            <Head title={__('Dashboard')} />
            <PageHeader title={__('Dashboard')} />
            <div className="grid gap-6 p-4 md:p-6">
                <div className="relative isolate overflow-hidden rounded-2xl border bg-card shadow-sm dark:shadow-none">
                    <SignalFlow className="opacity-90" />
                    <div className="relative flex min-h-18 flex-wrap items-center justify-between gap-x-6 gap-y-3 px-6 py-4 text-foreground dark:text-white">
                        <h2 className={cn('text-xl font-semibold tracking-tight', signalHalo)}>{greeting(user?.name ?? '')}</h2>
                        {attention && (
                            <div className={signalHalo}>
                                <Attention items={attention} />
                            </div>
                        )}
                    </div>
                </div>
                <div className="grid grid-cols-2 gap-3 sm:grid-cols-3 lg:grid-cols-5">
                    {stats.map((stat) => {
                        const style = statStyles[stat.key] ?? statStyles.sources;
                        const Icon = style.icon;
                        return (
                            <Link
                                key={stat.key}
                                href={stat.url}
                                className={cn(
                                    // In the two columns of a phone, an odd last card spans both rather than leaving a gap, laid out in a row
                                    'group spotlight flex flex-col gap-4 rounded-2xl border bg-card bg-gradient-to-br to-transparent to-60% p-4 shadow-sm max-sm:odd:last:col-span-2 max-sm:odd:last:flex-row max-sm:odd:last:items-center dark:bg-none dark:shadow-none',
                                    style.wash,
                                )}
                            >
                                <div className="flex items-center justify-between">
                                    <span className={cn('flex size-9 items-center justify-center rounded-xl shadow-sm dark:shadow-none', style.tint)}>
                                        <Icon className="size-4.5" />
                                    </span>
                                    <ArrowUpRight className="size-4 text-muted-foreground opacity-0 transition-opacity group-hover:opacity-100" />
                                </div>
                                <div>
                                    <div className="text-3xl font-semibold tracking-tight tabular-nums">{stat.value.toLocaleString()}</div>
                                    <div className="text-sm text-muted-foreground">{stat.label}</div>
                                </div>
                            </Link>
                        );
                    })}
                </div>
                <div className={cn('grid gap-3', (editor || proxy) && 'md:grid-cols-2', editor && proxy && 'xl:grid-cols-3')}>
                    {editor && <EditorTile editor={editor} />}
                    {proxy && <ProxyTile proxy={proxy} />}
                    <TvTile tv={tv} />
                </div>
                <DashboardCharts charts={charts} />
            </div>
        </>
    );
}

function greeting(name: string) {
    const hour = new Date().getHours();
    if (hour < 12) return __('Good morning, :name', { name });
    if (hour < 18) return __('Good afternoon, :name', { name });
    return __('Good evening, :name', { name });
}

/** What needs a look as small pills, or a quiet all-clear. */
function Attention({ items }: { items: AttentionItem[] }) {
    if (items.length === 0) {
        return (
            <span className="flex w-fit items-center gap-2 rounded-full border border-black/10 bg-white/70 px-3 py-1.5 text-xs text-muted-foreground backdrop-blur-sm dark:border-white/10 dark:bg-white/5 dark:text-white/70">
                <span className="size-2 rounded-full bg-emerald-500 shadow-[0_0_8px] shadow-emerald-500/60" />
                {__('Everything looks good.')}
            </span>
        );
    }

    return (
        <div className="flex flex-wrap justify-end gap-2">
            {items.map((item) => {
                const Icon = attentionIcons[item.key] ?? ShieldAlert;
                return (
                    <Link
                        key={item.key}
                        href={item.url}
                        className={cn(
                            'flex items-center gap-2 rounded-full border px-3 py-1.5 text-xs transition-colors',
                            item.tone === 'danger'
                                ? 'border-red-500/30 bg-red-500/10 text-red-700 hover:bg-red-500/15 dark:text-red-400'
                                : 'border-amber-500/30 bg-amber-500/10 text-amber-700 hover:bg-amber-500/15 dark:text-amber-400',
                        )}
                    >
                        <Icon className="size-3.5" />
                        {item.label}
                    </Link>
                );
            })}
        </div>
    );
}

/** The editor: its installed version and branch, whether an update is out, its release notes and its docs. */
function EditorTile({ editor }: { editor: EditorVersion }) {
    return (
        <AppTile
            glow="var(--m3u-gradient)"
            logo="/logo.svg"
            name={__('M3U Editor')}
            version={`v${editor.installed}`}
            detail={editor.branch}
            status={
                editor.update_available ? (
                    <Badge>
                        <ArrowUpCircle />
                        {__(':version available', { version: `v${editor.latest}` })}
                    </Badge>
                ) : editor.latest ? (
                    <Badge variant="secondary">
                        <CircleCheck className="text-emerald-500" />
                        {__('Up to date')}
                    </Badge>
                ) : null
            }
        >
            <Button variant="outline" size="sm" asChild>
                <Link href={editor.releases_url}>
                    <NotebookText />
                    {__('Release notes')}
                </Link>
            </Button>
            <Button variant="ghost" size="sm" asChild>
                <a href={editor.docs_url} target="_blank" rel="noreferrer">
                    <BookOpen />
                    {__('Documentation')}
                </a>
            </Button>
        </AppTile>
    );
}

/** How often the proxy card checks the proxy again, while the page is visible. */
const PROXY_POLL_MS = 10_000;

/** The page's proxy status, kept current by polling `/dashboard/proxy` while the tab is visible. */
function useLiveProxy(initial: ProxyStatus): ProxyStatus {
    const [proxy, setProxy] = useState(initial);
    useEffect(() => setProxy(initial), [initial]);
    useEffect(() => {
        let cancelled = false;
        const check = () => {
            if (document.visibilityState !== 'visible') {
                return;
            }
            fetch('/dashboard/proxy', { headers: { Accept: 'application/json' } })
                .then((response) => (response.ok ? response.json() : null))
                .then((status: ProxyStatus | null) => !cancelled && status && setProxy(status))
                .catch(() => undefined);
        };
        const timer = window.setInterval(check, PROXY_POLL_MS);
        document.addEventListener('visibilitychange', check);
        return () => {
            cancelled = true;
            window.clearInterval(timer);
            document.removeEventListener('visibilitychange', check);
        };
    }, []);
    return proxy;
}

/** The m3u-proxy: whether it answers, its version, what it's streaming now, and its monitor and settings. */
function ProxyTile({ proxy: initial }: { proxy: ProxyStatus }) {
    const proxy = useLiveProxy(initial);
    return (
        <AppTile
            glow="linear-gradient(135deg, #22c55e 0%, #0ea5e9 100%)"
            logo="/m3u-proxy-logo.svg"
            name={__('M3U Proxy')}
            version={proxy.installed ? `v${proxy.installed}` : null}
            detail={proxy.mode === 'external' ? __('External') : __('Embedded')}
            status={
                !proxy.online ? (
                    <Badge variant="destructive">
                        <CircleAlert />
                        {__('Unreachable')}
                    </Badge>
                ) : proxy.update_available ? (
                    <Badge>
                        <ArrowUpCircle />
                        {__(':version available', { version: `v${proxy.latest}` })}
                    </Badge>
                ) : (
                    <Badge variant="secondary">
                        <span className="size-2 rounded-full bg-emerald-500 shadow-[0_0_6px] shadow-emerald-500/60" />
                        {__('Online')}
                    </Badge>
                )
            }
            stats={
                proxy.online
                    ? [
                          { label: __('Streams'), value: (proxy.active_streams ?? 0).toLocaleString() },
                          { label: __('Clients'), value: (proxy.active_clients ?? 0).toLocaleString() },
                          { label: __('Uptime'), value: proxy.uptime_seconds != null ? uptime(proxy.uptime_seconds) : '-' },
                      ]
                    : undefined
            }
        >
            <Button variant="outline" size="sm" asChild>
                <Link href={proxy.monitor_url}>
                    <Activity />
                    {__('Stream Monitor')}
                </Link>
            </Button>
            <Button variant="ghost" size="sm" asChild>
                <Link href={proxy.settings_url}>
                    <Settings />
                    {__('Settings')}
                </Link>
            </Button>
        </AppTile>
    );
}

/** A compact uptime: days and hours, hours and minutes, or minutes. */
function uptime(seconds: number) {
    const days = Math.floor(seconds / 86400);
    const hours = Math.floor((seconds % 86400) / 3600);
    const minutes = Math.floor((seconds % 3600) / 60);
    if (days > 0) return `${days}d ${hours}h`;
    if (hours > 0) return `${hours}h ${minutes}m`;
    return `${minutes}m`;
}

/** M3U TV: its latest release, where to get it, and (admins) its settings. */
function TvTile({ tv }: { tv: TvVersion }) {
    return (
        <AppTile
            glow="linear-gradient(135deg, #ff2d55 0%, #ff3b30 100%)"
            logo="/m3u-tv-logo.png"
            name={__('M3U TV')}
            version={tv.latest ? `v${tv.latest}` : null}
            detail={__('Desktop, mobile and TV apps')}
        >
            <Button variant="outline" size="sm" asChild>
                <a href={tv.download_url} target="_blank" rel="noreferrer">
                    <Download />
                    {__('Get the app')}
                </a>
            </Button>
            {tv.settings_url && (
                <Button variant="ghost" size="sm" asChild>
                    <Link href={tv.settings_url}>
                        <Settings />
                        {__('Settings')}
                    </Link>
                </Button>
            )}
        </AppTile>
    );
}

/** An app's card: its logo over a soft glow of its colors, name, version and status, and its actions. */
function AppTile({
    glow,
    logo,
    name,
    version,
    detail,
    status,
    stats,
    children,
}: {
    glow: string;
    logo: string;
    name: string;
    version: string | null;
    detail?: string | null;
    status?: React.ReactNode;
    /** Small figures between the heading and the actions. */
    stats?: { label: string; value: string }[];
    children: React.ReactNode;
}) {
    return (
        <div className="spotlight rounded-2xl border bg-card p-5 shadow-sm dark:shadow-none">
            <div aria-hidden className="pointer-events-none absolute inset-0 -z-10 overflow-hidden rounded-[inherit]">
                <div className="absolute -top-24 -right-16 size-64 rounded-full opacity-35 blur-3xl dark:opacity-20" style={{ background: glow }} />
                {/* Light mode: the app's colors as a band along the top, so the card reads as its own */}
                <div className="absolute inset-x-0 top-0 h-1 dark:hidden" style={{ background: glow }} />
            </div>
            <div className="relative flex items-start gap-4">
                <img src={logo} alt="" className="size-12 shrink-0 rounded-xl shadow-md dark:shadow-none" />
                <div className="min-w-0 flex-1">
                    <div className="flex flex-wrap items-center gap-2">
                        <span className="font-semibold">{name}</span>
                        {status}
                    </div>
                    <div className="mt-0.5 flex flex-wrap items-baseline gap-x-2 text-sm text-muted-foreground">
                        {version && <span className="font-mono text-foreground/80">{version}</span>}
                        {detail && <span className="truncate">{detail}</span>}
                    </div>
                </div>
            </div>
            {stats && (
                <dl className="relative mt-4 grid grid-cols-3 gap-2">
                    {stats.map((stat) => (
                        <div key={stat.label} className="rounded-xl border bg-background/40 px-3 py-2">
                            <dt className="text-xs text-muted-foreground">{stat.label}</dt>
                            <dd className="font-semibold tabular-nums">{stat.value}</dd>
                        </div>
                    ))}
                </dl>
            )}
            <div className="relative mt-5 flex flex-wrap items-center gap-2">{children}</div>
        </div>
    );
}
