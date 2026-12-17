import { router } from '@inertiajs/react';
import { ArrowDownWideNarrow, Calendar, ChevronLeft, ChevronRight, CircleAlert, Clock, ListOrdered, Pencil, Play, Search, X } from 'lucide-react';
import { type FormEvent, type UIEvent, useCallback, useEffect, useMemo, useRef, useState } from 'react';

import { openPlayer, playFrom } from '@/components/player/store';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { Field, FieldDescription, FieldError, FieldLabel } from '@/components/ui/field';
import { Input } from '@/components/ui/input';
import { InputGroup, InputGroupAddon, InputGroupButton, InputGroupInput } from '@/components/ui/input-group';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Spinner } from '@/components/ui/spinner';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type Viewer } from '@/wayfinder/pages';

/** Plays a guide channel: the user's channel as a Play action opens it, else (a network) its stream. */
function playChannel(id: string, channel: Channel) {
    if (channel.database_id) {
        void playFrom(`/player/items/channel/${channel.database_id}`);
        return;
    }
    const title = channel.display_name || id;
    openPlayer({
        id: `guide-${id}`,
        stream_id: null,
        content_type: 'live',
        playlist_id: null,
        series_id: null,
        season_number: null,
        title,
        display_title: title,
        logo: channel.icon ?? null,
        url: channel.url ?? '',
        format: channel.format || 'ts',
        type: 'channel',
        edl_url: null,
    });
}

/** An EPG channel's overrides and the provider values behind them (`/epg-channels/{id}/values`). */
type ChannelValues = {
    icon_custom: string | null;
    display_name_custom: string | null;
    name_custom: string | null;
    icon: string | null;
    display_name: string | null;
    name: string;
};

/** A programme as `/api/epg/.../data` sends it. */
type Programme = {
    start: string;
    stop?: string | null;
    title?: string | null;
    desc?: string | null;
    category?: string | null;
    episode_num?: string | null;
    new?: boolean;
};

/** A channel as `/api/epg/.../data` sends it. */
type Channel = {
    database_id?: number | null;
    display_name?: string | null;
    icon?: string | null;
    /** A playlist guide's stream for the in-app player (a network's has no `database_id`). */
    url?: string | null;
    format?: string | null;
    sort_index?: number | null;
};

type GuideResponse = {
    epg?: { name?: string } | null;
    playlist?: { name?: string } | null;
    channels?: Record<string, Channel>;
    programmes?: Record<string, Programme[]>;
    pagination: { current_page: number; has_more: boolean; total_channels?: number };
};

/** 100px for each hour of the day. */
const HOUR_WIDTH = 100;
const DAY_WIDTH = 24 * HOUR_WIDTH;
const HOURS = Array.from({ length: 24 }, (_, hour) => hour);

function dateString(date: Date): string {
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
    return dateString(date);
}

function formatHour(hour: number): string {
    const period = hour < 12 ? 'AM' : 'PM';
    const display = hour === 0 ? 12 : hour > 12 ? hour - 12 : hour;
    return `${display}:00 ${period}`;
}

function programmeEnd(programme: Programme): Date {
    const start = new Date(programme.start);
    return programme.stop ? new Date(programme.stop) : new Date(start.getTime() + 30 * 60 * 1000);
}

function formatProgrammeTime(programme: Programme): string {
    const time = (date: Date) => date.toLocaleTimeString('en-US', { hour: 'numeric', minute: '2-digit', hour12: true });
    const start = time(new Date(programme.start));
    return programme.stop ? `${start} - ${time(new Date(programme.stop))}` : start;
}

/** An `xmltv_ns` episode number (zero-based) as "Season 2, Episode 5". */
function seasonEpisode(programme: Programme): string {
    if (!programme.episode_num) {
        return '';
    }
    const parts = programme.episode_num.split('.');
    const season = parts.length > 0 ? parseInt(parts[0], 10) + 1 : 0;
    const episode = parts.length > 1 ? parseInt(parts[1], 10) + 1 : 0;
    if (season > 0 && episode > 0) {
        return __('Season :season, Episode :episode', { season, episode });
    }
    if (season > 0) {
        return __('Season :season', { season });
    }
    if (episode > 0) {
        return __('Episode :episode', { episode });
    }
    return '';
}

/** Channels by their place in the guide, then name, then id. */
function compareChannels(channels: Record<string, Channel>) {
    return (a: string, b: string) => {
        const sortA = channels[a]?.sort_index ?? Number.MAX_SAFE_INTEGER;
        const sortB = channels[b]?.sort_index ?? Number.MAX_SAFE_INTEGER;
        if (sortA !== sortB) {
            return sortA - sortB;
        }
        const nameA = (channels[a]?.display_name || '').toLowerCase();
        const nameB = (channels[b]?.display_name || '').toLowerCase();
        if (nameA && nameB) {
            const compared = nameA.localeCompare(nameB);
            if (compared !== 0) {
                return compared;
            }
        }
        return a.localeCompare(b);
    };
}

function useIsMobile(): boolean {
    const [mobile, setMobile] = useState(() => window.innerWidth < 768);
    useEffect(() => {
        const update = () => setMobile(window.innerWidth < 768);
        window.addEventListener('resize', update);
        return () => window.removeEventListener('resize', update);
    }, []);
    return mobile;
}

/** The current time's place on today's timeline, moved each minute; -1 on another day. */
function useNowPosition(date: string): number {
    const position = useCallback(() => {
        const now = new Date();
        return dateString(now) === date ? (now.getHours() + now.getMinutes() / 60) * HOUR_WIDTH : -1;
    }, [date]);
    const [value, setValue] = useState(position);
    useEffect(() => {
        setValue(position());
        const timer = setInterval(() => setValue(position()), 60000);
        return () => clearInterval(timer);
    }, [position]);
    return value;
}

/**
 * The guide viewer (the editor's `EpgViewer`): a day of programmes for each channel, paged by
 * infinite scroll or by page, with search, the guide's groups as tabs, and (when `channel_url`
 * is set) an edit dialog for a channel's overrides.
 */
export function EpgViewer({ viewer }: { viewer: Viewer }) {
    const isMobile = useIsMobile();
    const [date, setDate] = useState(() => dateString(new Date()));
    const [title, setTitle] = useState<string | null>(null);
    const [loading, setLoading] = useState(true);
    const [loadingMore, setLoadingMore] = useState(false);
    const [error, setError] = useState<string | null>(null);
    const [channels, setChannels] = useState<Record<string, Channel>>({});
    const [programmes, setProgrammes] = useState<Record<string, Programme[]>>({});
    const [order, setOrder] = useState<string[]>([]);
    const [mode, setMode] = useState<'scroll' | 'pages'>(() => (localStorage.getItem('epg_pagination_mode') === 'pages' ? 'pages' : 'scroll'));
    const [perPage, setPerPage] = useState(() => parseInt(localStorage.getItem('epg_per_page') || '50', 10));
    const [page, setPage] = useState(1);
    const [hasMore, setHasMore] = useState(true);
    const [total, setTotal] = useState(0);
    const [pageInput, setPageInput] = useState('');
    const [searchTerm, setSearchTerm] = useState('');
    const [activeSearch, setActiveSearch] = useState('');
    const [groups, setGroups] = useState<string[]>([]);
    const [group, setGroup] = useState('');
    const [editing, setEditing] = useState<number | null>(null);
    const nowPosition = useNowPosition(date);
    const itemHeight = isMobile ? 48 : 60;
    const [scrollTop, setScrollTop] = useState(0);
    const channelScroll = useRef<HTMLDivElement>(null);
    const timelineScroll = useRef<HTMLDivElement>(null);
    const headerScroll = useRef<HTMLDivElement>(null);
    const request = useRef(0);
    const isToday = date === dateString(new Date());
    const totalPages = Math.max(1, Math.ceil(total / perPage));

    const load = useCallback(
        async (target: number, append: boolean) => {
            const id = ++request.current;
            if (append) {
                setLoadingMore(true);
            } else {
                setLoading(true);
                setError(null);
            }
            const query = new URLSearchParams({
                start_date: date,
                end_date: date,
                page: String(target),
                per_page: String(perPage),
                vod: '0',
            });
            if (activeSearch) {
                query.set('search', activeSearch);
            }
            if (group) {
                query.set('group', group);
            }
            try {
                const response = await fetch(`${viewer.api_url}?${query}`, { headers: { Accept: 'application/json' } });
                if (!response.ok) {
                    const failure = await response.json().catch(() => ({}));
                    throw new Error(failure.suggestion || `HTTP ${response.status}: ${response.statusText}`);
                }
                const data = (await response.json()) as GuideResponse;
                if (id !== request.current) {
                    return;
                }
                const newChannels = data.channels ?? {};
                const newProgrammes = data.programmes ?? {};
                setChannels((current) => {
                    const merged = append ? { ...current, ...newChannels } : newChannels;
                    setOrder((existing) => {
                        const ids = append ? [...existing] : [];
                        for (const key of Object.keys(newChannels)) {
                            if (!ids.includes(key)) {
                                ids.push(key);
                            }
                        }
                        return ids.sort(compareChannels(merged));
                    });
                    return merged;
                });
                setProgrammes((current) => (append ? { ...current, ...newProgrammes } : newProgrammes));
                setTitle(data.epg?.name || data.playlist?.name || null);
                setPage(data.pagination.current_page);
                setHasMore(data.pagination.has_more);
                setTotal(data.pagination.total_channels || 0);
                setPageInput('');
                if (!append && mode === 'pages') {
                    channelScroll.current?.scrollTo({ top: 0 });
                    timelineScroll.current?.scrollTo({ top: timelineScroll.current.scrollTop > 0 ? 0 : 0 });
                    setScrollTop(0);
                }
            } catch (failure) {
                if (id === request.current && !append) {
                    setError(__('Failed to load EPG data: :message', { message: (failure as Error).message }));
                }
            } finally {
                if (id === request.current) {
                    setLoading(false);
                    setLoadingMore(false);
                }
            }
        },
        [viewer.api_url, date, perPage, activeSearch, group, mode],
    );

    // A new day, search, group, page size or mode starts from its first page
    useEffect(() => {
        void load(1, false);
    }, [load]);

    useEffect(() => {
        if (!viewer.groups_api_url) {
            return;
        }
        fetch(viewer.groups_api_url, { headers: { Accept: 'application/json' } })
            .then((response) => (response.ok ? response.json() : { groups: [] }))
            .then((data: { groups?: string[] }) => setGroups(data.groups ?? []))
            .catch(() => setGroups([]));
    }, [viewer.groups_api_url]);

    const scrollToNow = useCallback(() => {
        if (nowPosition < 0) {
            return;
        }
        const left = Math.max(0, nowPosition - 300);
        if (timelineScroll.current) {
            timelineScroll.current.scrollLeft = left;
        }
        if (headerScroll.current) {
            headerScroll.current.scrollLeft = left;
        }
    }, [nowPosition]);

    // Today's guide opens at the current time
    const scrolledOnce = useRef(false);
    useEffect(() => {
        if (!loading && !scrolledOnce.current && order.length > 0) {
            scrolledOnce.current = true;
            scrollToNow();
        }
    }, [loading, order.length, scrollToNow]);

    const changeDate = (next: string) => {
        setSearchTerm('');
        setActiveSearch('');
        setDate(next);
    };

    const goToPage = (target: number) => {
        const clamped = Math.min(Math.max(Number.isNaN(target) ? 1 : target, 1), totalPages);
        void load(clamped, false);
    };

    const onSearch = (event?: FormEvent) => {
        event?.preventDefault();
        if (searchTerm.trim()) {
            setActiveSearch(searchTerm.trim());
        }
    };

    const clearSearch = () => {
        setSearchTerm('');
        setActiveSearch('');
    };

    const nearBottom = (element: HTMLDivElement) => element.scrollTop + element.clientHeight >= element.scrollHeight - 200;

    const onChannelScroll = (event: UIEvent<HTMLDivElement>) => {
        const element = event.currentTarget;
        if (timelineScroll.current) {
            timelineScroll.current.scrollTop = element.scrollTop;
        }
        setScrollTop(element.scrollTop);
        if (mode === 'scroll' && nearBottom(element) && hasMore && !loadingMore) {
            void load(page + 1, true);
        }
    };

    const onTimelineScroll = (event: UIEvent<HTMLDivElement>) => {
        const element = event.currentTarget;
        if (channelScroll.current) {
            channelScroll.current.scrollTop = element.scrollTop;
        }
        if (headerScroll.current) {
            headerScroll.current.scrollLeft = element.scrollLeft;
        }
        setScrollTop(element.scrollTop);
        if (mode === 'scroll' && nearBottom(element) && hasMore && !loadingMore) {
            void load(page + 1, true);
        }
    };

    // Only the rows in view (and a few around them) are drawn
    const containerHeight = isMobile ? 452 : 552;
    const start = Math.max(0, Math.floor(scrollTop / itemHeight) - 5);
    const end = Math.min(order.length, start + Math.ceil(containerHeight / itemHeight) + 15);
    const visible = useMemo(
        () => order.slice(start, end).map((id, index) => ({ id, top: (start + index) * itemHeight })),
        [order, start, end, itemHeight],
    );
    const dayStart = parseDate(date);
    const dayEnd = new Date(dayStart.getFullYear(), dayStart.getMonth(), dayStart.getDate(), 23, 59, 59, 999);

    if (loading && order.length === 0 && !error) {
        return (
            <div className="flex items-center justify-center gap-2 p-8 text-sm text-muted-foreground">
                <Spinner className="size-5" />
                {__('Loading EPG data...')}
            </div>
        );
    }

    return (
        <div className="grid gap-4">
            <div className="grid gap-4 rounded-lg border bg-card p-3">
                <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
                    <div className="flex items-center justify-between gap-2 sm:justify-start sm:gap-4">
                        <Button variant="outline" size="sm" onClick={() => changeDate(shiftDate(date, -1))}>
                            <ChevronLeft />
                            {__('Previous')}
                        </Button>
                        <div className="flex min-w-0 flex-col text-center sm:text-left">
                            <h3 className="truncate text-base font-medium sm:text-lg">{title || __('EPG Viewer')}</h3>
                            <p className="text-xs text-muted-foreground sm:text-sm">
                                {parseDate(date).toLocaleDateString(undefined, {
                                    weekday: 'long',
                                    year: 'numeric',
                                    month: 'long',
                                    day: 'numeric',
                                })}
                            </p>
                        </div>
                        <Button variant="outline" size="sm" onClick={() => changeDate(shiftDate(date, 1))}>
                            {__('Next')}
                            <ChevronRight />
                        </Button>
                    </div>
                    <div className="flex items-center justify-center gap-2 sm:justify-end">
                        {isToday ? (
                            <Button variant="outline" size="sm" onClick={scrollToNow}>
                                <Clock />
                                {__('Now')}
                            </Button>
                        ) : (
                            <Button variant="outline" size="sm" onClick={() => changeDate(dateString(new Date()))}>
                                <Calendar />
                                {__('Today')}
                            </Button>
                        )}
                    </div>
                </div>
                <form onSubmit={onSearch}>
                    <InputGroup>
                        <InputGroupInput
                            value={searchTerm}
                            placeholder={__('Search channels...')}
                            onChange={(event) => setSearchTerm(event.target.value)}
                        />
                        <InputGroupAddon align="inline-end">
                            {searchTerm.length > 0 && (
                                <InputGroupButton size="icon-xs" aria-label={__('Clear search')} onClick={clearSearch}>
                                    <X />
                                </InputGroupButton>
                            )}
                            <InputGroupButton type="submit" size="icon-xs" aria-label={__('Search')} disabled={!searchTerm.trim()}>
                                <Search />
                            </InputGroupButton>
                        </InputGroupAddon>
                    </InputGroup>
                </form>
                {groups.length > 0 && (
                    <div className="flex gap-1.5 overflow-x-auto pb-0.5">
                        {['', ...groups].map((name) => (
                            <Button
                                key={name || '_all'}
                                size="xs"
                                variant={group === name ? 'default' : 'secondary'}
                                className="shrink-0 rounded-full"
                                onClick={() => {
                                    clearSearch();
                                    setGroup(name);
                                }}
                            >
                                {name || __('All')}
                            </Button>
                        ))}
                    </div>
                )}
            </div>

            {error ? (
                <Alert variant="destructive">
                    <CircleAlert />
                    <AlertDescription>{error}</AlertDescription>
                </Alert>
            ) : (
                <div className="relative flex flex-col overflow-hidden rounded-lg border bg-card" style={{ height: isMobile ? 500 : 600 }}>
                    {(loadingMore || loading) && (
                        <div className="absolute inset-x-0 top-0 z-50 flex items-center justify-center gap-2 border-b bg-accent px-4 py-2 text-sm">
                            <Spinner className="size-4" />
                            {__('Loading channels...')}
                        </div>
                    )}
                    <div className="flex shrink-0 border-b bg-muted/50">
                        <div className={cn('flex items-center justify-between border-r px-2 py-3 md:px-4', isMobile ? 'w-32' : 'w-60')}>
                            <span className={cn('font-medium', isMobile ? 'text-xs' : 'text-sm')}>
                                {isMobile ? __('Ch.') : __('Channels')}
                                <span className="ml-1 text-xs font-normal text-muted-foreground">({order.length})</span>
                            </span>
                            {activeSearch && !isMobile && (
                                <span className="flex min-w-0 items-center gap-1 text-xs text-primary">
                                    <Search className="size-3 shrink-0" />
                                    <span className="truncate">&quot;{activeSearch}&quot;</span>
                                </span>
                            )}
                        </div>
                        <div
                            ref={headerScroll}
                            className="relative flex-1 overflow-x-auto [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
                            onScroll={(event) => {
                                if (timelineScroll.current) {
                                    timelineScroll.current.scrollLeft = event.currentTarget.scrollLeft;
                                }
                            }}
                        >
                            <div className="relative flex" style={{ width: DAY_WIDTH }}>
                                {HOURS.map((hour) => (
                                    <div
                                        key={hour}
                                        className="shrink-0 border-r px-1 py-3 text-center text-xs font-medium text-muted-foreground"
                                        style={{ width: HOUR_WIDTH }}
                                    >
                                        {formatHour(hour)}
                                    </div>
                                ))}
                                {nowPosition >= 0 && (
                                    <div className="absolute inset-y-0 z-10 w-0.5 bg-destructive" style={{ left: nowPosition }}>
                                        <div className="absolute -top-1 -left-1 size-2 rounded-full bg-destructive" />
                                    </div>
                                )}
                            </div>
                        </div>
                    </div>

                    <div className="flex min-h-0 flex-1">
                        <div
                            ref={channelScroll}
                            className={cn('overflow-x-hidden overflow-y-auto border-r bg-muted/30', isMobile ? 'w-32' : 'w-60')}
                            onScroll={onChannelScroll}
                        >
                            <div className="relative" style={{ height: order.length * itemHeight }}>
                                {visible.map(({ id, top }) => {
                                    const channel = channels[id] ?? {};
                                    return (
                                        <div
                                            key={id}
                                            className={cn(
                                                'group absolute flex w-full items-center gap-2 border-b hover:bg-accent',
                                                isMobile ? 'px-2' : 'px-4',
                                            )}
                                            style={{ top, height: itemHeight }}
                                        >
                                            <img
                                                src={channel.icon || '/placeholder.png'}
                                                alt=""
                                                className={cn('shrink-0 rounded object-contain', isMobile ? 'size-6' : 'size-8')}
                                                onError={(event) => {
                                                    // Fall back once: a missing placeholder mustn't retry forever
                                                    const image = event.currentTarget;
                                                    if (image.dataset.fallback) {
                                                        image.style.visibility = 'hidden';
                                                    } else {
                                                        image.dataset.fallback = '1';
                                                        image.src = '/placeholder.png';
                                                    }
                                                }}
                                            />
                                            <div className="min-w-0 flex-1">
                                                <p
                                                    className={cn('truncate font-medium', isMobile ? 'text-xs' : 'text-sm')}
                                                    title={channel.display_name ?? undefined}
                                                >
                                                    {channel.display_name}
                                                </p>
                                                {!isMobile && <p className="truncate text-xs text-muted-foreground">{id}</p>}
                                            </div>
                                            {channel.url && (
                                                <Button
                                                    variant="ghost"
                                                    size="icon-sm"
                                                    aria-label={__('Play Channel')}
                                                    title={__('Play Channel')}
                                                    onClick={() => playChannel(id, channel)}
                                                >
                                                    <Play />
                                                </Button>
                                            )}
                                            {viewer.channel_url && channel.database_id && !isMobile && (
                                                <Button
                                                    variant="ghost"
                                                    size="icon-sm"
                                                    className="opacity-0 group-focus-within:opacity-100 group-hover:opacity-100"
                                                    aria-label={__('Edit Channel')}
                                                    onClick={() => setEditing(channel.database_id ?? null)}
                                                >
                                                    <Pencil />
                                                </Button>
                                            )}
                                        </div>
                                    );
                                })}
                            </div>
                            {mode === 'scroll' && hasMore && !loadingMore && order.length > 0 && (
                                <div className="px-4 py-3 text-center text-xs text-muted-foreground">{__('Scroll down for more channels...')}</div>
                            )}
                            {activeSearch && order.length === 0 && !loading && !loadingMore && (
                                <div className="flex flex-col items-center gap-2 px-4 py-8 text-center">
                                    <Search className="size-8 text-muted-foreground" />
                                    <div className="text-sm font-medium text-muted-foreground">{__('No channels found')}</div>
                                    <div className="text-xs text-muted-foreground">{__('No results for ":search"', { search: activeSearch })}</div>
                                    <Button variant="link" size="xs" onClick={clearSearch}>
                                        {__('Clear search')}
                                    </Button>
                                </div>
                            )}
                        </div>

                        <div ref={timelineScroll} className="relative flex-1 overflow-auto" onScroll={onTimelineScroll}>
                            <div className="relative overflow-hidden" style={{ width: DAY_WIDTH }}>
                                {nowPosition >= 0 && (
                                    <div
                                        className="pointer-events-none absolute top-0 z-30 w-0.5 bg-destructive"
                                        style={{ left: nowPosition, height: order.length * itemHeight }}
                                    />
                                )}
                                <div className="relative" style={{ height: order.length * itemHeight }}>
                                    {visible.map(({ id, top }) => (
                                        <div key={id} className="absolute w-full border-b" style={{ top, height: itemHeight }}>
                                            <div className="absolute inset-0 flex">
                                                {HOURS.map((hour) => (
                                                    <div key={hour} className="shrink-0 border-r" style={{ width: HOUR_WIDTH }} />
                                                ))}
                                            </div>
                                            {(programmes[id] ?? []).map((programme, index) => (
                                                <ProgrammeBlock
                                                    key={`${index}-${programme.start}-${programme.stop ?? ''}`}
                                                    programme={programme}
                                                    dayStart={dayStart}
                                                    dayEnd={dayEnd}
                                                    isToday={isToday}
                                                />
                                            ))}
                                        </div>
                                    ))}
                                </div>
                            </div>
                        </div>
                    </div>

                    {total > 0 && (
                        <div className="flex h-12 shrink-0 items-center justify-between border-t bg-muted/50 px-3">
                            <div className="flex items-center gap-2">
                                <Tooltip>
                                    <TooltipTrigger asChild>
                                        <Button
                                            variant="ghost"
                                            size="icon-sm"
                                            aria-label={mode === 'scroll' ? __('Switch to pages') : __('Switch to infinite scroll')}
                                            onClick={() => {
                                                const next = mode === 'scroll' ? 'pages' : 'scroll';
                                                localStorage.setItem('epg_pagination_mode', next);
                                                setMode(next);
                                            }}
                                        >
                                            {mode === 'scroll' ? <ListOrdered /> : <ArrowDownWideNarrow />}
                                        </Button>
                                    </TooltipTrigger>
                                    <TooltipContent>{mode === 'scroll' ? __('Switch to pages') : __('Switch to infinite scroll')}</TooltipContent>
                                </Tooltip>
                                {mode === 'pages' && (
                                    <div className="flex items-center gap-2">
                                        <span className="hidden text-xs text-muted-foreground sm:inline">{__('Per page')}</span>
                                        <Select
                                            value={String(perPage)}
                                            onValueChange={(value) => {
                                                localStorage.setItem('epg_per_page', value);
                                                setPerPage(parseInt(value, 10));
                                            }}
                                        >
                                            <SelectTrigger size="sm" className="w-20">
                                                <SelectValue />
                                            </SelectTrigger>
                                            <SelectContent>
                                                {[25, 50, 100].map((size) => (
                                                    <SelectItem key={size} value={String(size)}>
                                                        {size}
                                                    </SelectItem>
                                                ))}
                                            </SelectContent>
                                        </Select>
                                    </div>
                                )}
                            </div>
                            {mode === 'pages' ? (
                                <div className="flex items-center gap-1 sm:gap-2">
                                    <Button
                                        variant="ghost"
                                        size="icon-sm"
                                        disabled={page <= 1}
                                        aria-label={__('Previous')}
                                        onClick={() => goToPage(page - 1)}
                                    >
                                        <ChevronLeft />
                                    </Button>
                                    <span className="hidden text-xs text-muted-foreground sm:inline">{__('Page')}</span>
                                    <Input
                                        value={pageInput}
                                        placeholder={String(page)}
                                        className="h-7 w-12 text-center text-xs"
                                        onChange={(event) => setPageInput(event.target.value)}
                                        onBlur={() => goToPage(parseInt(pageInput || String(page), 10))}
                                        onKeyDown={(event) => event.key === 'Enter' && event.currentTarget.blur()}
                                    />
                                    <span className="text-xs text-muted-foreground">
                                        {__('of')} <span className="font-medium text-foreground">{totalPages}</span>
                                    </span>
                                    <Button
                                        variant="ghost"
                                        size="icon-sm"
                                        disabled={page >= totalPages}
                                        aria-label={__('Next')}
                                        onClick={() => goToPage(page + 1)}
                                    >
                                        <ChevronRight />
                                    </Button>
                                </div>
                            ) : (
                                <div className="text-xs text-muted-foreground">
                                    {__(':loaded of :total channels loaded', { loaded: order.length, total })}
                                </div>
                            )}
                            <div className="w-8" />
                        </div>
                    )}
                </div>
            )}

            {viewer.channel_url && (
                <ChannelEditDialog
                    url={editing === null ? null : viewer.channel_url.replace('{id}', String(editing))}
                    onClose={() => setEditing(null)}
                />
            )}
        </div>
    );
}

/** A programme on its channel's row, placed by its time on the viewed day, with its details on hover. */
function ProgrammeBlock({ programme, dayStart, dayEnd, isToday }: { programme: Programme; dayStart: Date; dayEnd: Date; isToday: boolean }) {
    const start = new Date(programme.start);
    const stop = programmeEnd(programme);
    if (stop < dayStart || start > dayEnd) {
        return null;
    }
    const clippedStart = start < dayStart ? dayStart : start;
    const clippedStop = stop > dayEnd ? dayEnd : stop;
    const left = ((clippedStart.getTime() - dayStart.getTime()) / 3600000) * HOUR_WIDTH;
    const width = Math.max(((clippedStop.getTime() - clippedStart.getTime()) / 3600000) * HOUR_WIDTH, 60);
    const now = new Date();
    const tone =
        isToday && start <= now && stop >= now
            ? 'border-primary bg-primary/25 hover:bg-primary/35'
            : start > now || !isToday
              ? 'border-primary/30 bg-primary/10 hover:bg-primary/20'
              : 'border-border bg-muted hover:bg-muted/70';
    const episode = seasonEpisode(programme);

    return (
        <Tooltip>
            <TooltipTrigger asChild>
                <div className={cn('absolute inset-y-0.5 cursor-default overflow-hidden rounded border shadow-xs', tone)} style={{ left, width }}>
                    <div className="flex h-full flex-col justify-center p-2">
                        <div className="truncate text-xs leading-tight font-medium">{programme.title}</div>
                        <div className="truncate text-xs text-muted-foreground">{formatProgrammeTime(programme)}</div>
                    </div>
                    {programme.new && (
                        <span className="absolute top-0.5 right-0.5 rounded-xl bg-muted-foreground px-1 text-[10px] leading-none text-background">
                            {__('New')}
                        </span>
                    )}
                </div>
            </TooltipTrigger>
            <TooltipContent className="max-w-sm">
                <div className="grid gap-1">
                    <p className="font-semibold">{programme.title}</p>
                    <small>{formatProgrammeTime(programme)}</small>
                    {programme.new && <small>{__('New Episode')}</small>}
                    {episode && <small>{episode}</small>}
                    {programme.desc?.trim() && <p>{programme.desc}</p>}
                    {programme.category?.trim() && <small>{__('Category: :category', { category: programme.category })}</small>}
                </div>
            </TooltipContent>
        </Tooltip>
    );
}

/** The guide's Edit Channel dialog: an EPG channel's icon, display name and name overrides. */
function ChannelEditDialog({ url, onClose }: { url: string | null; onClose: () => void }) {
    const [values, setValues] = useState<ChannelValues | null>(null);
    const [form, setForm] = useState({ icon_custom: '', display_name_custom: '', name_custom: '' });
    const [errors, setErrors] = useState<Record<string, string>>({});
    const [saving, setSaving] = useState(false);

    useEffect(() => {
        setValues(null);
        setErrors({});
        if (!url) {
            return;
        }
        let current = true;
        fetch(`${url}/values`, { headers: { Accept: 'application/json' } })
            .then((response) => (response.ok ? (response.json() as Promise<ChannelValues>) : null))
            .then((found) => {
                if (!current || !found) {
                    return;
                }
                setValues(found);
                setForm({
                    icon_custom: found.icon_custom ?? '',
                    display_name_custom: found.display_name_custom ?? '',
                    name_custom: found.name_custom ?? '',
                });
            });
        return () => {
            current = false;
        };
    }, [url]);

    const save = (event: FormEvent) => {
        event.preventDefault();
        if (!url) {
            return;
        }
        setSaving(true);
        router.put(url, form, {
            preserveScroll: true,
            preserveState: true,
            onSuccess: onClose,
            onError: (found) => setErrors(found),
            onFinish: () => setSaving(false),
        });
    };

    const field = (name: keyof typeof form, label: string, placeholder: string | null | undefined, help: string) => (
        <Field data-invalid={errors[name] ? true : undefined}>
            <FieldLabel htmlFor={`epg-channel-${name}`}>{__(label)}</FieldLabel>
            <Input
                id={`epg-channel-${name}`}
                value={form[name]}
                placeholder={placeholder ?? undefined}
                onChange={(event) => setForm({ ...form, [name]: event.target.value })}
            />
            <FieldDescription>{__(help)}</FieldDescription>
            {errors[name] && <FieldError>{errors[name]}</FieldError>}
        </Field>
    );

    return (
        <Dialog open={url !== null} onOpenChange={(open) => !open && onClose()}>
            <DialogContent scrollBody className="max-h-[calc(100svh-2rem)] sm:max-w-xl">
                <DialogHeader>
                    <DialogTitle>{__('Edit Channel')}</DialogTitle>
                    <DialogDescription className="sr-only">{__('Edit Channel')}</DialogDescription>
                </DialogHeader>
                {values === null ? (
                    <div className="flex justify-center p-6">
                        <Spinner className="size-5" />
                    </div>
                ) : (
                    <form id="epg-channel-edit" className="grid gap-4" onSubmit={save}>
                        {field('icon_custom', 'Icon', values.icon, 'Leave empty to use provider icon.')}
                        {field('display_name_custom', 'Display Name', values.display_name, 'Leave empty to use provider display name.')}
                        {field('name_custom', 'Name', values.name, 'Leave empty to use provider name.')}
                    </form>
                )}
                <DialogFooter>
                    <Button variant="outline" onClick={onClose}>
                        {__('Cancel')}
                    </Button>
                    <Button type="submit" form="epg-channel-edit" disabled={values === null || saving}>
                        {saving && <Spinner />}
                        {__('Save changes')}
                    </Button>
                </DialogFooter>
            </DialogContent>
        </Dialog>
    );
}
