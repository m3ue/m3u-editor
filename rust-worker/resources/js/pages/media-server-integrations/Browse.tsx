import { Head, router } from '@inertiajs/react';
import { ArrowLeft, ChevronDown, Clock, Film, Layers, LoaderCircle, PlusCircle, Search, Star, TriangleAlert, Tv, X } from 'lucide-react';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { toast } from 'sonner';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { Checkbox } from '@/components/ui/checkbox';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Sheet, SheetContent, SheetDescription, SheetTitle } from '@/components/ui/sheet';
import { Switch } from '@/components/ui/switch';
import { PageHeader } from '@/layouts/app-layout';
import { fetchJson } from '@/lib/http';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type PageProps } from '@/wayfinder/pages';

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

function TitleCard({ item, selection, onOpen }: { item: Meta; selection: Selection; onOpen: (item: Picked) => void }) {
    const type = String(item.type ?? 'movie');
    const isSeries = type === 'series';
    // Only movies and series can be added to the library
    const selectable = selection.canSelect && (type === 'movie' || isSeries);
    const picked = { type, id: String(item.id) };
    const key = `${type}:${picked.id}`;
    const selected = selectable && selection.has(key);

    return (
        <div
            role="button"
            tabIndex={0}
            onClick={() => (selectable && selection.any ? selection.toggle(picked) : onOpen(picked))}
            onKeyDown={(event) => event.key === 'Enter' && onOpen(picked)}
            className={cn(
                'group relative cursor-pointer overflow-hidden rounded-lg bg-muted shadow-sm transition-shadow hover:shadow-xl',
                selected && 'ring-4 ring-primary',
            )}
        >
            <div className="relative aspect-[2/3]">
                {selectable && (
                    <label
                        onClick={(event) => event.stopPropagation()}
                        className="absolute top-1 right-1 z-10 flex cursor-pointer items-center justify-center rounded-md bg-black/60 p-2.5 hover:bg-black/80"
                        title={__('Select')}
                    >
                        <Checkbox className="size-5" checked={selected} onCheckedChange={() => selection.toggle(picked)} />
                    </label>
                )}
                {item.poster ? (
                    <img src={item.poster} alt={item.name ?? ''} className="size-full object-cover" loading="lazy" />
                ) : (
                    <div className="flex size-full items-center justify-center">
                        {isSeries ? <Tv className="size-10 text-muted-foreground" /> : <Film className="size-10 text-muted-foreground" />}
                    </div>
                )}
                <span className="absolute top-2 left-2 rounded bg-black/60 px-1.5 py-0.5 text-xs font-semibold text-white">
                    {isSeries ? __('Series') : __('Movie')}
                </span>
                {item.imdbRating ? (
                    <span className="absolute right-2 bottom-2 flex items-center gap-0.5 rounded bg-black/70 px-1.5 py-0.5 text-xs font-semibold text-yellow-400">
                        <Star className="size-3 fill-current" />
                        {item.imdbRating}
                    </span>
                ) : null}
                <div className="absolute inset-0 flex flex-col justify-end gap-1 bg-gradient-to-t from-black/95 via-black/65 to-black/20 p-3 opacity-0 transition-opacity group-hover:opacity-100">
                    <h3 className="line-clamp-2 text-sm leading-tight font-semibold text-white">
                        {item.name ?? ''}
                        {item.releaseInfo ? <span className="font-normal text-white/60"> ({item.releaseInfo})</span> : null}
                    </h3>
                    {item.description && <p className="line-clamp-2 text-xs text-white/55">{item.description}</p>}
                </div>
            </div>
        </div>
    );
}

function TitleGrid({ items, selection, onOpen }: { items: Meta[]; selection: Selection; onOpen: (item: Picked) => void }) {
    return (
        <div className="grid grid-cols-2 gap-3 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5">
            {items.map((item) => (
                <TitleCard key={`${item.id}-${item.type ?? ''}`} item={item} selection={selection} onOpen={onOpen} />
            ))}
        </div>
    );
}

/** A section that collapses, with a count beside its heading (Filament's collapsible section). */
function Section({ title, icon, count, children }: { title: string; icon: React.ReactNode; count?: number; children: React.ReactNode }) {
    const [open, setOpen] = useState(true);
    return (
        <Collapsible open={open} onOpenChange={setOpen} asChild>
            <Card className="gap-3 py-3">
                <CardHeader className="px-4">
                    <CollapsibleTrigger className="flex w-full items-center gap-2 text-left">
                        <span className="text-muted-foreground [&_svg]:size-5">{icon}</span>
                        <CardTitle className="text-base">{title}</CardTitle>
                        {count !== undefined && count > 0 && <Badge variant="secondary">{count}</Badge>}
                        <ChevronDown className={cn('ml-auto size-4 transition-transform', !open && '-rotate-90')} />
                    </CollapsibleTrigger>
                </CardHeader>
                <CollapsibleContent>
                    <CardContent className="px-4">{children}</CardContent>
                </CollapsibleContent>
            </Card>
        </Collapsible>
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
            <Section title={catalog.name} icon={catalog.kind === 'movie' ? <Film /> : <Tv />} count={pending ? undefined : items.length}>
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
                        <TitleGrid items={items} selection={selection} onOpen={onOpen} />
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
            </Section>
        </div>
    );
}

/**
 * A title's details (`aiostreams-detail`): its artwork and information, its cast, and for a
 * series its seasons and episodes, with the episodes picked to add. Watching waits for the
 * in-app player.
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
        <Sheet open={picked !== null} onOpenChange={(open) => !open && onClose()}>
            <SheetContent className="w-full gap-0 overflow-hidden p-0 sm:max-w-lg">
                <SheetTitle className="sr-only">{meta?.name ?? __('Details')}</SheetTitle>
                <SheetDescription className="sr-only">{meta?.description ?? ''}</SheetDescription>
                {loading || !meta ? (
                    <div className="flex flex-1 items-center justify-center">
                        <LoaderCircle className="size-5 animate-spin text-primary" />
                    </div>
                ) : (
                    <>
                        {meta.background ? (
                            <div className="relative h-44 shrink-0 overflow-hidden">
                                <img src={meta.background} alt="" className="size-full object-cover" />
                                <div className="absolute inset-0 bg-gradient-to-t from-gray-900 via-gray-900/60 to-gray-900/10" />
                                <div className="absolute inset-x-0 bottom-0 px-4 pr-12 pb-3">
                                    <h2 className="line-clamp-2 text-base leading-snug font-bold text-white">{meta.name}</h2>
                                    {meta.releaseInfo ? <span className="text-xs text-white/60">{meta.releaseInfo}</span> : null}
                                </div>
                            </div>
                        ) : (
                            <div className="shrink-0 border-b px-4 py-3 pr-12">
                                <h2 className="truncate text-base font-semibold">{meta.name}</h2>
                            </div>
                        )}

                        <div className="flex-1 overflow-y-auto">
                            <div className="flex gap-3 p-4">
                                {meta.poster ? (
                                    <img
                                        src={meta.poster}
                                        alt={meta.name ?? ''}
                                        className="w-24 shrink-0 self-start rounded-md object-cover shadow-lg"
                                    />
                                ) : (
                                    <div className="flex aspect-[2/3] w-24 shrink-0 items-center justify-center self-start rounded-md bg-muted">
                                        {isSeries ? (
                                            <Tv className="size-8 text-muted-foreground" />
                                        ) : (
                                            <Film className="size-8 text-muted-foreground" />
                                        )}
                                    </div>
                                )}
                                <div className="min-w-0 flex-1 space-y-1.5 pt-0.5">
                                    {meta.imdbRating ? (
                                        <div className="flex items-center gap-1.5">
                                            <Star className="size-4 shrink-0 fill-yellow-400 text-yellow-400" />
                                            <span className="text-sm font-bold">{meta.imdbRating}</span>
                                            <span className="text-xs font-semibold tracking-wide text-muted-foreground uppercase">IMDB</span>
                                        </div>
                                    ) : null}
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
                                </div>
                            </div>

                            {meta.description && <p className="-mt-1 px-4 pb-4 text-sm leading-relaxed text-muted-foreground">{meta.description}</p>}

                            <div className="space-y-4 px-4 pb-4">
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
                                                        {canAdd && (
                                                            <Checkbox
                                                                className="shrink-0"
                                                                checked={selected.has(key)}
                                                                onCheckedChange={() => toggle(key)}
                                                            />
                                                        )}
                                                        <div className={cn('flex min-w-0 flex-1 items-start gap-3', !episode.aired && 'opacity-40')}>
                                                            <div className="relative aspect-video w-28 shrink-0 overflow-hidden rounded-md bg-muted">
                                                                {episode.thumbnail ? (
                                                                    <img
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
                                                                            episode.aired
                                                                                ? 'text-muted-foreground'
                                                                                : 'font-medium text-amber-600 dark:text-amber-400',
                                                                        )}
                                                                    >
                                                                        {episode.aired
                                                                            ? episode.released
                                                                            : __('Airs :date', { date: episode.released })}
                                                                    </p>
                                                                )}
                                                                {episode.overview && (
                                                                    <p className="mt-1 line-clamp-2 text-xs text-muted-foreground">
                                                                        {episode.overview}
                                                                    </p>
                                                                )}
                                                            </div>
                                                            {!episode.aired && <Clock className="mt-0.5 size-5 shrink-0 text-muted-foreground" />}
                                                        </div>
                                                    </div>
                                                );
                                            })}
                                        </div>
                                    </div>
                                )}
                            </div>
                        </div>

                        {canAdd && addable && (
                            <div className="shrink-0 border-t bg-muted/40 px-4 py-3">
                                <Button variant="outline" className="w-full" onClick={onAdd}>
                                    <PlusCircle />
                                    {isSeries ? __('Add Series to Library') : __('Add to Library')}
                                </Button>
                            </div>
                        )}
                    </>
                )}
            </SheetContent>
        </Sheet>
    );
}

/** An AIOStreams server's Browse Catalog page (`ViewAioStreamsCatalog`, `AioStreamsBrowse`). */
export default function Browse({
    server,
    catalogs,
    profiles,
    max_items,
    max_series_with_latest_season,
}: PageProps<'media-server-integrations/Browse'>) {
    const base = `/media-server-integrations/${server.id}/browse`;
    const canAdd = true;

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
            <Head title={server.name} />
            <PageHeader
                title={server.name}
                actions={
                    <Button variant="outline" size="sm" onClick={() => router.visit(server.edit_url)}>
                        <ArrowLeft />
                        {__('Back to Media Server')}
                    </Button>
                }
            />
            <div className="space-y-6 p-4 pb-24">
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
                    <Section title={__('Search Results')} icon={<Search />} count={searching ? undefined : results.length}>
                        {searching ? (
                            <div className="flex items-center justify-center gap-3 py-10">
                                <LoaderCircle className="size-5 animate-spin text-primary" />
                                <span className="text-sm text-muted-foreground">{__('Searching...')}</span>
                            </div>
                        ) : results.length > 0 ? (
                            <TitleGrid items={results} selection={selection} onOpen={open} />
                        ) : (
                            <div className="flex flex-col items-center justify-center py-10 text-center">
                                <Search className="size-10 text-muted-foreground/50" />
                                <h4 className="mt-2 text-sm font-medium">{__('No results found')}</h4>
                            </div>
                        )}
                    </Section>
                ) : visible.length === 0 ? (
                    <div className="flex flex-col items-center justify-center py-12 text-center">
                        <Film className="size-10 text-muted-foreground/50" />
                        <h4 className="mt-2 text-sm font-medium">{__('No catalogs available')}</h4>
                    </div>
                ) : (
                    <div className="space-y-6">
                        {visible.map((catalog) => (
                            <CatalogRow
                                key={`${catalog.id}-${catalog.kind}-${typeFilter}`}
                                base={base}
                                catalog={catalog}
                                selection={selection}
                                onOpen={open}
                            />
                        ))}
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
                seasonLoading={seasonLoading}
            />

            <Dialog open={addOpen} onOpenChange={setAddOpen}>
                <DialogContent className="sm:max-w-md">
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
                <DialogContent className="sm:max-w-md">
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
