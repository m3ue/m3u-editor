import { Head, router } from '@inertiajs/react';
import {
    ArrowLeft,
    ChevronDown,
    Clock,
    Film,
    History,
    Layers,
    LoaderCircle,
    Play,
    PlusCircle,
    Search,
    Star,
    TriangleAlert,
    Tv,
    X,
} from 'lucide-react';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { toast } from 'sonner';

import { TitleCard, TitleDetailSheet, TitleGrid, TitleSection } from '@/components/media/title-browser';
import { openPlayer } from '@/components/player/store';
import { HeaderIconButton } from '@/components/resource/action-button';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import { Switch } from '@/components/ui/switch';
import { PageHeader } from '@/layouts/app-layout';
import { fetchJson } from '@/lib/http';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type BrowseCatalog, type ContinueWatching, type PageProps, type PlayerItem } from '@/wayfinder/pages';

/** A Stremio meta, as the addon sends it. */
interface Meta {
    id?: string;
    type?: string;
    name?: string;
    poster?: string;
    background?: string;
    description?: string;
    releaseInfo?: string | number;
    imdbRating?: string | number;
    genres?: string[];
    runtime?: string;
    director?: string | string[];
    cast?: (string | { name?: string })[];
}

interface Episode {
    episode: number;
    title: string | null;
    overview: string | null;
    thumbnail: string | null;
    released: string | null;
    aired: boolean;
}

interface Detail {
    meta: Meta | null;
    seasons: number[];
    season: number | null;
    episodes: Episode[];
}

interface Picked {
    type: string;
    id: string;
}

/** A release to play (`TitleStreams` from the `streams` route). */
interface Source {
    name: string;
    details: string | null;
    item: PlayerItem;
}

interface Sources {
    streams: Source[];
    message: string | null;
}

/** The source picker's state: what it's for, and its releases once they've loaded. */
interface Picker {
    label: string;
    loading: boolean;
    sources: Source[];
    message: string | null;
}

type TypeFilter = 'all' | 'movie' | 'series';

/** Laravel's `trans_choice()` for a two-form line. */
function choice(key: string, count: number, replace: Record<string, string | number> = {}): string {
    const forms = __(key, { count, ...replace }).split('|');
    return count === 1 ? forms[0] : (forms[1] ?? forms[0]);
}

const DEFAULT_PROFILE = 'default';

/** The match profile select (`AioStreamsRescanAction::profileSelect()`), "Integration default" first. */
function ProfileSelect({
    profiles,
    value,
    onChange,
    help,
}: {
    profiles: [string, string][];
    value: string;
    onChange: (value: string) => void;
    help: string;
}) {
    return (
        <div className="grid gap-2">
            <Label>{__('Match profile')}</Label>
            <Select value={value} onValueChange={onChange}>
                <SelectTrigger className="w-full">
                    <SelectValue />
                </SelectTrigger>
                <SelectContent>
                    <SelectItem value={DEFAULT_PROFILE}>{__('Integration default')}</SelectItem>
                    {profiles.map(([id, name]) => (
                        <SelectItem key={id} value={id}>
                            {name}
                        </SelectItem>
                    ))}
                </SelectContent>
            </Select>
            <p className="text-xs text-muted-foreground">{__(help)}</p>
        </div>
    );
}

/** The selection of titles to add in bulk, kept in the browser until it's added. */
interface Selection {
    canSelect: boolean;
    max: number;
    has: (key: string) => boolean;
    any: boolean;
    toggle: (item: Picked) => void;
}

/** A catalog title as the shared card, with its selection checkbox. */
function CatalogTitle({ item, selection, onOpen }: { item: Meta; selection: Selection; onOpen: (item: Picked) => void }) {
    const type = String(item.type ?? 'movie');
    const isSeries = type === 'series';
    // Only movies and series can be added to the library
    const selectable = selection.canSelect && (type === 'movie' || isSeries);
    const picked = { type, id: String(item.id) };
    const key = `${type}:${picked.id}`;
    const selected = selectable && selection.has(key);

    return (
        <TitleCard
            title={item.name ?? ''}
            year={item.releaseInfo}
            poster={item.poster}
            series={isSeries}
            rating={item.imdbRating}
            description={item.description}
            selected={selected}
            corner={
                selectable ? (
                    <label
                        onClick={(event) => event.stopPropagation()}
                        className="flex cursor-pointer items-center justify-center rounded-md bg-black/60 p-2.5 hover:bg-black/80"
                        title={__('Select')}
                    >
                        <Checkbox className="size-5" checked={selected} onCheckedChange={() => selection.toggle(picked)} />
                    </label>
                ) : null
            }
            onOpen={() => (selectable && selection.any ? selection.toggle(picked) : onOpen(picked))}
        />
    );
}

function CatalogGrid({ items, selection, onOpen }: { items: Meta[]; selection: Selection; onOpen: (item: Picked) => void }) {
    return (
        <TitleGrid>
            {items.map((item) => (
                <CatalogTitle key={`${item.id}-${item.type ?? ''}`} item={item} selection={selection} onOpen={onOpen} />
            ))}
        </TitleGrid>
    );
}

/**
 * A catalog row (`AioStreamsCatalogRow`): its first page loads once it scrolls into view, and
 * "Load more" asks for the next by its `skip` offset. A page that adds nothing new ends the
 * paging, so a catalog that ignores `skip` can't loop.
 */
function CatalogRow({
    base,
    catalog,
    selection,
    onOpen,
}: {
    base: string;
    catalog: PageProps<'media-server-integrations/Browse'>['catalogs'][number];
    selection: Selection;
    onOpen: (item: Picked) => void;
}) {
    const ref = useRef<HTMLDivElement>(null);
    const [items, setItems] = useState<Meta[]>([]);
    const [loaded, setLoaded] = useState(false);
    const [pending, setPending] = useState(true);
    const [failed, setFailed] = useState(false);
    const [skip, setSkip] = useState(0);
    const [hasMore, setHasMore] = useState(false);
    const [loadingMore, setLoadingMore] = useState(false);

    const fetchPage = useCallback(
        async (offset: number): Promise<Meta[] | null> => {
            const query = new URLSearchParams({ type: catalog.kind, id: catalog.id, skip: String(offset) });
            try {
                const response = await fetchJson(`${base}/catalog?${query}`);
                if (!response.ok) {
                    return null;
                }
                return ((await response.json()) as { items: Meta[] | null }).items;
            } catch {
                return null;
            }
        },
        [base, catalog.id, catalog.kind],
    );

    const append = useCallback((page: Meta[]) => {
        setSkip((current) => current + page.length);
        setItems((current) => {
            const known = new Set(current.map((item) => item.id));
            const fresh = page.filter((item) => !known.has(item.id));
            setHasMore(fresh.length > 0);
            return [...current, ...fresh];
        });
    }, []);

    useEffect(() => {
        const element = ref.current;
        if (!element || loaded) {
            return;
        }
        const observer = new IntersectionObserver((entries) => {
            if (!entries.some((entry) => entry.isIntersecting)) {
                return;
            }
            observer.disconnect();
            setLoaded(true);
            fetchPage(0).then((page) => {
                setPending(false);
                if (page === null) {
                    setFailed(true);
                    return;
                }
                append(page);
            });
        });
        observer.observe(element);
        return () => observer.disconnect();
    }, [append, fetchPage, loaded]);

    const loadMore = async () => {
        setLoadingMore(true);
        const page = await fetchPage(skip);
        setLoadingMore(false);
        if (page === null) {
            toast.error(__('Failed to load more items'));
            return;
        }
        append(page);
    };

    return (
        <div ref={ref}>
            <TitleSection title={catalog.name} icon={catalog.kind === 'movie' ? <Film /> : <Tv />} count={pending ? undefined : items.length}>
                {pending ? (
                    <div className="flex items-center justify-center py-10">
                        <LoaderCircle className="size-5 animate-spin text-primary" />
                    </div>
                ) : failed ? (
                    <div className="flex flex-col items-center justify-center py-6 text-center">
                        <TriangleAlert className="size-8 text-muted-foreground/50" />
                        <p className="mt-2 text-xs text-muted-foreground">{__('Failed to load this catalog')}</p>
                    </div>
                ) : items.length === 0 ? (
                    <p className="py-4 text-center text-xs text-muted-foreground">{__('No items in this catalog')}</p>
                ) : (
                    <>
                        <CatalogGrid items={items} selection={selection} onOpen={onOpen} />
                        {hasMore && (
                            <div className="mt-4 flex justify-center border-t pt-3">
                                <Button variant="outline" size="sm" onClick={loadMore} disabled={loadingMore}>
                                    {loadingMore ? <LoaderCircle className="animate-spin" /> : <ChevronDown />}
                                    {__('Load more')}
                                </Button>
                            </div>
                        )}
                    </>
                )}
            </TitleSection>
        </div>
    );
}

/**
 * A title's details (`aiostreams-detail`): its artwork and information, its cast, and for a
 * series its seasons and episodes, with the episodes picked to add, and Watch on a movie or an
 * aired episode, which picks a release to play in the in-app player.
 */
function DetailSheet({
    picked,
    detail,
    loading,
    base,
    canAdd,
    onClose,
    onAdd,
    onSeason,
    onWatch,
    seasonLoading,
}: {
    picked: Picked | null;
    detail: Detail | null;
    loading: boolean;
    base: string;
    canAdd: boolean;
    onClose: () => void;
    onAdd: () => void;
    onSeason: (season: number) => void;
    /** Looks up the title's (or an episode's) releases to pick one to play. */
    onWatch: (season?: number, episode?: number) => void;
    seasonLoading: boolean;
}) {
    const [selected, setSelected] = useState<Set<string>>(new Set());
    const [adding, setAdding] = useState(false);
    useEffect(() => setSelected(new Set()), [picked?.id]);

    const meta = detail?.meta ?? null;
    const isSeries = picked?.type === 'series';
    const season = detail?.season ?? null;
    const episodes = detail?.episodes ?? [];
    const keys = episodes.map((episode) => `${season}:${episode.episode}`);
    const allSelected = keys.length > 0 && keys.every((key) => selected.has(key));
    const addable = picked?.type === 'movie' || isSeries;

    const toggle = (key: string) =>
        setSelected((current) => {
            const next = new Set(current);
            if (next.has(key)) {
                next.delete(key);
            } else {
                next.add(key);
            }
            return next;
        });
    const toggleSeason = () =>
        setSelected((current) => {
            const next = new Set(current);
            keys.forEach((key) => (allSelected ? next.delete(key) : next.add(key)));
            return next;
        });
    const addSelected = () => {
        if (!picked) {
            return;
        }
        setAdding(true);
        router.post(
            `${base}/episodes`,
            { id: picked.id, episodes: [...selected] },
            {
                preserveScroll: true,
                preserveState: true,
                onSuccess: () => setSelected(new Set()),
                onFinish: () => setAdding(false),
            },
        );
    };

    const directors = meta?.director ? (Array.isArray(meta.director) ? meta.director : [meta.director]) : [];
    const cast = Array.isArray(meta?.cast) ? meta.cast : [];

    return (
        <TitleDetailSheet
            open={picked !== null}
            onClose={onClose}
            loading={loading || !meta}
            detail={
                meta
                    ? {
                          title: meta.name ?? '',
                          year: meta.releaseInfo,
                          description: meta.description,
                          poster: meta.poster,
                          backdrop: meta.background,
                          series: isSeries,
                          rating: meta.imdbRating ? { value: meta.imdbRating, source: 'IMDB' } : null,
                          facts: (
                              <>
                                  {meta.genres && meta.genres.length > 0 && (
                                      <p className="text-xs text-muted-foreground">{meta.genres.slice(0, 4).join(' · ')}</p>
                                  )}
                                  {meta.runtime && (
                                      <p className="flex items-center gap-1 text-xs text-muted-foreground">
                                          <Clock className="size-3.5 shrink-0" />
                                          {meta.runtime}
                                      </p>
                                  )}
                                  {directors.length > 0 && (
                                      <p className="text-xs text-muted-foreground">
                                          {__('Director')}: {directors.join(', ')}
                                      </p>
                                  )}
                              </>
                          ),
                      }
                    : null
            }
            footer={
                (!isSeries && meta) || (canAdd && addable) ? (
                    <div className="flex flex-col gap-2">
                        {!isSeries && meta && (
                            <Button className="w-full" onClick={() => onWatch()}>
                                <Play />
                                {__('Watch')}
                            </Button>
                        )}
                        {canAdd && addable && (
                            <Button variant="outline" className="w-full" onClick={onAdd}>
                                <PlusCircle />
                                {isSeries ? __('Add Series to Library') : __('Add to Library')}
                            </Button>
                        )}
                    </div>
                ) : null
            }
        >
            {cast.length > 0 && (
                <Collapsible className="rounded-lg border">
                    <CollapsibleTrigger className="flex w-full items-center gap-2 px-3 py-2 text-left text-sm font-semibold">
                        {__('Cast')}
                        <Badge variant="secondary">{cast.length}</Badge>
                        <ChevronDown className="ml-auto size-4" />
                    </CollapsibleTrigger>
                    <CollapsibleContent className="flex flex-wrap gap-1.5 px-3 pb-3">
                        {cast.map((member, index) => (
                            <Badge key={index} variant="secondary">
                                {typeof member === 'string' ? member : (member.name ?? '')}
                            </Badge>
                        ))}
                    </CollapsibleContent>
                </Collapsible>
            )}

            {isSeries && detail && detail.seasons.length > 0 && (
                <div>
                    <div className="mb-2 flex items-center justify-between gap-2">
                        <h3 className="text-sm font-semibold">{__('Episodes')}</h3>
                        <div className="flex flex-wrap justify-end gap-1.5">
                            {detail.seasons.map((number) => (
                                <Button
                                    key={number}
                                    size="xs"
                                    variant={number === season ? 'default' : 'outline'}
                                    disabled={seasonLoading}
                                    onClick={() => number !== season && onSeason(number)}
                                >
                                    {number === 0 ? __('Specials') : __('S:n', { n: number })}
                                </Button>
                            ))}
                        </div>
                    </div>

                    {canAdd && (
                        <div className="mb-2 flex items-center justify-between px-0.5">
                            <label className="flex cursor-pointer items-center gap-2 text-xs text-muted-foreground">
                                <Checkbox checked={allSelected} onCheckedChange={toggleSeason} />
                                {__('Select all in this season')}
                            </label>
                            <Button size="xs" disabled={selected.size === 0 || adding} onClick={addSelected}>
                                {adding ? <LoaderCircle className="animate-spin" /> : <PlusCircle />}
                                {__('Add Selected (:count)', { count: selected.size })}
                            </Button>
                        </div>
                    )}

                    <div className={cn('divide-y overflow-hidden rounded-lg border', seasonLoading && 'opacity-50')}>
                        {episodes.map((episode) => {
                            const key = `${season}:${episode.episode}`;
                            return (
                                <div key={key} className="flex items-center gap-3 p-3 hover:bg-muted/50">
                                    {canAdd && <Checkbox className="shrink-0" checked={selected.has(key)} onCheckedChange={() => toggle(key)} />}
                                    <div className={cn('flex min-w-0 flex-1 items-start gap-3', !episode.aired && 'opacity-40')}>
                                        <div className="relative aspect-video w-28 shrink-0 overflow-hidden rounded-md bg-muted">
                                            {episode.thumbnail ? (
                                                <img
                                                    data-placeholder="episode"
                                                    src={episode.thumbnail}
                                                    alt=""
                                                    className="size-full object-cover"
                                                    loading="lazy"
                                                />
                                            ) : (
                                                <div className="flex size-full items-center justify-center">
                                                    <Tv className="size-6 text-muted-foreground" />
                                                </div>
                                            )}
                                        </div>
                                        <div className="min-w-0 flex-1 pt-0.5">
                                            <p className="text-xs leading-snug font-semibold">
                                                {__('E:n', { n: episode.episode })}
                                                {episode.title ? ` · ${episode.title}` : ''}
                                            </p>
                                            {episode.released && (
                                                <p
                                                    className={cn(
                                                        'mt-0.5 text-[11px]',
                                                        episode.aired ? 'text-muted-foreground' : 'font-medium text-amber-600 dark:text-amber-400',
                                                    )}
                                                >
                                                    {episode.aired ? episode.released : __('Airs :date', { date: episode.released })}
                                                </p>
                                            )}
                                            {episode.overview && (
                                                <p className="mt-1 line-clamp-2 text-xs text-muted-foreground">{episode.overview}</p>
                                            )}
                                        </div>
                                        {!episode.aired && <Clock className="mt-0.5 size-5 shrink-0 text-muted-foreground" />}
                                    </div>
                                    {episode.aired && season !== null && (
                                        <Button
                                            size="icon-sm"
                                            variant="ghost"
                                            className="shrink-0"
                                            aria-label={__('Watch')}
                                            onClick={() => onWatch(season, episode.episode)}
                                        >
                                            <Play />
                                        </Button>
                                    )}
                                </div>
                            );
                        })}
                    </div>
                </div>
            )}
        </TitleDetailSheet>
    );
}

/** A title started from the catalog (`getContinueWatchingProperty()`'s card): where it got to, and a click picks it up again. */
function ContinueCard({ item, onResume }: { item: ContinueWatching; onResume: (item: ContinueWatching) => void }) {
    const badge = 'rounded bg-black/70 px-1.5 py-0.5 text-xs font-medium text-white';
    return (
        <button
            type="button"
            className="group w-64 shrink-0 overflow-hidden rounded-lg border bg-muted text-left shadow-sm transition-shadow hover:shadow-lg focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
            onClick={() => onResume(item)}
        >
            <div className="relative aspect-video">
                {item.image ? (
                    <img data-placeholder="episode" src={item.image} alt={item.title} className="size-full object-cover" loading="lazy" />
                ) : (
                    <div className="flex size-full items-center justify-center">
                        <Film className="size-8 text-muted-foreground" />
                    </div>
                )}
                <span className="absolute top-2 right-2 rounded bg-primary px-1.5 py-0.5 text-xs font-semibold text-primary-foreground">
                    {item.percent}%
                </span>
                <div className="absolute bottom-2 left-2">
                    {item.season !== null ? (
                        <span className={badge}>{__('S:s E:e', { s: item.season, e: item.episode ?? 0 })}</span>
                    ) : (
                        item.year && <span className={badge}>{item.year}</span>
                    )}
                </div>
                <div className="absolute right-2 bottom-2 flex items-center gap-1">
                    {item.rating && (
                        <span className={cn(badge, 'flex items-center gap-0.5 font-semibold text-yellow-400')}>
                            <Star className="size-3 fill-current" />
                            {item.rating}
                        </span>
                    )}
                    {item.duration && <span className={badge}>{item.duration}</span>}
                </div>
                <div className="absolute inset-x-0 bottom-0 h-1 bg-black/40">
                    <div className="h-full bg-primary" style={{ width: `${item.percent}%` }} />
                </div>
                <div className="absolute inset-0 flex items-center justify-center bg-black/30 opacity-0 transition-opacity group-hover:opacity-100">
                    <Play className="size-10 fill-white text-white" />
                </div>
            </div>
            <div className="p-2">
                <p className="truncate text-sm font-medium">{item.title}</p>
                {item.episode_title && <p className="truncate text-xs text-muted-foreground">{item.episode_title}</p>}
            </div>
        </button>
    );
}

/** An AIOStreams server's Browse Catalog page (`ViewAioStreamsCatalog`, `AioStreamsBrowse`). */
export default function Browse({ server, ...props }: PageProps<'media-server-integrations/Browse'>) {
    return (
        <>
            <Head title={server.name} />
            <PageHeader
                title={server.name}
                actions={
                    <HeaderIconButton label={__('Back to Media Server')} href={server.edit_url}>
                        <ArrowLeft />
                    </HeaderIconButton>
                }
            />
            <div className="p-4 pb-24">
                <CatalogBrowser base={`/media-server-integrations/${server.id}/browse`} canAdd {...props} />
            </div>
        </>
    );
}

/**
 * The catalogs, search and title details over `base`'s routes; `canAdd` offers "Add to
 * Library" (the playlist viewer's browser only reads, as the guest mode did).
 */
export function CatalogBrowser({
    base,
    canAdd,
    catalogs,
    profiles,
    max_items,
    max_series_with_latest_season,
    continue_watching,
}: {
    base: string;
    canAdd: boolean;
    catalogs: BrowseCatalog[];
    profiles: [string, string][];
    max_items: number;
    max_series_with_latest_season: number;
    continue_watching: ContinueWatching[];
}) {
    const [typeFilter, setTypeFilter] = useState<TypeFilter>('all');
    const [term, setTerm] = useState('');
    const [searched, setSearched] = useState<string | null>(null);
    const [searching, setSearching] = useState(false);
    const [results, setResults] = useState<Meta[]>([]);

    const [items, setItems] = useState<Record<string, Picked>>({});
    const count = Object.keys(items).length;
    const toggle = useCallback(
        (item: Picked) =>
            setItems((current) => {
                const key = `${item.type}:${item.id}`;
                const next = { ...current };
                if (key in next) {
                    delete next[key];
                } else if (Object.keys(next).length < max_items) {
                    next[key] = item;
                }
                return next;
            }),
        [max_items],
    );
    const selection: Selection = useMemo(
        () => ({ canSelect: canAdd, max: max_items, has: (key) => key in items, any: count > 0, toggle }),
        [canAdd, count, items, max_items, toggle],
    );

    const [picked, setPicked] = useState<Picked | null>(null);
    const [detail, setDetail] = useState<Detail | null>(null);
    const [detailLoading, setDetailLoading] = useState(false);
    const [seasonLoading, setSeasonLoading] = useState(false);

    const [picker, setPicker] = useState<Picker | null>(null);

    const [addOpen, setAddOpen] = useState(false);
    const [bulkOpen, setBulkOpen] = useState(false);
    const [profile, setProfile] = useState(DEFAULT_PROFILE);
    const [latestSeason, setLatestSeason] = useState(false);
    const [posting, setPosting] = useState(false);

    const visible = catalogs.filter((catalog) => typeFilter === 'all' || catalog.kind === typeFilter);

    const search = async (type: TypeFilter = typeFilter) => {
        const value = term.trim();
        if (value.length < 2) {
            setSearched(null);
            setResults([]);
            return;
        }
        setSearched(value);
        setSearching(true);
        try {
            const response = await fetchJson(`${base}/search?${new URLSearchParams({ term: value, type })}`);
            setResults(response.ok ? ((await response.json()) as Meta[]) : []);
        } finally {
            setSearching(false);
        }
    };

    const pickType = (type: TypeFilter) => {
        setTypeFilter(type);
        if (searched !== null) {
            search(type);
        }
    };

    const clearSearch = () => {
        setTerm('');
        setSearched(null);
        setResults([]);
    };

    const open = async (item: Picked) => {
        setPicked(item);
        setDetail(null);
        setDetailLoading(true);
        try {
            const response = await fetchJson(`${base}/detail?${new URLSearchParams({ type: item.type, id: item.id })}`);
            const data = response.ok ? ((await response.json()) as Detail) : null;
            if (!data?.meta) {
                toast.error(__('Failed to load details'));
                setPicked(null);
                return;
            }
            setDetail(data);
        } finally {
            setDetailLoading(false);
        }
    };

    const pickSeason = async (season: number) => {
        if (!picked || !detail) {
            return;
        }
        setSeasonLoading(true);
        try {
            const query = new URLSearchParams({ type: picked.type, id: picked.id, season: String(season) });
            const response = await fetchJson(`${base}/detail?${query}`);
            if (response.ok) {
                const data = (await response.json()) as Detail;
                setDetail({ ...detail, season: data.season, episodes: data.episodes });
            }
        } finally {
            setSeasonLoading(false);
        }
    };

    // `playStream()`: the releases are looked up when asked for, and one is always picked rather
    // than a lone result played, since that's often an addon's placeholder
    const watchTitle = async (target: Picked, title: string, season?: number, episode?: number) => {
        const label =
            season !== undefined && episode !== undefined
                ? `${title} · S${String(season).padStart(2, '0')}E${String(episode).padStart(2, '0')}`
                : title;
        setPicker({ label, loading: true, sources: [], message: null });
        const query = new URLSearchParams({ type: target.type, id: target.id });
        if (season !== undefined && episode !== undefined) {
            query.set('season', String(season));
            query.set('episode', String(episode));
        }
        try {
            const response = await fetchJson(`${base}/streams?${query}`);
            const data = response.ok ? ((await response.json()) as Sources) : null;
            setPicker({
                label,
                loading: false,
                sources: data?.streams ?? [],
                message: data ? data.message : __('Failed to load streams'),
            });
        } catch {
            setPicker({ label, loading: false, sources: [], message: __('Failed to load streams') });
        }
    };

    // The player floats over the page, so the picker and the title's details close for it
    // (`dispatchPlay()`'s `closeDetail()`)
    const watch = (season?: number, episode?: number) => {
        if (picked) {
            void watchTitle(picked, detail?.meta?.name ?? '', season, episode);
        }
    };

    // `resumeWatch()`: straight to the started title's (or episode's) releases; the player then
    // offers to resume where it got to
    const resume = (item: ContinueWatching) =>
        void watchTitle({ type: item.type, id: item.aio_item_id }, item.title, item.season ?? undefined, item.episode ?? undefined);

    const play = (source: Source) => {
        openPlayer(source.item);
        setPicker(null);
        setPicked(null);
    };

    const profileData = () => (profile === DEFAULT_PROFILE ? null : profile);

    const add = () => {
        if (!picked) {
            return;
        }
        setPosting(true);
        router.post(
            `${base}/add`,
            { type: picked.type, id: picked.id, profile_id: profileData() },
            {
                preserveScroll: true,
                preserveState: true,
                onSuccess: () => setAddOpen(false),
                onFinish: () => setPosting(false),
            },
        );
    };

    const startAdd = () => {
        setProfile(DEFAULT_PROFILE);
        if (profiles.length === 0) {
            add();
        } else {
            setAddOpen(true);
        }
    };

    const list = Object.values(items);
    const bulkHasSeries = list.some((item) => item.type === 'series');
    const bulkAdd = () => {
        setPosting(true);
        router.post(
            `${base}/bulk`,
            {
                items: list.map((item) => ({ type: item.type, id: item.id })),
                profile_id: profileData(),
                include_latest_season: bulkHasSeries && latestSeason,
            },
            {
                preserveScroll: true,
                preserveState: true,
                onSuccess: () => {
                    setBulkOpen(false);
                    setItems({});
                },
                onFinish: () => setPosting(false),
            },
        );
    };

    const types: [TypeFilter, string, React.ReactNode][] = [
        ['all', 'All', <Layers key="all" />],
        ['movie', 'Movies', <Film key="movie" />],
        ['series', 'Series', <Tv key="series" />],
    ];

    return (
        <>
            <div className="space-y-6">
                <div className="flex flex-col gap-2 sm:flex-row">
                    <form
                        className="flex flex-1 gap-2"
                        onSubmit={(event) => {
                            event.preventDefault();
                            search();
                        }}
                    >
                        <div className="relative flex-1">
                            <Search className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground" />
                            <Input
                                value={term}
                                onChange={(event) => setTerm(event.target.value)}
                                placeholder={__('Search movies & TV series...')}
                                className="pl-8"
                            />
                        </div>
                        {searched !== null && (
                            <Button type="button" variant="outline" onClick={clearSearch}>
                                <X />
                                {__('Clear')}
                            </Button>
                        )}
                        <Button type="submit" disabled={searching}>
                            {__('Search')}
                        </Button>
                    </form>
                    <div className="flex gap-1.5">
                        {types.map(([value, label, icon]) => (
                            <Button
                                key={value}
                                size="sm"
                                className="h-9"
                                variant={typeFilter === value ? 'default' : 'outline'}
                                onClick={() => pickType(value)}
                            >
                                {icon}
                                {__(label)}
                            </Button>
                        ))}
                    </div>
                </div>

                {searched !== null ? (
                    <TitleSection title={__('Search Results')} icon={<Search />} count={searching ? undefined : results.length}>
                        {searching ? (
                            <div className="flex items-center justify-center gap-3 py-10">
                                <LoaderCircle className="size-5 animate-spin text-primary" />
                                <span className="text-sm text-muted-foreground">{__('Searching...')}</span>
                            </div>
                        ) : results.length > 0 ? (
                            <CatalogGrid items={results} selection={selection} onOpen={open} />
                        ) : (
                            <div className="flex flex-col items-center justify-center py-10 text-center">
                                <Search className="size-10 text-muted-foreground/50" />
                                <h4 className="mt-2 text-sm font-medium">{__('No results found')}</h4>
                            </div>
                        )}
                    </TitleSection>
                ) : (
                    <div className="space-y-6">
                        {continue_watching.length > 0 && (
                            <TitleSection title={__('Continue Watching')} icon={<History />} count={continue_watching.length}>
                                <div className="flex gap-3 overflow-x-auto pb-1">
                                    {continue_watching.map((item) => (
                                        <ContinueCard key={item.id} item={item} onResume={resume} />
                                    ))}
                                </div>
                            </TitleSection>
                        )}
                        {visible.length === 0 ? (
                            <div className="flex flex-col items-center justify-center py-12 text-center">
                                <Film className="size-10 text-muted-foreground/50" />
                                <h4 className="mt-2 text-sm font-medium">{__('No catalogs available')}</h4>
                            </div>
                        ) : (
                            visible.map((catalog) => (
                                <CatalogRow
                                    key={`${catalog.id}-${catalog.kind}-${typeFilter}`}
                                    base={base}
                                    catalog={catalog}
                                    selection={selection}
                                    onOpen={open}
                                />
                            ))
                        )}
                    </div>
                )}
            </div>

            {canAdd && count > 0 && (
                <div className="fixed inset-x-4 bottom-4 z-30 mx-auto flex max-w-xl flex-wrap items-center justify-between gap-3 rounded-xl border bg-popover p-3 shadow-lg">
                    <div className="text-sm font-medium">
                        {__(':count selected', { count })}
                        {count >= max_items && (
                            <span className="ml-1 text-xs font-normal text-muted-foreground">{__('(limit :max per add)', { max: max_items })}</span>
                        )}
                    </div>
                    <div className="flex gap-2">
                        <Button variant="outline" size="sm" onClick={() => setItems({})}>
                            {__('Deselect all')}
                        </Button>
                        <Button
                            size="sm"
                            onClick={() => {
                                setProfile(DEFAULT_PROFILE);
                                setLatestSeason(false);
                                setBulkOpen(true);
                            }}
                        >
                            <PlusCircle />
                            {__('Add to Library')}
                        </Button>
                    </div>
                </div>
            )}

            <DetailSheet
                picked={picked}
                detail={detail}
                loading={detailLoading}
                base={base}
                canAdd={canAdd}
                onClose={() => setPicked(null)}
                onAdd={startAdd}
                onSeason={pickSeason}
                onWatch={watch}
                seasonLoading={seasonLoading}
            />

            <Sheet open={picker !== null} onOpenChange={(open) => !open && setPicker(null)}>
                <SheetContent side="bottom" className="mx-auto max-h-[85svh] w-full gap-0 rounded-t-xl pb-[env(safe-area-inset-bottom)] sm:max-w-2xl">
                    <SheetHeader className="shrink-0 pr-14 pb-3">
                        <SheetTitle>{__('Choose a source')}</SheetTitle>
                        <SheetDescription className="truncate">{picker?.label}</SheetDescription>
                    </SheetHeader>
                    <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-6 pb-6">
                        {picker?.loading ? (
                            <div className="flex items-center justify-center gap-2 py-8 text-sm text-muted-foreground">
                                <LoaderCircle className="size-5 animate-spin" />
                                {__('Loading streams...')}
                            </div>
                        ) : picker && picker.sources.length > 0 ? (
                            <div className="divide-y overflow-hidden rounded-lg border">
                                {picker.sources.map((source, index) => (
                                    <button
                                        key={index}
                                        type="button"
                                        className="flex w-full items-start gap-3 p-3 text-left hover:bg-muted/50 focus-visible:bg-muted/50 focus-visible:outline-none"
                                        onClick={() => play(source)}
                                    >
                                        <Play className="mt-0.5 size-4 shrink-0 text-muted-foreground" />
                                        <span className="min-w-0 flex-1">
                                            <span className="block text-sm font-medium break-words whitespace-pre-line">{source.name}</span>
                                            {source.details && (
                                                <span className="mt-0.5 block text-xs break-words whitespace-pre-line text-muted-foreground">
                                                    {source.details}
                                                </span>
                                            )}
                                        </span>
                                    </button>
                                ))}
                            </div>
                        ) : (
                            <div className="flex items-center gap-2 rounded-lg border p-4 text-sm text-muted-foreground">
                                <TriangleAlert className="size-4 shrink-0" />
                                {picker?.message ?? __('No playable streams found')}
                            </div>
                        )}
                    </div>
                </SheetContent>
            </Sheet>

            <Dialog open={addOpen} onOpenChange={setAddOpen}>
                <DialogContent scrollBody className="max-h-[calc(100svh-2rem)] sm:max-w-md">
                    <DialogHeader>
                        <DialogTitle>{__('Add ":name" to Library', { name: detail?.meta?.name ?? __('Unknown') })}</DialogTitle>
                    </DialogHeader>
                    <ProfileSelect
                        profiles={profiles}
                        value={profile}
                        onChange={setProfile}
                        help="Rules for which streams the auto-matcher picks. Change it later from the title's rescan action."
                    />
                    <DialogFooter>
                        <Button variant="outline" onClick={() => setAddOpen(false)}>
                            {__('Cancel')}
                        </Button>
                        <Button onClick={add} disabled={posting}>
                            {__('Add to Library')}
                        </Button>
                    </DialogFooter>
                </DialogContent>
            </Dialog>

            <Dialog open={bulkOpen} onOpenChange={setBulkOpen}>
                <DialogContent scrollBody className="max-h-[calc(100svh-2rem)] sm:max-w-md">
                    <DialogHeader>
                        <DialogTitle>{choice('Add :count title to Library|Add :count titles to Library', count)}</DialogTitle>
                        <DialogDescription>
                            {__('Titles already in the library are skipped. Streams are resolved in the background.')}
                        </DialogDescription>
                    </DialogHeader>
                    {profiles.length > 0 && (
                        <ProfileSelect
                            profiles={profiles}
                            value={profile}
                            onChange={setProfile}
                            help="Applies to every selected title. The integration default uses its movie or series profile per title."
                        />
                    )}
                    {bulkHasSeries && (
                        <div className="flex items-start gap-3">
                            <Switch id="include_latest_season" checked={latestSeason} onCheckedChange={setLatestSeason} />
                            <div className="grid gap-1">
                                <Label htmlFor="include_latest_season">{__('Include latest season')}</Label>
                                <p className="text-xs text-muted-foreground">
                                    {__(
                                        "Also add every episode of each series' most recent season (up to :max series per add). Otherwise only the series is added, and you pick episodes later.",
                                        { max: max_series_with_latest_season },
                                    )}
                                </p>
                            </div>
                        </div>
                    )}
                    <DialogFooter>
                        <Button variant="outline" onClick={() => setBulkOpen(false)}>
                            {__('Cancel')}
                        </Button>
                        <Button onClick={bulkAdd} disabled={posting}>
                            {__('Add to Library')}
                        </Button>
                    </DialogFooter>
                </DialogContent>
            </Dialog>
        </>
    );
}
