import { Head, Link } from '@inertiajs/react';
import {
    ArrowUpCircle,
    CircleCheck,
    Clock,
    Clapperboard,
    Download,
    ExternalLink,
    Film,
    Inbox,
    type LucideIcon,
    ListVideo,
    Radio,
    RefreshCw,
    Settings,
    ShieldAlert,
    Tv,
    VideoOff,
} from 'lucide-react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type AttentionItem, type EditorVersion, type PageProps, type TvVersion } from '@/wayfinder/pages';

const statIcons: Record<string, LucideIcon> = {
    sources: ListVideo,
    live: Radio,
    vod: Film,
    series: Clapperboard,
    epgs: Tv,
};

const attentionIcons: Record<string, LucideIcon> = {
    syncs: RefreshCw,
    recordings: VideoOff,
    stale: Clock,
    requests: Inbox,
    plugins: ShieldAlert,
};

/** The dashboard: the user's content at a glance, what needs a look, and the versions. */
export default function Dashboard({ stats, attention, editor, tv }: PageProps<'Dashboard'>) {
    return (
        <>
            <Head title={__('Dashboard')} />
            <PageHeader title={__('Dashboard')} />
            <div className="grid gap-4 p-4">
                <Card className="py-0">
                    <div className="grid grid-cols-2 divide-y sm:grid-cols-5 sm:divide-x sm:divide-y-0">
                        {stats.map((stat) => {
                            const Icon = statIcons[stat.key] ?? ListVideo;
                            return (
                                <Link
                                    key={stat.key}
                                    href={stat.url}
                                    className="group flex flex-col gap-1 p-4 transition-colors first:rounded-t-xl hover:bg-muted/50 sm:first:rounded-l-xl sm:first:rounded-tr-none sm:last:rounded-r-xl"
                                >
                                    <span className="flex items-center gap-2 text-sm text-muted-foreground">
                                        <Icon className="size-4" />
                                        {stat.label}
                                    </span>
                                    <span className="text-2xl font-semibold tabular-nums">{stat.value.toLocaleString()}</span>
                                </Link>
                            );
                        })}
                    </div>
                </Card>
                <div className={cn('grid gap-4', attention && 'lg:grid-cols-2')}>
                    {attention && <Attention items={attention} />}
                    <Versions editor={editor} tv={tv} />
                </div>
            </div>
        </>
    );
}

/** What needs a look, or a quiet all-clear. */
function Attention({ items }: { items: AttentionItem[] }) {
    return (
        <Card>
            <CardHeader>
                <CardTitle className="text-base">{__('Status')}</CardTitle>
            </CardHeader>
            <CardContent>
                {items.length === 0 ? (
                    <p className="flex items-center gap-2 text-sm text-muted-foreground">
                        <CircleCheck className="size-4 text-emerald-500" />
                        {__('Everything looks good.')}
                    </p>
                ) : (
                    <ul className="-mx-2 grid gap-1">
                        {items.map((item) => {
                            const Icon = attentionIcons[item.key] ?? ShieldAlert;
                            return (
                                <li key={item.key}>
                                    <Link
                                        href={item.url}
                                        className="flex items-center gap-3 rounded-md px-2 py-1.5 text-sm transition-colors hover:bg-muted/50"
                                    >
                                        <Icon className={cn('size-4 shrink-0', item.tone === 'danger' ? 'text-destructive' : 'text-amber-500')} />
                                        {item.label}
                                    </Link>
                                </li>
                            );
                        })}
                    </ul>
                )}
            </CardContent>
        </Card>
    );
}

/** The editor's version (admins) and the M3U TV app's, each with where to go next. */
function Versions({ editor, tv }: { editor: EditorVersion | null; tv: TvVersion }) {
    return (
        <Card>
            <CardHeader>
                <CardTitle className="text-base">{__('Versions')}</CardTitle>
            </CardHeader>
            <CardContent className="grid gap-4">
                {editor && (
                    <VersionRow
                        icon={<img src="/logo.svg" alt="" className="size-5" />}
                        name={__('M3U Editor')}
                        detail={[`v${editor.installed}`, editor.branch].filter(Boolean).join(' · ')}
                        status={
                            editor.update_available ? (
                                <Badge>
                                    <ArrowUpCircle />
                                    {__(':version available', { version: `v${editor.latest}` })}
                                </Badge>
                            ) : editor.latest ? (
                                <Badge variant="secondary">
                                    <CircleCheck />
                                    {__('Up to date')}
                                </Badge>
                            ) : null
                        }
                        actions={
                            <Button variant="ghost" size="sm" asChild>
                                <Link href={editor.releases_url}>{__('Release notes')}</Link>
                            </Button>
                        }
                    />
                )}
                <VersionRow
                    icon={<Tv className="size-5 text-muted-foreground" />}
                    name={__('M3U TV')}
                    detail={tv.latest ? __('Latest version: :version', { version: `v${tv.latest}` }) : __('Desktop, mobile and TV apps')}
                    actions={
                        <>
                            {tv.settings_url && (
                                <Button variant="ghost" size="icon" className="size-8" asChild>
                                    <Link href={tv.settings_url} aria-label={__('Settings')}>
                                        <Settings />
                                    </Link>
                                </Button>
                            )}
                            <Button variant="outline" size="sm" asChild>
                                <a href={tv.download_url} target="_blank" rel="noreferrer">
                                    <Download />
                                    {__('Get the app')}
                                    <ExternalLink className="text-muted-foreground" />
                                </a>
                            </Button>
                        </>
                    }
                />
            </CardContent>
        </Card>
    );
}

function VersionRow({
    icon,
    name,
    detail,
    status,
    actions,
}: {
    icon: React.ReactNode;
    name: string;
    detail: string;
    status?: React.ReactNode;
    actions: React.ReactNode;
}) {
    return (
        <div className="flex flex-wrap items-center gap-3">
            <div className="flex size-9 shrink-0 items-center justify-center rounded-lg border bg-muted/40">{icon}</div>
            <div className="min-w-0 flex-1">
                <div className="flex flex-wrap items-center gap-2 text-sm font-medium">
                    {name}
                    {status}
                </div>
                <p className="truncate text-xs text-muted-foreground">{detail}</p>
            </div>
            <div className="flex items-center gap-1">{actions}</div>
        </div>
    );
}
