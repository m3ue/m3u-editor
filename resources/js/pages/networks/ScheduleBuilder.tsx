import { Head, Link } from '@inertiajs/react';
import {
    ArrowLeft,
    Check,
    ChevronDown,
    ChevronLeft,
    ChevronRight,
    ChevronUp,
    Copy,
    Film,
    GripVertical,
    Info,
    ListVideo,
    MapPin,
    PlusCircle,
    RefreshCw,
    Trash2,
    X,
    XCircle,
} from 'lucide-react';
import { type DragEvent, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { toast } from 'sonner';

import {
    AlertDialog,
    AlertDialogAction,
    AlertDialogCancel,
    AlertDialogContent,
    AlertDialogDescription,
    AlertDialogFooter,
    AlertDialogHeader,
    AlertDialogTitle,
} from '@/components/ui/alert-dialog';
import { HeaderIconButton } from '@/components/resource/action-button';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { Checkbox } from '@/components/ui/checkbox';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Spinner } from '@/components/ui/spinner';
import { PageHeader } from '@/layouts/app-layout';
import { fetchJson } from '@/lib/http';
import { __, trans_choice } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type PageProps } from '@/wayfinder/pages';

/** A programme of the day (`manual_schedule::Programme`). */
interface Programme {
    id: number;
    title: string;
    description: string | null;
    image: string | null;
    start_time: string;
    end_time: string;
    duration_seconds: number;
    contentable_type: string;
    contentable_id: number;
    sort_order: number;
    pinned_start_time: string | null;
    is_pinned: boolean;
    start_hour: number;
    start_minute: number;
    end_hour: number;
    end_minute: number;
}

/** A movie or episode of the media pool (`manual_schedule::PoolItem`). */
interface PoolItem {
    id: number;
    type: 'movie' | 'episode';
    contentable_type: string;
    contentable_id: number;
    title: string;
    duration_seconds: number;
    duration_display: string;
    image: string | null;
}

interface MediaPool {
    items: PoolItem[];
    has_more: boolean;
}

interface NowPlaying {
    status: 'playing' | 'gap' | 'empty';
    title: string | null;
    end_time: string | null;
    next_title: string | null;
    next_start: string | null;
}

/** What a change answers (`schedule_builder::Outcome`). */
interface Outcome {
    success: boolean;
    programmes: Programme[] | null;
    toast: { type: 'success' | 'warning' | 'info' | 'danger'; message: string } | null;
}

/** A local date as `Y-m-d`. */
function formatDate(date: Date): string {
    const month = String(date.getMonth() + 1).padStart(2, '0');
    const day = String(date.getDate()).padStart(2, '0');
    return `${date.getFullYear()}-${month}-${day}`;
}

function parseDate(value: string): Date {
    const [year, month, day] = value.split('-').map(Number);
    return new Date(year, month - 1, day);
}

function shiftDate(value: string, days: number): string {
    const date = parseDate(value);
    date.setDate(date.getDate() + days);
    return formatDate(date);
}

function formatDuration(seconds: number): string {
    if (!seconds) {
        return '0m';
    }
    const hours = Math.floor(seconds / 3600);
    const minutes = Math.floor((seconds % 3600) / 60);
    return hours > 0 ? `${hours}h ${minutes}m` : `${minutes}m`;
}

function formatTime(hour: number, minute: number): string {
    const period = hour < 12 ? 'AM' : 'PM';
    const display = hour === 0 ? 12 : hour > 12 ? hour - 12 : hour;
    return `${display}:${String(minute).padStart(2, '0')} ${period}`;
}

function isEpisode(type: string): boolean {
    return type.includes('Episode');
}

/** The seconds between a programme and the one before it (negative when they overlap). */
function gapBefore(programmes: Programme[], index: number): number | null {
    if (index === 0) {
        return null;
    }
    const previous = new Date(programmes[index - 1].end_time).getTime();
    const current = new Date(programmes[index].start_time).getTime();
    return Math.round((current - previous) / 1000);
}

function gapLabel(seconds: number): string {
    if (seconds < 0) {
        return __('Overlap: :duration', { duration: formatDuration(-seconds) });
    }
    return __('Gap: :duration', { duration: formatDuration(seconds) });
}

/** The modal confirmations the header and rows open. */
type Confirming = { kind: 'remove'; id: number } | { kind: 'clear' } | { kind: 'template' } | null;

export default function ScheduleBuilder({ title, network }: PageProps<'networks/ScheduleBuilder'>) {
    const base = `/networks/${network.id}/schedule-builder`;
    const timezone = useMemo(() => Intl.DateTimeFormat().resolvedOptions().timeZone, []);
    const today = useMemo(() => formatDate(new Date()), []);
    const lastDate = useMemo(() => shiftDate(today, Math.max(network.schedule_window_days, 1) - 1), [today, network.schedule_window_days]);

    const [date, setDate] = useState(today);
    const [programmes, setProgrammes] = useState<Programme[]>([]);
    const [loading, setLoading] = useState(true);
    const [nowPlaying, setNowPlaying] = useState<NowPlaying | null>(null);
    const [confirming, setConfirming] = useState<Confirming>(null);
    const [copying, setCopying] = useState(false);
    const [copyTarget, setCopyTarget] = useState('');
    const [editingPin, setEditingPin] = useState<number | null>(null);
    const [pinTime, setPinTime] = useState('');
    const [dragIndex, setDragIndex] = useState<number | null>(null);
    const [dragOver, setDragOver] = useState<number | null>(null);
    const poolDrag = useRef<PoolItem | null>(null);

    const [pool, setPool] = useState<PoolItem[]>([]);
    const [poolPage, setPoolPage] = useState(1);
    const [poolHasMore, setPoolHasMore] = useState(false);
    const [poolLoading, setPoolLoading] = useState(true);
    const [poolLoadingMore, setPoolLoadingMore] = useState(false);
    const [showAll, setShowAll] = useState(false);
    const [search, setSearch] = useState('');
    const [debouncedSearch, setDebouncedSearch] = useState('');

    const loadNowPlaying = useCallback(async () => {
        try {
            const response = await fetchJson(`${base}/now-playing`);
            setNowPlaying(response.ok ? ((await response.json()) as NowPlaying) : null);
        } catch {
            setNowPlaying(null);
        }
    }, [base]);

    const loadSchedule = useCallback(
        async (day: string) => {
            setLoading(true);
            try {
                const query = new URLSearchParams({ date: day, timezone });
                const response = await fetchJson(`${base}/day?${query}`);
                setProgrammes(response.ok ? ((await response.json()) as Programme[]) : []);
            } catch {
                setProgrammes([]);
            } finally {
                setLoading(false);
            }
        },
        [base, timezone],
    );

    useEffect(() => {
        void loadSchedule(date);
    }, [date, loadSchedule]);

    useEffect(() => {
        void loadNowPlaying();
        const timer = window.setInterval(() => void loadNowPlaying(), 60_000);
        return () => window.clearInterval(timer);
    }, [loadNowPlaying]);

    useEffect(() => {
        const timer = window.setTimeout(() => setDebouncedSearch(search.trim()), 300);
        return () => window.clearTimeout(timer);
    }, [search]);

    const fetchPool = useCallback(
        async (page: number): Promise<MediaPool | null> => {
            const query = new URLSearchParams({ page: String(page) });
            if (showAll) {
                query.set('all', 'true');
                query.set('search', debouncedSearch);
            }
            const response = await fetchJson(`${base}/media?${query}`);
            return response.ok ? ((await response.json()) as MediaPool) : null;
        },
        [base, showAll, debouncedSearch],
    );

    // The whole library is searched on the server; the network's own content is filtered here
    useEffect(() => {
        let cancelled = false;
        setPoolLoading(true);
        setPool([]);
        setPoolPage(1);
        fetchPool(1)
            .then((result) => {
                if (!cancelled) {
                    setPool(result?.items ?? []);
                    setPoolHasMore(result?.has_more ?? false);
                }
            })
            .catch(() => !cancelled && setPool([]))
            .finally(() => !cancelled && setPoolLoading(false));
        return () => {
            cancelled = true;
        };
    }, [fetchPool]);

    const loadMorePool = async () => {
        if (!poolHasMore || poolLoading || poolLoadingMore) {
            return;
        }
        setPoolLoadingMore(true);
        try {
            const result = await fetchPool(poolPage + 1);
            if (result) {
                setPool((items) => [...items, ...result.items]);
                setPoolHasMore(result.has_more);
                setPoolPage((page) => page + 1);
            }
        } finally {
            setPoolLoadingMore(false);
        }
    };

    const filteredPool = useMemo(() => {
        const term = search.trim().toLowerCase();
        if (showAll || !term) {
            return pool;
        }
        return pool.filter((item) => item.title.toLowerCase().includes(term));
    }, [pool, search, showAll]);

    /** Sends a change, then shows its toast and the day's programmes it answers with. */
    const send = async (url: string, method: string, body?: Record<string, unknown>): Promise<Outcome | null> => {
        setLoading(true);
        try {
            const response = await fetchJson(url, { method, body: body ? JSON.stringify(body) : undefined });
            if (!response.ok) {
                toast.error(__('Unknown error'));
                return null;
            }
            const outcome = (await response.json()) as Outcome;
            if (outcome.toast) {
                const show = { success: toast.success, warning: toast.warning, info: toast.info, danger: toast.error }[outcome.toast.type] ?? toast;
                show(outcome.toast.message);
            }
            if (outcome.programmes) {
                setProgrammes(outcome.programmes);
            }
            if (outcome.success) {
                void loadNowPlaying();
            }
            return outcome;
        } catch {
            toast.error(__('Unknown error'));
            return null;
        } finally {
            setLoading(false);
        }
    };

    const day = { date, timezone };

    const reorder = (ordered: Programme[]) => {
        setProgrammes(ordered);
        void send(`${base}/reorder`, 'POST', { ...day, order: ordered.map((programme) => programme.id) });
    };

    const move = (from: number, to: number) => {
        if (to < 0 || to >= programmes.length || from === to) {
            return;
        }
        const ordered = [...programmes];
        const [moved] = ordered.splice(from, 1);
        ordered.splice(to, 0, moved);
        reorder(ordered);
    };

    const addItem = (item: PoolItem, after?: number) =>
        void send(`${base}/programmes`, 'POST', {
            ...day,
            contentable_type: item.contentable_type,
            contentable_id: item.contentable_id,
            after: after ?? null,
        });

    const savePin = async (id: number, time: string | null) => {
        await send(`${base}/programmes/${id}/pin`, 'PUT', { ...day, time });
        setEditingPin(null);
        setPinTime('');
    };

    const confirm = async () => {
        const current = confirming;
        setConfirming(null);
        if (current?.kind === 'remove') {
            await send(`${base}/programmes/${current.id}?${new URLSearchParams(day)}`, 'DELETE');
        } else if (current?.kind === 'clear') {
            await send(`${base}/clear`, 'POST', day);
        } else if (current?.kind === 'template') {
            await send(`${base}/template`, 'POST');
        }
    };

    const availableDates = useMemo(() => {
        const dates: { value: string; label: string }[] = [];
        for (let value = today; value <= lastDate; value = shiftDate(value, 1)) {
            const label = parseDate(value).toLocaleDateString(undefined, { weekday: 'short', month: 'short', day: 'numeric' });
            dates.push({ value, label });
        }
        return dates;
    }, [today, lastDate]);

    const openCopy = () => {
        setCopyTarget(availableDates.find((option) => option.value !== date)?.value ?? '');
        setCopying(true);
    };

    const copyDay = async () => {
        if (!copyTarget || copyTarget === date) {
            return;
        }
        setCopying(false);
        const outcome = await send(`${base}/copy`, 'POST', { ...day, target: copyTarget });
        if (outcome?.success) {
            setDate(copyTarget);
        }
    };

    // Rows: dragged to reorder, or a pool item dropped on one to insert after it
    const rowDragOver = (event: DragEvent, index: number) => {
        if (poolDrag.current || dragIndex !== null) {
            event.preventDefault();
            event.stopPropagation();
            setDragOver(index);
            event.dataTransfer.dropEffect = poolDrag.current ? 'copy' : 'move';
        }
    };

    const rowDrop = (event: DragEvent, index: number) => {
        event.preventDefault();
        event.stopPropagation();
        setDragOver(null);
        if (poolDrag.current) {
            const item = poolDrag.current;
            poolDrag.current = null;
            addItem(item, programmes[index].id);
        } else if (dragIndex !== null && dragIndex !== index) {
            move(dragIndex, index);
        }
        setDragIndex(null);
    };

    const listDrop = (event: DragEvent) => {
        event.preventDefault();
        setDragOver(null);
        if (poolDrag.current) {
            const item = poolDrag.current;
            poolDrag.current = null;
            addItem(item);
        }
    };

    const dateLabel = parseDate(date).toLocaleDateString(undefined, { year: 'numeric', month: 'long', day: 'numeric' });
    const weekday = parseDate(date).toLocaleDateString(undefined, { weekday: 'long' });
    const total = programmes.reduce((sum, programme) => sum + (programme.duration_seconds || 0), 0);
    const last = programmes[programmes.length - 1];

    if (network.schedule_type !== 'manual') {
        return (
            <>
                <Head title={title} />
                <PageHeader title={title} actions={<BackToNetwork url={network.edit_url} />} />
                <div className="p-4">
                    <Card>
                        <CardContent className="flex gap-3">
                            <Info className="mt-0.5 size-5 shrink-0 text-muted-foreground" />
                            <div className="space-y-1 text-sm">
                                <p className="font-medium">{__('Schedule Builder is not active')}</p>
                                <p className="text-muted-foreground">
                                    {__(
                                        'This network is currently using the :type schedule type. To use the Schedule Builder, change the Schedule Type to manual in the Schedule Settings.',
                                        {
                                            type: network.schedule_type,
                                        },
                                    )}
                                </p>
                                <Button asChild variant="link" className="h-auto p-0">
                                    <Link href={network.settings_url}>{__('Schedule Settings')}</Link>
                                </Button>
                            </div>
                        </CardContent>
                    </Card>
                </div>
            </>
        );
    }

    return (
        <>
            <Head title={title} />
            <PageHeader title={`${title}: ${network.name}`} actions={<BackToNetwork url={network.edit_url} />} />
            <div className="space-y-4 p-4">
                <div className="flex flex-wrap items-center gap-3">
                    <div className="flex items-center gap-1">
                        <Button
                            variant="outline"
                            size="icon"
                            disabled={date <= today}
                            onClick={() => setDate(shiftDate(date, -1))}
                            aria-label={__('Previous')}
                        >
                            <ChevronLeft />
                        </Button>
                        <Button variant="outline" onClick={() => setDate(today)}>
                            {__('Today')}
                        </Button>
                        <Button
                            variant="outline"
                            size="icon"
                            disabled={date >= lastDate}
                            onClick={() => setDate(shiftDate(date, 1))}
                            aria-label={__('Next')}
                        >
                            <ChevronRight />
                        </Button>
                    </div>
                    <div className="flex items-baseline gap-2">
                        <span className="font-semibold">{dateLabel}</span>
                        <span className="text-sm text-muted-foreground">{weekday}</span>
                    </div>
                    <NowPlayingPill nowPlaying={nowPlaying} />
                    <div className="ml-auto flex flex-wrap items-center gap-2">
                        <Button variant="outline" size="sm" onClick={openCopy}>
                            <Copy />
                            {__('Copy Day')}
                        </Button>
                        {network.recurrence_mode === 'weekly' && (
                            <Button variant="outline" size="sm" onClick={() => setConfirming({ kind: 'template' })}>
                                <RefreshCw />
                                {__('Apply Template')}
                            </Button>
                        )}
                        <Button variant="outline" size="sm" className="text-destructive" onClick={() => setConfirming({ kind: 'clear' })}>
                            <Trash2 />
                            {__('Clear')}
                        </Button>
                    </div>
                </div>

                {programmes.length > 0 && (
                    <div className="flex flex-wrap items-center gap-2 text-sm text-muted-foreground">
                        <span>{__(':count programme(s)', { count: programmes.length })}</span>
                        <span>&middot;</span>
                        <span>{__('Total: :duration', { duration: formatDuration(total) })}</span>
                        {last && (
                            <>
                                <span>&middot;</span>
                                <span>{__('Ends at :time', { time: formatTime(last.end_hour, last.end_minute) })}</span>
                            </>
                        )}
                    </div>
                )}

                <div className="grid gap-4 lg:grid-cols-[minmax(0,1fr)_22rem]">
                    <div
                        className={cn('min-h-64 space-y-1 rounded-xl border bg-card p-3', loading && 'opacity-70')}
                        onDragOver={(event) => {
                            if (poolDrag.current) {
                                event.preventDefault();
                                event.dataTransfer.dropEffect = 'copy';
                            }
                        }}
                        onDrop={listDrop}
                    >
                        {!loading && programmes.length === 0 && (
                            <div className="flex flex-col items-center justify-center gap-2 py-16 text-center">
                                <ListVideo className="size-10 text-muted-foreground" />
                                <p className="font-medium">{__('No programmes scheduled')}</p>
                                <p className="text-sm text-muted-foreground">
                                    {__('Drag items from the media pool or click the + button to add content')}
                                </p>
                            </div>
                        )}
                        {programmes.map((programme, index) => {
                            const gap = gapBefore(programmes, index);
                            const episode = isEpisode(programme.contentable_type);
                            return (
                                <div key={programme.id}>
                                    {gap !== null && gap !== 0 && (
                                        <div className="flex items-center gap-2 px-2 py-1">
                                            <div className={cn('flex-1 border-t', gap < 0 && 'border-dashed border-destructive/50')} />
                                            <span className={cn('text-xs', gap < 0 ? 'text-destructive' : 'text-muted-foreground')}>
                                                {gapLabel(gap)}
                                            </span>
                                            <div className={cn('flex-1 border-t', gap < 0 && 'border-dashed border-destructive/50')} />
                                        </div>
                                    )}
                                    <div
                                        className={cn(
                                            'flex items-center gap-3 rounded-lg border p-2',
                                            episode ? 'border-sky-500/30 bg-sky-500/5' : 'border-violet-500/30 bg-violet-500/5',
                                            dragOver === index && 'ring-2 ring-primary',
                                            dragIndex === index && 'opacity-40',
                                        )}
                                        onDragOver={(event) => rowDragOver(event, index)}
                                        onDragLeave={(event) => event.currentTarget === event.target && setDragOver(null)}
                                        onDrop={(event) => rowDrop(event, index)}
                                    >
                                        <div className="flex items-center gap-1">
                                            <div
                                                draggable
                                                className="cursor-grab text-muted-foreground"
                                                title={__('Drag to reorder')}
                                                onDragStart={(event) => {
                                                    setDragIndex(index);
                                                    event.dataTransfer.effectAllowed = 'move';
                                                    event.dataTransfer.setData('text/plain', String(programme.id));
                                                }}
                                                onDragEnd={() => {
                                                    setDragIndex(null);
                                                    setDragOver(null);
                                                }}
                                            >
                                                <GripVertical className="size-4" />
                                            </div>
                                            <div className="flex flex-col items-center">
                                                <Button
                                                    variant="ghost"
                                                    size="icon-xs"
                                                    disabled={index === 0}
                                                    title={__('Move up')}
                                                    onClick={() => move(index, index - 1)}
                                                >
                                                    <ChevronUp />
                                                </Button>
                                                <span className="text-xs text-muted-foreground tabular-nums">{index + 1}</span>
                                                <Button
                                                    variant="ghost"
                                                    size="icon-xs"
                                                    disabled={index >= programmes.length - 1}
                                                    title={__('Move down')}
                                                    onClick={() => move(index, index + 1)}
                                                >
                                                    <ChevronDown />
                                                </Button>
                                            </div>
                                        </div>
                                        {programme.image && (
                                            <img
                                                data-placeholder="poster"
                                                src={programme.image}
                                                alt=""
                                                loading="lazy"
                                                className="h-14 w-10 shrink-0 rounded object-cover"
                                            />
                                        )}
                                        <div className="min-w-0 flex-1">
                                            <div className="flex items-center gap-2">
                                                <p className="truncate font-medium">{programme.title}</p>
                                                <Badge
                                                    variant="outline"
                                                    className={episode ? 'text-sky-600 dark:text-sky-400' : 'text-violet-600 dark:text-violet-400'}
                                                >
                                                    {episode ? __('EP') : __('MOV')}
                                                </Badge>
                                            </div>
                                            <div className="flex items-center gap-1.5 text-xs text-muted-foreground">
                                                <span
                                                    className={cn(
                                                        'tabular-nums',
                                                        programme.is_pinned && 'font-medium text-amber-600 dark:text-amber-400',
                                                    )}
                                                >
                                                    {formatTime(programme.start_hour, programme.start_minute)} -{' '}
                                                    {formatTime(programme.end_hour, programme.end_minute)}
                                                </span>
                                                <span>&middot;</span>
                                                <span>{formatDuration(programme.duration_seconds)}</span>
                                            </div>
                                        </div>
                                        <div className="flex items-center gap-1">
                                            {editingPin === programme.id ? (
                                                <>
                                                    <Input
                                                        type="time"
                                                        className="h-8 w-28"
                                                        value={pinTime}
                                                        autoFocus
                                                        onChange={(event) => setPinTime(event.target.value)}
                                                        onKeyDown={(event) => {
                                                            if (event.key === 'Enter') {
                                                                void savePin(programme.id, pinTime);
                                                            } else if (event.key === 'Escape') {
                                                                setEditingPin(null);
                                                            }
                                                        }}
                                                    />
                                                    <Button
                                                        variant="ghost"
                                                        size="icon-sm"
                                                        title={__('Save pin')}
                                                        onClick={() => void savePin(programme.id, pinTime)}
                                                    >
                                                        <Check />
                                                    </Button>
                                                    <Button variant="ghost" size="icon-sm" title={__('Cancel')} onClick={() => setEditingPin(null)}>
                                                        <X />
                                                    </Button>
                                                </>
                                            ) : programme.is_pinned ? (
                                                <>
                                                    <span className="text-xs font-medium text-amber-600 tabular-nums dark:text-amber-400">
                                                        {programme.pinned_start_time}
                                                    </span>
                                                    <Button
                                                        variant="ghost"
                                                        size="icon-sm"
                                                        className="text-amber-600 dark:text-amber-400"
                                                        title={__('Edit pinned time')}
                                                        onClick={() => {
                                                            setEditingPin(programme.id);
                                                            setPinTime(programme.pinned_start_time ?? '');
                                                        }}
                                                    >
                                                        <MapPin className="fill-current" />
                                                    </Button>
                                                    <Button
                                                        variant="ghost"
                                                        size="icon-sm"
                                                        title={__('Remove pin')}
                                                        onClick={() => void savePin(programme.id, null)}
                                                    >
                                                        <XCircle />
                                                    </Button>
                                                </>
                                            ) : (
                                                <Button
                                                    variant="ghost"
                                                    size="icon-sm"
                                                    title={__('Pin to specific time')}
                                                    onClick={() => {
                                                        setEditingPin(programme.id);
                                                        setPinTime(
                                                            `${String(programme.start_hour).padStart(2, '0')}:${String(programme.start_minute).padStart(2, '0')}`,
                                                        );
                                                    }}
                                                >
                                                    <MapPin />
                                                </Button>
                                            )}
                                            <Button
                                                variant="ghost"
                                                size="icon-sm"
                                                className="text-destructive"
                                                title={__('Remove programme')}
                                                onClick={() => setConfirming({ kind: 'remove', id: programme.id })}
                                            >
                                                <Trash2 />
                                            </Button>
                                        </div>
                                    </div>
                                </div>
                            );
                        })}
                    </div>

                    <Card className="gap-3 self-start lg:sticky lg:top-18">
                        <CardHeader className="flex flex-row items-center justify-between">
                            <CardTitle>{__('Media Pool')}</CardTitle>
                            <span className="text-xs text-muted-foreground">{trans_choice(filteredPool.length, ':count item', ':count items')}</span>
                        </CardHeader>
                        <CardContent className="space-y-3">
                            <Input placeholder={__('Search')} value={search} onChange={(event) => setSearch(event.target.value)} />
                            <div className="flex items-center gap-2">
                                <Checkbox id="show-all-media" checked={showAll} onCheckedChange={(checked) => setShowAll(checked === true)} />
                                <Label htmlFor="show-all-media">{__('Show all media')}</Label>
                            </div>
                            <div
                                className="max-h-[60vh] space-y-1 overflow-y-auto"
                                onScroll={(event) => {
                                    const element = event.currentTarget;
                                    if (element.scrollTop + element.clientHeight >= element.scrollHeight - 150) {
                                        void loadMorePool();
                                    }
                                }}
                            >
                                {poolLoading && (
                                    <div className="flex justify-center py-6">
                                        <Spinner className="size-5" />
                                    </div>
                                )}
                                {!poolLoading && filteredPool.length === 0 && (
                                    <p className="py-6 text-center text-sm text-muted-foreground">{__('No media available')}</p>
                                )}
                                {filteredPool.map((item) => (
                                    <div
                                        key={`${item.contentable_type}-${item.contentable_id}`}
                                        draggable
                                        className="flex cursor-grab items-center gap-2 rounded-md border p-1.5 hover:bg-muted/50"
                                        onDragStart={(event) => {
                                            poolDrag.current = item;
                                            event.dataTransfer.effectAllowed = 'copy';
                                            event.dataTransfer.setData('text/plain', item.title);
                                        }}
                                        onDragEnd={() => {
                                            poolDrag.current = null;
                                            setDragOver(null);
                                        }}
                                    >
                                        {item.image ? (
                                            <img
                                                data-placeholder="poster"
                                                src={item.image}
                                                alt=""
                                                loading="lazy"
                                                className="h-10 w-7 shrink-0 rounded object-cover"
                                            />
                                        ) : (
                                            <div className="flex h-10 w-7 shrink-0 items-center justify-center rounded bg-muted">
                                                <Film className="size-4 text-muted-foreground" />
                                            </div>
                                        )}
                                        <div className="min-w-0 flex-1">
                                            <p className="truncate text-sm">{item.title}</p>
                                            <div className="flex items-center gap-1 text-xs">
                                                <span
                                                    className={
                                                        item.type === 'episode'
                                                            ? 'text-sky-600 dark:text-sky-400'
                                                            : 'text-violet-600 dark:text-violet-400'
                                                    }
                                                >
                                                    {item.type === 'episode' ? __('Episode') : __('Movie')}
                                                </span>
                                                <span className="text-muted-foreground">&middot;</span>
                                                <span className="text-muted-foreground">{item.duration_display}</span>
                                            </div>
                                        </div>
                                        <Button variant="ghost" size="icon-sm" title={__('Append to end of schedule')} onClick={() => addItem(item)}>
                                            <PlusCircle />
                                        </Button>
                                    </div>
                                ))}
                                {poolLoadingMore && (
                                    <div className="flex justify-center py-3">
                                        <Spinner className="size-5" />
                                    </div>
                                )}
                            </div>
                        </CardContent>
                    </Card>
                </div>
            </div>

            <AlertDialog open={copying} onOpenChange={setCopying}>
                <AlertDialogContent>
                    <AlertDialogHeader>
                        <AlertDialogTitle>{__('Copy Schedule')}</AlertDialogTitle>
                        <AlertDialogDescription>{__('Copy :date to:', { date: dateLabel })}</AlertDialogDescription>
                    </AlertDialogHeader>
                    <Select value={copyTarget} onValueChange={setCopyTarget}>
                        <SelectTrigger className="w-full">
                            <SelectValue />
                        </SelectTrigger>
                        <SelectContent>
                            {availableDates.map((option) => (
                                <SelectItem key={option.value} value={option.value} disabled={option.value === date}>
                                    {option.label}
                                </SelectItem>
                            ))}
                        </SelectContent>
                    </Select>
                    <AlertDialogFooter>
                        <AlertDialogCancel>{__('Cancel')}</AlertDialogCancel>
                        <AlertDialogAction onClick={() => void copyDay()}>{__('Copy')}</AlertDialogAction>
                    </AlertDialogFooter>
                </AlertDialogContent>
            </AlertDialog>

            <AlertDialog open={confirming !== null} onOpenChange={(open) => !open && setConfirming(null)}>
                <AlertDialogContent>
                    <AlertDialogHeader>
                        <AlertDialogTitle>
                            {confirming?.kind === 'remove'
                                ? __('Remove Programme')
                                : confirming?.kind === 'clear'
                                  ? __('Clear Day')
                                  : __('Apply Weekly Template')}
                        </AlertDialogTitle>
                        <AlertDialogDescription>
                            {confirming?.kind === 'remove'
                                ? __('Remove this programme from the schedule?')
                                : confirming?.kind === 'clear'
                                  ? __('Remove all programmes from :date? This cannot be undone.', { date: dateLabel })
                                  : __('Use the current week as a repeating template? Programmes beyond the first 7 days will be overwritten.')}
                        </AlertDialogDescription>
                    </AlertDialogHeader>
                    <AlertDialogFooter>
                        <AlertDialogCancel>{__('Cancel')}</AlertDialogCancel>
                        <AlertDialogAction variant={confirming?.kind === 'template' ? 'default' : 'destructive'} onClick={() => void confirm()}>
                            {confirming?.kind === 'remove' ? __('Remove') : confirming?.kind === 'clear' ? __('Clear') : __('Apply Template')}
                        </AlertDialogAction>
                    </AlertDialogFooter>
                </AlertDialogContent>
            </AlertDialog>
        </>
    );
}

function BackToNetwork({ url }: { url: string }) {
    return (
        <HeaderIconButton label={__('Edit network')} href={url}>
            <ArrowLeft />
        </HeaderIconButton>
    );
}

/** The status pill: what's on now, the next programme while nothing is, or an empty schedule. */
function NowPlayingPill({ nowPlaying }: { nowPlaying: NowPlaying | null }) {
    if (!nowPlaying) {
        return <Badge variant="secondary">&hellip;</Badge>;
    }
    if (nowPlaying.status === 'playing') {
        return (
            <Badge className="gap-1.5 bg-emerald-500/15 text-emerald-700 dark:text-emerald-300">
                <span className="size-2 animate-pulse rounded-full bg-emerald-500" />
                {__('Now:')} <strong>{nowPlaying.title}</strong>
            </Badge>
        );
    }
    if (nowPlaying.status === 'gap') {
        return (
            <Badge className="gap-1.5 bg-amber-500/15 text-amber-700 dark:text-amber-300">
                <span className="size-2 rounded-full bg-amber-500" />
                {__('Idle - Next:')} <strong>{nowPlaying.next_title}</strong>
            </Badge>
        );
    }
    return (
        <Badge className="gap-1.5 bg-red-500/15 text-red-700 dark:text-red-300">
            <span className="size-2 rounded-full bg-red-500" />
            {__('No programmes')}
        </Badge>
    );
}
