import { Head, usePage } from '@inertiajs/react';
import { Inbox, SearchX, X } from 'lucide-react';
import { useCallback, useEffect, useState } from 'react';

import { tones } from '@/components/resource/data-table';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { fetchJson } from '@/lib/http';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { badge, bars } from '@/pages/download-queue/Index';
import { RequestContent as RequestContentBody } from '@/pages/request-content/Index';
import { type GuestShell, type PageProps } from '@/wayfinder/pages';

/** A request as `my-requests` answers it (`GuestRequest`). */
interface GuestRequest {
    id: number;
    title: string;
    status: string;
    integration_name: string | null;
    requested: string;
    episode: string | null;
    progress: number;
    quality: string | null;
    protocol: string | null;
    size: number;
    time_left: string | null;
    formatted_size: string;
    can_dismiss: boolean;
}

const POLL_SECONDS = 10;
const PROGRESS = ['downloading', 'queued', 'paused', 'importing'];

/** Request Content (`GuestRequestContent`): the Playlist Auth's own requests, and the search. */
export default function RequestContent({ playlist, servers, tmdb, tracks_requests }: PageProps<'guest/RequestContent'>) {
    const { shell } = usePage<{ shell: GuestShell }>().props;
    const base = `/playlist/v/${shell.uuid}/request-content`;
    const [requests, setRequests] = useState<GuestRequest[] | null>(null);

    const load = useCallback(() => {
        fetchJson(`${base}/my-requests`)
            .then(async (response) => response.ok && setRequests((await response.json()) as GuestRequest[]))
            .catch(() => undefined);
    }, [base]);

    useEffect(() => {
        if (!tracks_requests) {
            return;
        }
        load();
        const timer = window.setInterval(load, POLL_SECONDS * 1000);
        return () => window.clearInterval(timer);
    }, [tracks_requests, load]);

    async function dismiss(id: number) {
        await fetchJson(`${base}/my-requests/${id}`, { method: 'DELETE' }).catch(() => null);
        load();
    }

    return (
        <>
            <Head title={__('Request Content')} />
            <div className="grid gap-4">
                {tracks_requests ? (
                    <Card>
                        <CardHeader>
                            <CardTitle>{__('My Requests')}</CardTitle>
                            <CardDescription>{__('Track the status and download progress of your content requests.')}</CardDescription>
                        </CardHeader>
                        <CardContent>
                            {requests !== null && requests.length === 0 ? (
                                <div className="flex flex-col items-center justify-center py-8 text-center">
                                    <Inbox className="size-10 text-muted-foreground/50" />
                                    <p className="mt-2 text-sm text-muted-foreground">
                                        {__('No requests yet. Use the search below to request content.')}
                                    </p>
                                </div>
                            ) : (
                                <div className="divide-y">
                                    {(requests ?? []).map((item) => (
                                        <RequestRow key={item.id} item={item} onDismiss={() => dismiss(item.id)} />
                                    ))}
                                </div>
                            )}
                        </CardContent>
                    </Card>
                ) : null}
                {servers > 0 ? (
                    <Card>
                        <CardHeader>
                            <CardTitle>{__('Search & Request')}</CardTitle>
                            <CardDescription>{__('Request TV shows or movies to be added to :playlist.', { playlist })}</CardDescription>
                        </CardHeader>
                        <CardContent>
                            <RequestContentBody base={base} tmdb={tmdb} onRequested={tracks_requests ? load : undefined} />
                        </CardContent>
                    </Card>
                ) : (
                    <Card>
                        <CardContent className="flex flex-col items-center justify-center py-12 text-center">
                            <SearchX className="size-12 text-muted-foreground/50" />
                            <h4 className="mt-2 text-sm font-medium">{__('No content request integration is configured for this playlist')}</h4>
                            <p className="mt-1 text-xs text-muted-foreground">
                                {__('Ask the playlist owner to enable Sonarr or Radarr for guest requests.')}
                            </p>
                        </CardContent>
                    </Card>
                )}
            </div>
        </>
    );
}

function RequestRow({ item, onDismiss }: { item: GuestRequest; onDismiss: () => void }) {
    const [tone, label] = badge(item.status);
    const progress = PROGRESS.includes(item.status);
    return (
        <div className="py-3 first:pt-0 last:pb-0">
            <div className="flex items-start justify-between gap-3">
                <p className="min-w-0 flex-1 truncate text-sm font-medium">{item.title}</p>
                <div className="flex shrink-0 items-center gap-1">
                    <Badge variant="secondary" className={tones[tone]}>
                        {__(label)}
                    </Badge>
                    {item.can_dismiss ? (
                        <Tooltip>
                            <TooltipTrigger asChild>
                                <Button variant="ghost" size="icon-sm" aria-label={__('Dismiss')} onClick={onDismiss}>
                                    <X />
                                </Button>
                            </TooltipTrigger>
                            <TooltipContent>{__('Dismiss')}</TooltipContent>
                        </Tooltip>
                    ) : null}
                </div>
            </div>
            {item.episode ? <p className="mt-0.5 truncate text-xs text-muted-foreground">{item.episode}</p> : null}
            <div className="mt-1 flex items-center gap-3 text-xs text-muted-foreground">
                {item.quality ? <span className="font-medium">{item.quality}</span> : null}
                {item.protocol ? (
                    <span className="tracking-wide uppercase">
                        {item.protocol === 'usenet' ? 'NZB' : item.protocol.charAt(0).toUpperCase() + item.protocol.slice(1)}
                    </span>
                ) : null}
                {progress && item.size > 0 ? <span>{item.formatted_size}</span> : null}
                {progress && item.time_left ? (
                    <>
                        <span>&middot;</span>
                        <span>
                            {item.time_left} {__('left')}
                        </span>
                    </>
                ) : null}
                {progress ? (
                    <span className="ml-auto font-medium text-foreground">{item.progress}%</span>
                ) : (
                    <span className="ml-auto">
                        {item.integration_name} &middot; {item.requested}
                    </span>
                )}
            </div>
            {progress ? (
                <div className="mt-1.5 h-1.5 w-full overflow-hidden rounded-full bg-muted">
                    <div className={cn('h-1.5 rounded-full transition-all duration-500', bars[tone])} style={{ width: `${item.progress}%` }} />
                </div>
            ) : null}
        </div>
    );
}
