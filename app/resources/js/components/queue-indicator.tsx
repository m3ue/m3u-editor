import { Link, usePage } from '@inertiajs/react';
import { CircleCheck, Layers } from 'lucide-react';
import { useEffect, useState } from 'react';

import { index as jobMonitor, indicator } from '@/actions/app/http/handlers/ui/tools/queue_monitor';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { ActivitySpinner } from '@/components/ui/spinner';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';

interface QueueJob {
    id: string;
    name: string;
    human_name: string;
    queue: string;
}

interface Snapshot {
    running: number;
    queued: number;
    running_jobs: QueueJob[];
    upcoming: QueueJob[];
    degraded: boolean;
}

const idle: Snapshot = { running: 0, queued: 0, running_jobs: [], upcoming: [], degraded: false };

/** The snapshot, polled every five seconds while the tab is shown. */
function useSnapshot(): { snapshot: Snapshot; loading: boolean } {
    const [snapshot, setSnapshot] = useState<Snapshot>(idle);
    const [loading, setLoading] = useState(true);

    useEffect(() => {
        let active = true;
        const refresh = async () => {
            try {
                const response = await fetch(indicator.url(), { headers: { Accept: 'application/json' } });
                if (!response.ok) {
                    throw new Error();
                }
                const data: Snapshot = await response.json();
                if (active) {
                    setSnapshot(data);
                }
            } catch {
                if (active) {
                    setSnapshot({ ...idle, degraded: true });
                }
            } finally {
                if (active) {
                    setLoading(false);
                }
            }
        };
        void refresh();
        // Skip polls while the tab is hidden and catch up as soon as it's shown again
        const timer = setInterval(() => document.hidden || void refresh(), 5000);
        const onVisibilityChange = () => document.hidden || void refresh();
        document.addEventListener('visibilitychange', onVisibilityChange);
        return () => {
            active = false;
            clearInterval(timer);
            document.removeEventListener('visibilitychange', onVisibilityChange);
        };
    }, []);

    return { snapshot, loading };
}

/** A job's name and queue. */
function JobRow({ job, running }: { job: QueueJob; running?: boolean }) {
    return (
        <div className="flex items-center justify-between gap-2 py-0.5 text-xs">
            <div className="flex min-w-0 items-center gap-1.5">
                {running && <ActivitySpinner className="size-3 shrink-0 text-primary" />}
                <span className={cn('truncate', running ? 'font-medium' : 'text-muted-foreground')}>
                    {job.human_name || job.name || __('Unknown job')}
                </span>
            </div>
            <Badge variant="secondary" className="shrink-0 px-1 py-0 text-[10px]">
                {job.queue || 'default'}
            </Badge>
        </div>
    );
}

function Heading({ children }: { children: string }) {
    return <p className="mb-1.5 text-xs font-semibold tracking-wide text-muted-foreground uppercase">{children}</p>;
}

/** The live queue button floating in the corner (admins, while "Show queue indicator" is on): what's running and waiting. */
export function QueueIndicator() {
    const { queue_indicator } = usePage().props;

    if (!queue_indicator) {
        return null;
    }

    return <Indicator />;
}

function Indicator() {
    const { snapshot, loading } = useSnapshot();
    const total = snapshot.running + snapshot.queued;
    const active = total > 0;

    return (
        <Popover>
            <PopoverTrigger asChild>
                <Button
                    variant="outline"
                    size="icon"
                    className={cn(
                        'fixed right-4 bottom-4 z-40 size-10 rounded-full bg-background/80 shadow-md backdrop-blur',
                        active ? 'text-foreground' : 'text-muted-foreground',
                    )}
                    title={active ? __(':running running, :queued queued', { running: snapshot.running, queued: snapshot.queued }) : __('Queue idle')}
                    aria-label={__('Queue')}
                >
                    {snapshot.running > 0 && !loading ? <ActivitySpinner className="size-4" /> : <Layers className="size-4" />}
                    {active && (
                        <Badge className="absolute -top-1 -right-1 h-5 min-w-5 rounded-full px-1 text-[10px] tabular-nums">
                            {total > 99 ? '99+' : total}
                        </Badge>
                    )}
                </Button>
            </PopoverTrigger>
            <PopoverContent side="top" align="end" className="w-80 p-0">
                <div className="flex items-center justify-between border-b px-4 py-2.5 text-xs">
                    <span className="font-semibold">{__('Queue')}</span>
                    <span className="text-muted-foreground">
                        {snapshot.running} {__('running')} · {snapshot.queued} {__('queued')}
                    </span>
                </div>
                <div className="max-h-80 divide-y overflow-y-auto">
                    {snapshot.running_jobs.length > 0 && (
                        <div className="px-4 py-2">
                            <Heading>{__('Running')}</Heading>
                            {snapshot.running_jobs.map((job) => (
                                <JobRow key={job.id} job={job} running />
                            ))}
                        </div>
                    )}
                    {snapshot.upcoming.length > 0 && (
                        <div className="px-4 py-2">
                            <Heading>{__('Pending')}</Heading>
                            {snapshot.upcoming.map((job) => (
                                <JobRow key={job.id} job={job} />
                            ))}
                        </div>
                    )}
                    {!active && !snapshot.degraded && (
                        <div className="px-4 py-6 text-center">
                            <CircleCheck className="mx-auto mb-1 size-6 text-emerald-500" />
                            <p className="text-xs text-muted-foreground">{__('Queue is idle')}</p>
                        </div>
                    )}
                    {snapshot.degraded && <div className="px-4 py-4 text-center text-xs text-muted-foreground">{__('Queue data unavailable')}</div>}
                </div>
                <div className="border-t px-4 py-2">
                    <Link href={jobMonitor.url()} className="text-xs font-medium text-primary hover:underline">
                        {__('View job history →')}
                    </Link>
                </div>
            </PopoverContent>
        </Popover>
    );
}
