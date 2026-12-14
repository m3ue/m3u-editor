import { Head, router } from '@inertiajs/react';
import { Check, Minus, X } from 'lucide-react';
import { useEffect } from 'react';

import { HeaderActions } from '@/components/resource/action-button';
import { DetailList } from '@/components/resource/details';
import { Badge } from '@/components/ui/badge';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { Spinner } from '@/components/ui/spinner';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type PageProps } from '@/wayfinder/pages';

type Phase = PageProps<'playlists/SyncRun'>['timeline'][number];

/** A phase's marker on the timeline. */
function Marker({ status }: { status: string }) {
    const base = 'relative z-10 flex size-8 shrink-0 items-center justify-center rounded-full';
    switch (status) {
        case 'completed':
            return (
                <div className={cn(base, 'bg-emerald-500/15 text-emerald-600 dark:text-emerald-400')}>
                    <Check className="size-4" />
                </div>
            );
        case 'running':
            return (
                <div className={cn(base, 'bg-amber-500/15 text-amber-600 dark:text-amber-400')}>
                    <Spinner className="size-4" />
                </div>
            );
        case 'failed':
            return (
                <div className={cn(base, 'bg-destructive/15 text-destructive')}>
                    <X className="size-4" />
                </div>
            );
        case 'skipped':
            return (
                <div className={cn(base, 'bg-muted text-muted-foreground')}>
                    <Minus className="size-4" />
                </div>
            );
        default:
            return (
                <div className={cn(base, 'bg-muted')}>
                    <div className="size-2.5 rounded-full bg-muted-foreground/40" />
                </div>
            );
    }
}

function statusVariant(status: string): 'default' | 'secondary' | 'destructive' | 'outline' {
    if (status === 'completed') {
        return 'default';
    }
    if (status === 'failed') {
        return 'destructive';
    }
    return status === 'running' ? 'outline' : 'secondary';
}

/** One phase: its marker, the line to the next one, its label, duration and status. */
function PhaseItem({ phase, last }: { phase: Phase; last: boolean }) {
    const muted = phase.status === 'pending' || phase.status === 'skipped';
    return (
        <li className={cn('relative', !last && 'pb-6')}>
            {!last ? (
                <span
                    aria-hidden
                    className={cn('absolute top-8 left-4 -ml-px h-full w-0.5', phase.status === 'completed' ? 'bg-emerald-500/30' : 'bg-border')}
                />
            ) : null}
            <div className="relative flex gap-4">
                <Marker status={phase.status} />
                <div className="flex min-w-0 flex-1 items-center justify-between gap-4 pt-0.5">
                    <div className="min-w-0">
                        <p className={cn('text-sm leading-6 font-medium', muted && 'text-muted-foreground')}>{phase.label}</p>
                        {phase.duration ? (
                            <p className="text-xs leading-5 text-muted-foreground">{phase.duration}</p>
                        ) : phase.status === 'running' ? (
                            <p className="text-xs leading-5 text-amber-600 dark:text-amber-400">{__('Running...')}</p>
                        ) : null}
                    </div>
                    <Badge variant={statusVariant(phase.status)} className="capitalize">
                        {__(phase.status.charAt(0).toUpperCase() + phase.status.slice(1))}
                    </Badge>
                </div>
            </div>
        </li>
    );
}

/** A sync run's page (`ViewSyncRun`): its summary and phase timeline, reloaded while it runs. */
export default function SyncRun({ title, breadcrumbs, actions, details, timeline, running }: PageProps<'playlists/SyncRun'>) {
    useEffect(() => {
        if (!running) {
            return;
        }
        const timer = window.setInterval(() => router.reload({ only: ['details', 'timeline', 'running'] }), 5000);
        return () => window.clearInterval(timer);
    }, [running]);

    // Only Import planned while it runs: the post-import phases aren't resolved yet
    const resolving = running && timeline.length === 1 && timeline[0].phase === 'import' && timeline[0].status === 'running';

    return (
        <>
            <Head title={title} />
            <PageHeader title={title} breadcrumbs={breadcrumbs} actions={<HeaderActions actions={actions} />} />
            <div className="grid gap-4 p-4">
                <Card>
                    <CardHeader>
                        <CardTitle>{__('Run Summary')}</CardTitle>
                    </CardHeader>
                    <CardContent>
                        <DetailList details={details} columns={3} />
                    </CardContent>
                </Card>
                <Card>
                    <CardHeader>
                        <CardTitle>{__('Phase Timeline')}</CardTitle>
                    </CardHeader>
                    <CardContent>
                        {timeline.length === 0 ? (
                            <p className="text-sm text-muted-foreground">{__('No phases recorded.')}</p>
                        ) : (
                            <ul>
                                {timeline.map((phase, index) => (
                                    <PhaseItem key={phase.phase} phase={phase} last={index === timeline.length - 1 && !resolving} />
                                ))}
                                {resolving ? (
                                    <PhaseItem
                                        phase={{
                                            phase: 'post_processing',
                                            label: __('Post-processing'),
                                            status: 'pending',
                                            duration: __('Resolving phases...'),
                                        }}
                                        last
                                    />
                                ) : null}
                            </ul>
                        )}
                    </CardContent>
                </Card>
            </div>
        </>
    );
}
