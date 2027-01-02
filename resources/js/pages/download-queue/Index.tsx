import { Head, router } from '@inertiajs/react';
import { AlertCircle, Check, Download, Film, Plus, Tv, X } from 'lucide-react';
import { useEffect, useState } from 'react';

import { HeaderIconButton } from '@/components/resource/action-button';
import { tones } from '@/components/resource/data-table';
import { StatCards } from '@/components/resource/stats';
import { ScrollTabsList } from '@/components/scroll-tabs-list';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { Tabs, TabsContent, TabsTrigger } from '@/components/ui/tabs';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { PageHeader } from '@/layouts/app-layout';
import { __, trans_choice } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type PageProps, type QueueGroup, type QueueItem, type Stat, type Tone } from '@/wayfinder/pages';

const POLL_SECONDS = 10;

/** `statusBadge()`: a status's tone and label. */
const badges: Record<string, [Tone, string]> = {
    pending_approval: ['warning', 'Pending Approval'],
    approved: ['success', 'Approved'],
    rejected: ['danger', 'Rejected'],
    monitored: ['gray', 'Monitored'],
    grabbing: ['warning', 'Grabbing'],
    downloading: ['primary', 'Downloading'],
    import_pending: ['warning', 'Import Pending'],
    importing: ['primary', 'Importing'],
    imported: ['success', 'Imported'],
    manual_required: ['danger', 'Manual Required'],
    queued: ['warning', 'Queued'],
    paused: ['gray', 'Paused'],
    completed: ['success', 'Completed'],
    failed: ['danger', 'Failed'],
    error: ['danger', 'Failed'],
};

export const bars: Record<Tone, string> = {
    gray: 'bg-muted-foreground/50',
    primary: 'bg-primary',
    info: 'bg-sky-500',
    success: 'bg-emerald-500',
    warning: 'bg-amber-500',
    danger: 'bg-destructive',
};

export function badge(status: string): [Tone, string] {
    const known = badges[status.toLowerCase()];
    return known ?? ['gray', status.charAt(0).toUpperCase() + status.slice(1)];
}

function IconButton({ label, onClick, className, children }: { label: string; onClick: () => void; className?: string; children: React.ReactNode }) {
    return (
        <Tooltip>
            <TooltipTrigger asChild>
                <Button variant="ghost" size="icon-sm" className={className} aria-label={label} onClick={onClick}>
                    {children}
                </Button>
            </TooltipTrigger>
            <TooltipContent>{label}</TooltipContent>
        </Tooltip>
    );
}

function Item({ item }: { item: QueueItem }) {
    const [tone, label] = badge(item.status || 'unknown');
    const showProgress = ['downloading', 'queued', 'paused', 'importing'].includes(item.status);
    const options = { preserveScroll: true, only: ['groups'] };

    return (
        <div className="py-3 first:pt-0 last:pb-0">
            <div className="flex items-start justify-between gap-3">
                <p className="min-w-0 flex-1 truncate text-sm font-medium">{item.title || __('Unknown')}</p>
                <div className="flex shrink-0 items-center gap-1">
                    <Badge variant="secondary" className={tones[tone]}>
                        {__(label)}
                    </Badge>
                    {item.source === 'media_request' && item.media_request_id !== null ? (
                        <>
                            <IconButton
                                label={__('Approve')}
                                className="text-emerald-600 dark:text-emerald-400"
                                onClick={() => router.post(`/download-queue/requests/${item.media_request_id}/approve`, {}, options)}
                            >
                                <Check />
                            </IconButton>
                            <IconButton
                                label={__('Reject')}
                                className="text-destructive"
                                onClick={() => router.post(`/download-queue/requests/${item.media_request_id}/reject`, {}, options)}
                            >
                                <X />
                            </IconButton>
                        </>
                    ) : (
                        item.can_dismiss &&
                        item.event_id !== null && (
                            <IconButton label={__('Dismiss')} onClick={() => router.delete(`/download-queue/events/${item.event_id}`, options)}>
                                <X />
                            </IconButton>
                        )
                    )}
                </div>
            </div>

            {item.episode && <p className="mt-0.5 truncate text-xs text-muted-foreground">{item.episode}</p>}

            <div className="mt-1 flex items-center gap-3 text-xs text-muted-foreground">
                {item.quality && <span className="font-medium text-foreground/80">{item.quality}</span>}
                {item.protocol && (
                    <span className="tracking-wide uppercase opacity-70">
                        {item.protocol === 'usenet' ? 'NZB' : item.protocol.charAt(0).toUpperCase() + item.protocol.slice(1)}
                    </span>
                )}
                {showProgress && item.size > 0 && <span>{item.formatted_size}</span>}
                {showProgress && item.time_left && (
                    <>
                        <span>·</span>
                        <span>
                            {item.time_left} {__('left')}
                        </span>
                    </>
                )}
                {showProgress ? (
                    <span className="ml-auto font-medium text-foreground">{item.progress}%</span>
                ) : (
                    item.last_event && <span className="ml-auto opacity-70">{item.last_event}</span>
                )}
            </div>

            {item.source === 'media_request' && item.requested_by ? (
                <p className="mt-0.5 truncate text-xs text-muted-foreground/70">{__('Requested by: :name', { name: item.requested_by })}</p>
            ) : (
                item.indexer && <p className="mt-0.5 truncate text-xs text-muted-foreground/70">{item.indexer}</p>
            )}

            {showProgress && (
                <div className="mt-1.5 h-1.5 w-full overflow-hidden rounded-full bg-muted">
                    <div className={cn('h-1.5 rounded-full transition-all duration-500', bars[tone])} style={{ width: `${item.progress}%` }} />
                </div>
            )}
        </div>
    );
}

/** An integration's card: its name and kind, how many items it has, and its queue. */
function Group({ group }: { group: QueueGroup }) {
    const Icon = group.type === 'sonarr' ? Tv : Film;

    return (
        <Card className="gap-3 py-4">
            <CardHeader className="px-4">
                <div className="flex items-center justify-between gap-2">
                    <div className="flex min-w-0 items-center gap-3">
                        <span className="flex size-8 shrink-0 items-center justify-center rounded-lg bg-muted text-muted-foreground">
                            <Icon className="size-4" />
                        </span>
                        <span className="grid min-w-0">
                            <CardTitle className="truncate">{group.name}</CardTitle>
                            <span className="text-xs text-muted-foreground">{group.type === 'sonarr' ? 'Sonarr' : 'Radarr'}</span>
                        </span>
                    </div>
                    {group.error ? (
                        <Badge variant="secondary" className={tones.danger}>
                            <AlertCircle />
                            {__('Unreachable')}
                        </Badge>
                    ) : (
                        <Badge variant="secondary">{trans_choice(group.items.length, ':count item', ':count items')}</Badge>
                    )}
                </div>
            </CardHeader>
            {(!group.error || group.items.length > 0) && (
                <CardContent className="px-4 pt-3">
                    {group.items.length > 0 ? (
                        <div className="divide-y">
                            {group.items.map((item, index) => (
                                <Item key={`${item.source}-${item.event_id ?? item.media_request_id ?? index}`} item={item} />
                            ))}
                        </div>
                    ) : (
                        <div className="flex flex-col items-center gap-2 py-6 text-center text-muted-foreground">
                            <Download className="size-6 opacity-60" />
                            <p className="text-xs">{__('Queue is empty')}</p>
                        </div>
                    )}
                </CardContent>
            )}
        </Card>
    );
}

/** The servers' cards, two across on wide screens when there's more than one. */
function Groups({ groups }: { groups: QueueGroup[] }) {
    return (
        <div className={cn('grid grid-cols-1 items-start gap-4', groups.length > 1 && 'lg:grid-cols-2')}>
            {groups.map((group) => (
                <Group key={group.id} group={group} />
            ))}
        </div>
    );
}

const ACTIVE = ['grabbing', 'downloading', 'importing'];
const WAITING = ['queued', 'paused', 'import_pending', 'monitored'];
const TROUBLE = ['failed', 'error', 'manual_required'];

/** The queue at a glance: what's moving, waiting, awaiting approval and needing a look. */
function queueStats(groups: QueueGroup[]): Stat[] {
    const items = groups.flatMap((group) => group.items);
    const counting = (statuses: string[]) => String(items.filter((item) => statuses.includes(item.status.toLowerCase())).length);
    const unreachable = groups.filter((group) => group.error).length;
    return [
        { label: __('Downloading'), value: counting(ACTIVE), description: __('Downloading or importing'), icon: 'download' },
        { label: __('Queued'), value: counting(WAITING), description: __('Waiting to download'), icon: 'clock' },
        { label: __('Pending Approval'), value: counting(['pending_approval']), description: __('Requests to review'), icon: 'hand' },
        {
            label: __('Needs Attention'),
            value: String(Number(counting(TROUBLE)) + unreachable),
            description: __('Failed or unreachable'),
            icon: 'triangle-alert',
        },
    ];
}

const TAB_KEY = 'download-queue-tab';

export default function DownloadQueue({ title, groups }: PageProps<'download-queue/Index'>) {
    useEffect(() => {
        const timer = setInterval(() => {
            if (document.visibilityState === 'visible') {
                router.reload({ only: ['groups'] });
            }
        }, POLL_SECONDS * 1000);
        return () => clearInterval(timer);
    }, []);
    const [tab, setTab] = useState(() => localStorage.getItem(TAB_KEY) ?? 'all');
    const pick = (next: string) => {
        setTab(next);
        localStorage.setItem(TAB_KEY, next);
    };

    const sonarr = groups.filter((group) => group.type === 'sonarr');
    const radarr = groups.filter((group) => group.type === 'radarr');
    const tabs = [
        { name: 'all', label: __('All'), groups: [...sonarr, ...radarr] },
        { name: 'tv', label: __('TV Shows'), groups: sonarr },
        { name: 'movies', label: __('Movies'), groups: radarr },
    ];
    const itemCount = (list: QueueGroup[]) => list.reduce((sum, group) => sum + group.items.length, 0);

    return (
        <>
            <Head title={title} />
            <PageHeader
                title={title}
                description={__('Live status of active downloads across all your Sonarr and Radarr servers. Refreshes every 10 seconds.')}
                actions={
                    <HeaderIconButton label={__('Request Content')} href="/media-server-integrations/request-content" variant="default">
                        <Plus />
                    </HeaderIconButton>
                }
            />
            <div className="grid gap-4 p-4">
                {sonarr.length === 0 && radarr.length === 0 ? (
                    <Card>
                        <CardContent className="flex flex-col items-center gap-2 py-10 text-center">
                            <Download className="size-8 text-muted-foreground" />
                            <p className="font-medium">{__('No integrations configured')}</p>
                            <p className="text-sm text-muted-foreground">
                                {__('Enable a Sonarr or Radarr integration to monitor its download queue here.')}
                            </p>
                        </CardContent>
                    </Card>
                ) : (
                    <>
                        <StatCards stats={queueStats(groups)} />
                        {sonarr.length > 0 && radarr.length > 0 ? (
                            <Tabs value={tabs.some((each) => each.name === tab) ? tab : 'all'} onValueChange={pick} className="gap-4">
                                <ScrollTabsList>
                                    {tabs.map((each) => (
                                        <TabsTrigger key={each.name} value={each.name} className="h-8 flex-none">
                                            {each.label}
                                            <Badge className="h-4 min-w-4 px-1 py-0 tabular-nums">{itemCount(each.groups).toLocaleString()}</Badge>
                                        </TabsTrigger>
                                    ))}
                                </ScrollTabsList>
                                {tabs.map((each) => (
                                    <TabsContent key={each.name} value={each.name}>
                                        <Groups groups={each.groups} />
                                    </TabsContent>
                                ))}
                            </Tabs>
                        ) : (
                            <Groups groups={groups} />
                        )}
                    </>
                )}
            </div>
        </>
    );
}
