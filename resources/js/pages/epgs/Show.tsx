import { Head, router } from '@inertiajs/react';
import { CircleCheck, CircleX } from 'lucide-react';
import { useEffect } from 'react';

import { EpgViewer } from '@/components/epg-viewer';
import { HeaderActions } from '@/components/resource/action-button';
import { tones } from '@/components/resource/data-table';
import { Badge } from '@/components/ui/badge';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** A labeled progress bar (the editor's `ImportProgress`). */
export function ProgressBar({ label, value }: { label: string; value: number }) {
    const percent = Math.max(0, Math.min(100, value));
    return (
        <div className="grid gap-1.5">
            <div className="flex items-center justify-between text-sm">
                <span className="font-medium">{__(label)}</span>
                <span className="text-muted-foreground tabular-nums">{percent.toFixed(1)}%</span>
            </div>
            <div className="h-2 overflow-hidden rounded-full bg-muted">
                <div className="h-full rounded-full bg-primary transition-all" style={{ width: `${percent}%` }} />
            </div>
        </div>
    );
}

export function Entry({ label, children }: { label: React.ReactNode; children: React.ReactNode }) {
    return (
        <div className="grid gap-1">
            <dt className="text-sm text-muted-foreground">{typeof label === 'string' ? __(label) : label}</dt>
            <dd className="text-sm font-medium">{children}</dd>
        </div>
    );
}

/** An EPG's view page, and a merged EPG's (`merged-epgs/Show`), which adds its sources. */
export default function Show({ epg, actions, viewer }: PageProps<'epgs/Show'>) {
    // While it syncs, the progress (and the header's actions) follow along
    useEffect(() => {
        if (!epg.processing) {
            return;
        }
        const timer = setInterval(() => {
            if (document.visibilityState === 'visible') {
                router.reload({ only: ['epg', 'actions'] });
            }
        }, 5000);
        return () => clearInterval(timer);
    }, [epg.processing]);

    return (
        <>
            <Head title={epg.name} />
            <PageHeader title={epg.name} actions={<HeaderActions actions={actions} />} />
            <div className="grid gap-4 p-4">
                {epg.processing && (
                    <Card>
                        <CardContent className="grid gap-4">
                            <ProgressBar label="Sync Progress" value={epg.progress} />
                            {epg.sd_progress !== null && epg.sd_progress !== undefined && (
                                <ProgressBar label="Schedules Direct Progress" value={epg.sd_progress} />
                            )}
                            <ProgressBar label="Cache Progress" value={epg.cache_progress} />
                        </CardContent>
                    </Card>
                )}
                <Card>
                    <CardHeader>
                        <CardTitle>{epg.sources ? __('Merged EPG Information') : __('EPG Information')}</CardTitle>
                    </CardHeader>
                    <CardContent>
                        <dl className="grid gap-4 sm:grid-cols-2 lg:grid-cols-3">
                            <Entry label="Name">{epg.name}</Entry>
                            <Entry label="Status">
                                <Badge variant="secondary">{__(epg.status)}</Badge>
                            </Entry>
                            <Entry label="Last Synced">{epg.synced ?? __('Never')}</Entry>
                            {epg.sources ? (
                                <>
                                    <Entry label="Sources Cached">
                                        <Badge
                                            variant="secondary"
                                            className={
                                                epg.sources.cached === 0
                                                    ? tones.danger
                                                    : epg.sources.cached === epg.sources.total
                                                      ? tones.success
                                                      : tones.warning
                                            }
                                        >
                                            {epg.sources.cached}/{epg.sources.total}
                                        </Badge>
                                    </Entry>
                                    <Entry label="Source EPGs">{epg.sources.total.toLocaleString()}</Entry>
                                </>
                            ) : (
                                <Entry label="Cached">
                                    {epg.is_cached ? (
                                        <CircleCheck className="size-5 text-primary" aria-label={__('Yes')} />
                                    ) : (
                                        <CircleX className="size-5 text-destructive" aria-label={__('No')} />
                                    )}
                                </Entry>
                            )}
                            <Entry label="Total Channels">{epg.channel_count.toLocaleString()}</Entry>
                            <Entry label="Total Programmes">{epg.programme_count.toLocaleString()}</Entry>
                            {!epg.sources && epg.cache_meta.length > 0 && (
                                <Entry label="Cache Metadata">
                                    <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-0.5 font-normal">
                                        {epg.cache_meta.map(([key, value]) => (
                                            <div key={key} className="contents">
                                                <dt className="text-muted-foreground">{key}</dt>
                                                <dd>{value ?? '-'}</dd>
                                            </div>
                                        ))}
                                    </dl>
                                </Entry>
                            )}
                        </dl>
                    </CardContent>
                </Card>
                <EpgViewer viewer={viewer} />
            </div>
        </>
    );
}
