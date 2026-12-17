import { Head, router } from '@inertiajs/react';
import { Check, Minus, X } from 'lucide-react';
import { useEffect } from 'react';

import { HeaderActions } from '@/components/resource/action-button';
import { StatCards } from '@/components/resource/stats';
import { Badge } from '@/components/ui/badge';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { Spinner } from '@/components/ui/spinner';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type PageProps } from '@/wayfinder/pages';

type Phase = PageProps<'playlists/SyncRun'>['timeline'][number];

/** Each phase's color, in turn: its segment of the time bar and its own share bar. */
const colors = ['bg-sky-500', 'bg-violet-500', 'bg-amber-500', 'bg-emerald-500', 'bg-rose-500', 'bg-indigo-500', 'bg-teal-500', 'bg-fuchsia-500'];

/** A phase's marker on the timeline, on a solid disc so the line behind it doesn't show through. */
function Marker({ status }: { status: string }) {
    return (
        <div className="relative z-10 size-7 shrink-0 rounded-full bg-card">
            <MarkerTint status={status} />
        </div>
    );
}

/** The marker's tinted face for the phase's status. */
function MarkerTint({ status }: { status: string }) {
    const base = 'flex size-7 items-center justify-center rounded-full';
    switch (status) {
        case 'completed':
            return (
                <div className={cn(base, 'bg-emerald-500/15 text-emerald-600 dark:text-emerald-400')}>
                    <Check className="size-3.5" />
                </div>
            );
        case 'running':
            return (
                <div className={cn(base, 'bg-amber-500/15 text-amber-600 dark:text-amber-400')}>
                    <Spinner className="size-3.5" />
                </div>
            );
        case 'failed':
            return (
                <div className={cn(base, 'bg-destructive/15 text-destructive')}>
                    <X className="size-3.5" />
                </div>
            );
        case 'skipped':
            return (
                <div className={cn(base, 'bg-muted text-muted-foreground')}>
                    <Minus className="size-3.5" />
                </div>
            );
        default:
            return (
                <div className={cn(base, 'bg-muted')}>
                    <div className="size-2 rounded-full bg-muted-foreground/40" />
                </div>
            );
    }
}

/** A phase's status, shown only when it isn't simply done. */
function StatusBadge({ status }: { status: string }) {
    if (status === 'completed') {
        return null;
    }
    const label = __(status.charAt(0).toUpperCase() + status.slice(1));
    if (status === 'failed') {
        return <Badge variant="destructive">{label}</Badge>;
    }
    if (status === 'running') {
        return (
            <Badge variant="outline" className="border-amber-500/40 text-amber-600 dark:text-amber-400">
                {label}
            </Badge>
        );
    }
    return <Badge variant="secondary">{label}</Badge>;
}

/** The run's time split by phase: a segment per phase that took any time, sized by its share. */
function TimeBar({ phases, total }: { phases: Phase[]; total: number }) {
    return (
        <div className="flex h-2.5 w-full gap-0.5 overflow-hidden rounded-full bg-muted">
            {phases.map((phase, index) =>
                phase.seconds ? (
                    <Tooltip key={phase.phase}>
                        <TooltipTrigger asChild>
                            <div
                                className={cn('h-full first:rounded-l-full last:rounded-r-full', colors[index % colors.length])}
                                style={{ width: `${(phase.seconds / total) * 100}%` }}
                            />
                        </TooltipTrigger>
                        <TooltipContent>
                            {phase.label}: {phase.duration}
                        </TooltipContent>
                    </Tooltip>
                ) : null,
            )}
        </div>
    );
}

/** One phase: its marker, the line to the next one, its label and status, and how long it took. */
function PhaseItem({ phase, index, total, last }: { phase: Phase; index: number; total: number; last: boolean }) {
    const muted = phase.status === 'pending' || phase.status === 'skipped';
    const share = total > 0 && phase.seconds ? (phase.seconds / total) * 100 : 0;
    return (
        <li className={cn('relative', !last && 'pb-3')}>
            {!last ? (
                <span
                    aria-hidden
                    className={cn('absolute top-7 left-3.5 -ml-px h-full w-0.5', phase.status === 'completed' ? 'bg-emerald-500/30' : 'bg-border')}
                />
            ) : null}
            <div className="relative flex items-center gap-3">
                <Marker status={phase.status} />
                <span aria-hidden className={cn('size-2 shrink-0 rounded-full', share > 0 ? colors[index % colors.length] : 'bg-transparent')} />
                <div className="flex min-w-0 flex-1 items-center gap-2">
                    <span className={cn('truncate text-sm font-medium', muted && 'text-muted-foreground')}>{phase.label}</span>
                    <StatusBadge status={phase.status} />
                </div>
                <div className="hidden h-1.5 w-40 overflow-hidden rounded-full bg-muted sm:block">
                    {share > 0 ? (
                        <div className={cn('h-full rounded-full', colors[index % colors.length])} style={{ width: `${Math.max(share, 2)}%` }} />
                    ) : null}
                </div>
                <span className="w-16 shrink-0 text-right text-sm text-muted-foreground tabular-nums">
                    {phase.duration ??
                        (phase.status === 'running' ? <span className="text-amber-600 dark:text-amber-400">{__('Running...')}</span> : '-')}
                </span>
            </div>
        </li>
    );
}

/** A sync run's page (`ViewSyncRun`): its summary cards and phase timeline, reloaded while it runs. */
export default function SyncRun({ title, breadcrumbs, actions, stats, timeline, running }: PageProps<'playlists/SyncRun'>) {
    useEffect(() => {
        if (!running) {
            return;
        }
        const timer = window.setInterval(() => router.reload({ only: ['stats', 'timeline', 'running'] }), 5000);
        return () => window.clearInterval(timer);
    }, [running]);

    // Only Import planned while it runs: the post-import phases aren't resolved yet
    const resolving = running && timeline.length === 1 && timeline[0].phase === 'import' && timeline[0].status === 'running';
    const total = timeline.reduce((sum, phase) => sum + (phase.seconds ?? 0), 0);

    return (
        <>
            <Head title={title} />
            <PageHeader title={title} breadcrumbs={breadcrumbs} actions={<HeaderActions actions={actions} />} />
            <div className="grid gap-4 p-4">
                <StatCards stats={stats} />
                <Card>
                    <CardHeader>
                        <CardTitle>{__('Phase Timeline')}</CardTitle>
                        {total > 0 ? <CardDescription>{__('Where the time went')}</CardDescription> : null}
                    </CardHeader>
                    <CardContent className="grid gap-6">
                        {total > 0 ? <TimeBar phases={timeline} total={total} /> : null}
                        {timeline.length === 0 ? (
                            <p className="text-sm text-muted-foreground">{__('No phases recorded.')}</p>
                        ) : (
                            <ul>
                                {timeline.map((phase, index) => (
                                    <PhaseItem
                                        key={phase.phase}
                                        phase={phase}
                                        index={index}
                                        total={total}
                                        last={index === timeline.length - 1 && !resolving}
                                    />
                                ))}
                                {resolving ? (
                                    <PhaseItem
                                        phase={{
                                            phase: 'post_processing',
                                            label: __('Post-processing'),
                                            status: 'pending',
                                            duration: null,
                                            seconds: null,
                                        }}
                                        index={timeline.length}
                                        total={total}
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
