import { Head, router } from '@inertiajs/react';
import { AlertCircle, Check, ChevronDown, Download, Film, Tv, X } from 'lucide-react';
import { useEffect, useState } from 'react';

import { tones } from '@/components/resource/data-table';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { PageHeader } from '@/layouts/app-layout';
import { __, trans_choice } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type PageProps, type QueueGroup, type QueueItem, type Tone } from '@/wayfinder/pages';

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

/** An integration's card, collapsed or not as the user left it. */
function Group({ group }: { group: QueueGroup }) {
    const key = `queue-group-${group.id}`;
    const [open, setOpen] = useState(() => localStorage.getItem(key) !== 'collapsed');
    const toggle = (next: boolean) => {
        setOpen(next);
        localStorage.setItem(key, next ? 'open' : 'collapsed');
    };

    return (
        <Card className="gap-3 py-4">
            <Collapsible open={open} onOpenChange={toggle}>
                <CardHeader className="px-4">
                    <div className="flex items-center justify-between gap-2">
                        <CollapsibleTrigger className="group flex min-w-0 items-center gap-2 text-left">
                            <CardTitle className="truncate">{group.name}</CardTitle>
                            <ChevronDown className="size-4 shrink-0 text-muted-foreground transition-transform group-data-[state=closed]:-rotate-90" />
                        </CollapsibleTrigger>
                        {group.error ? (
                            <Badge variant="secondary" className={tones.danger}>
                                <AlertCircle />
                                {__('Unreachable')}
                            </Badge>
                        ) : (
                            <Badge variant="secondary">{trans_choice(':count item|:count items', group.items.length)}</Badge>
                        )}
                    </div>
                </CardHeader>
                <CollapsibleContent>
                    {!group.error && (
                        <CardContent className="px-4 pt-3">
                            {group.items.length > 0 ? (
                                <div className="divide-y">
                                    {group.items.map((item, index) => (
                                        <Item key={`${item.source}-${item.event_id ?? item.media_request_id ?? index}`} item={item} />
                                    ))}
                                </div>
                            ) : (
                                <p className="text-center text-xs text-muted-foreground">{__('Queue is empty')}</p>
                            )}
                        </CardContent>
                    )}
                </CollapsibleContent>
            </Collapsible>
        </Card>
    );
}

function Column({ title, icon, groups }: { title: string; icon: React.ReactNode; groups: QueueGroup[] }) {
    return (
        <div className="flex flex-col gap-4">
            <div className="flex items-center gap-2">
                {icon}
                <h2 className="text-base font-semibold">{title}</h2>
            </div>
            {groups.map((group) => (
                <Group key={group.id} group={group} />
            ))}
        </div>
    );
}

export default function DownloadQueue({ title, groups }: PageProps<'download-queue/Index'>) {
    useEffect(() => {
        const timer = setInterval(() => {
            if (document.visibilityState === 'visible') {
                router.reload({ only: ['groups'] });
            }
        }, POLL_SECONDS * 1000);
        return () => clearInterval(timer);
    }, []);

    const sonarr = groups.filter((group) => group.type === 'sonarr');
    const radarr = groups.filter((group) => group.type === 'radarr');
    const sideBySide = sonarr.length > 0 && radarr.length > 0;

    return (
        <>
            <Head title={title} />
            <PageHeader title={title} />
            <div className="grid gap-4 p-4">
                <p className="text-sm text-muted-foreground">
                    {__('Live status of active downloads across all your Sonarr and Radarr servers. Refreshes every 10 seconds.')}
                </p>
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
                    <div className={cn('grid grid-cols-1 gap-6', sideBySide && 'lg:grid-cols-2')}>
                        {sonarr.length > 0 && <Column title={__('Sonarr - TV Shows')} icon={<Tv className="size-5" />} groups={sonarr} />}
                        {radarr.length > 0 && <Column title={__('Radarr - Movies')} icon={<Film className="size-5" />} groups={radarr} />}
                    </div>
                )}
            </div>
        </>
    );
}
