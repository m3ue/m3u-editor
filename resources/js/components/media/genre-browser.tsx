import { ChevronDown, ChevronLeft, ChevronRight, Film, SlidersHorizontal, Sparkles, Tags, Tv, X } from 'lucide-react';
import { type ReactNode, useEffect, useState } from 'react';

import { TitleCard, TitleCardBadge, TitleGrid } from '@/components/media/title-browser';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Spinner } from '@/components/ui/spinner';
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { fetchJson } from '@/lib/http';
import { __ } from '@/lib/i18n';

/** A TMDB title, as the browse rows carry it. */
export interface BrowseItem {
    tmdb_id: number;
    title: string;
    media_type: 'movie' | 'tv';
    year: string | null;
    overview: string | null;
    poster_url: string | null;
    backdrop_url?: string | null;
    vote_average: number | null;
    existsInLibrary: boolean;
    isDownloaded: boolean;
}

interface Choice {
    id: number;
    name: string;
}

interface Filters {
    sort: string;
    year_from: string;
    year_to: string;
    min_rating: string;
    min_votes: string;
    min_runtime: string;
    max_runtime: string;
    language: string;
    region: string;
    providers: number[];
    statuses: number[];
}

const defaults: Filters = {
    sort: 'popularity',
    year_from: '',
    year_to: '',
    min_rating: '',
    min_votes: '',
    min_runtime: '',
    max_runtime: '',
    language: '',
    region: 'US',
    providers: [],
    statuses: [],
};

const languages: [string, string][] = [
    ['en', 'English'],
    ['fr', 'French'],
    ['de', 'German'],
    ['es', 'Spanish'],
    ['pt', 'Portuguese'],
    ['it', 'Italian'],
    ['ja', 'Japanese'],
    ['ko', 'Korean'],
    ['zh', 'Chinese'],
    ['ru', 'Russian'],
    ['ar', 'Arabic'],
    ['hi', 'Hindi'],
    ['nl', 'Dutch'],
    ['sv', 'Swedish'],
    ['pl', 'Polish'],
    ['tr', 'Turkish'],
    ['th', 'Thai'],
];

const regions: [string, string][] = [
    ['US', 'US'],
    ['GB', 'UK'],
    ['CA', 'Canada'],
    ['AU', 'Australia'],
    ['DE', 'Germany'],
    ['FR', 'France'],
    ['ES', 'Spain'],
    ['IT', 'Italy'],
    ['JP', 'Japan'],
    ['KR', 'South Korea'],
    ['BR', 'Brazil'],
    ['MX', 'Mexico'],
    ['NL', 'Netherlands'],
    ['SE', 'Sweden'],
    ['NO', 'Norway'],
    ['IN', 'India'],
];

const statuses: [number, string][] = [
    [0, 'Returning'],
    [2, 'In Production'],
    [3, 'Ended'],
    [4, 'Canceled'],
    [1, 'Planned'],
    [5, 'Pilot'],
];

function toggled(list: number[], id: number): number[] {
    return list.includes(id) ? list.filter((item) => item !== id) : [...list, id];
}

/** A chip to pick or unpick. */
function Chip({ on, onClick, children }: { on: boolean; onClick: () => void; children: ReactNode }) {
    return (
        <Button type="button" size="xs" variant={on ? 'default' : 'outline'} onClick={onClick}>
            {children}
        </Button>
    );
}

function NumberField({
    label,
    value,
    onChange,
    placeholder,
}: {
    label: string;
    value: string;
    onChange: (value: string) => void;
    placeholder?: string;
}) {
    return (
        <div className="grid gap-1">
            <Label className="text-xs">{label}</Label>
            <Input type="number" value={value} placeholder={placeholder} onChange={(event) => onChange(event.target.value)} className="h-8" />
        </div>
    );
}

type Kind = 'movie' | 'tv';

/** The filters that differ from the defaults (the region only counts with a service picked). */
function activeFilterCount(filters: Filters, kind: Kind | null): number {
    const keys = ['sort', 'year_from', 'year_to', 'min_rating', 'min_votes', 'min_runtime', 'max_runtime', 'language'] as const;
    return (
        keys.filter((key) => filters[key] !== defaults[key]).length +
        (filters.providers.length > 0 ? 1 : 0) +
        (kind === 'tv' && filters.statuses.length > 0 ? 1 : 0)
    );
}

/** The filters as they apply to a kind: a movie-only sort falls back to the default. */
function forKind(filters: Filters, kind: Kind): Filters {
    return kind === 'tv' && filters.sort === 'revenue' ? { ...filters, sort: defaults.sort } : filters;
}

function CountBadge({ count }: { count: number }) {
    return count > 0 ? <Badge className="h-4 min-w-4 rounded-full px-1 text-[10px] tabular-nums">{count}</Badge> : null;
}

/** Movies or TV, as a small segmented control. */
function KindTabs({ value, onChange, featured }: { value: Kind | 'featured'; onChange: (value: Kind | 'featured') => void; featured?: boolean }) {
    return (
        <Tabs value={value} onValueChange={(next) => onChange(next as Kind | 'featured')}>
            <TabsList>
                {featured ? (
                    <TabsTrigger value="featured">
                        <Sparkles />
                        {__('Featured')}
                    </TabsTrigger>
                ) : null}
                <TabsTrigger value="movie">
                    <Film />
                    {__('Movies')}
                </TabsTrigger>
                <TabsTrigger value="tv">
                    <Tv />
                    {__('TV Shows')}
                </TabsTrigger>
            </TabsList>
        </Tabs>
    );
}

/**
 * Browse (the old panel's `ArrDiscover` chips and filters): Featured shows `fallback` (TMDB's
 * trending and popular rows); Movies or TV browses TMDB's titles of that kind, narrowed by the
 * picked genres (any of them) and the filters, a page at a time.
 */
export function GenreBrowser({ base, onPick, fallback }: { base: string; onPick: (item: BrowseItem) => void; fallback: ReactNode }) {
    const [genres, setGenres] = useState<{ movie: Choice[]; tv: Choice[] } | null>(null);
    const [kind, setKind] = useState<Kind | null>(null);
    const [picked, setPicked] = useState<number[]>([]);
    const [page, setPage] = useState(1);
    const [filters, setFilters] = useState<Filters>(defaults);
    const [draft, setDraft] = useState<Filters>(defaults);
    const [draftKind, setDraftKind] = useState<Kind>('movie');
    const [filtersOpen, setFiltersOpen] = useState(false);
    const [providers, setProviders] = useState<Record<string, Choice[]>>({});
    const [found, setFound] = useState<{ results: BrowseItem[]; total_pages: number } | null>(null);
    const [loading, setLoading] = useState(false);

    useEffect(() => {
        fetchJson(`${base}/genres`)
            .then(async (response) => setGenres(response.ok ? await response.json() : { movie: [], tv: [] }))
            .catch(() => setGenres({ movie: [], tv: [] }));
    }, [base]);

    useEffect(() => {
        if (!kind) {
            setFound(null);
            return;
        }
        let current = true;
        const query = new URLSearchParams({
            type: kind,
            genres: picked.join(','),
            page: String(page),
            sort: filters.sort,
            region: filters.region,
            language: filters.language,
            providers: filters.providers.join(','),
            statuses: kind === 'tv' ? filters.statuses.join(',') : '',
        });
        for (const key of ['year_from', 'year_to', 'min_rating', 'min_votes', 'min_runtime', 'max_runtime'] as const) {
            if (filters[key] !== '') {
                query.set(key, filters[key]);
            }
        }
        setLoading(true);
        fetchJson(`${base}/browse?${query}`)
            .then(async (response) => {
                if (!current) {
                    return;
                }
                const page = response.ok ? await response.json() : { results: [], total_pages: 0, providers: [] };
                setFound(page);
                setProviders((known) => ({ ...known, [`${kind}-${filters.region}`]: page.providers ?? [] }));
            })
            .catch(() => current && setFound({ results: [], total_pages: 0 }))
            .finally(() => current && setLoading(false));
        return () => {
            current = false;
        };
    }, [base, kind, picked, page, filters]);

    // The streaming services the open filters offer, for the kind and region they show
    const providerKey = `${draftKind}-${draft.region}`;
    useEffect(() => {
        if (!filtersOpen || providers[providerKey]) {
            return;
        }
        let current = true;
        fetchJson(`${base}/providers?${new URLSearchParams({ type: draftKind, region: draft.region })}`)
            .then(async (response) => {
                const list = response.ok ? ((await response.json()) as Choice[]) : [];
                if (current) {
                    setProviders((known) => ({ ...known, [providerKey]: list }));
                }
            })
            .catch(() => undefined);
        return () => {
            current = false;
        };
    }, [base, filtersOpen, providerKey, providers, draftKind, draft.region]);

    /** Another kind starts its genres over, as their ids differ. */
    function switchKind(next: Kind | 'featured') {
        setPage(1);
        setPicked([]);
        if (next === 'featured') {
            setKind(null);
            return;
        }
        setKind(next);
        setFilters((current) => forKind(current, next));
    }

    function toggleGenre(id: number, type: Kind) {
        setPage(1);
        if (kind !== type) {
            setKind(type);
            setFilters((current) => forKind(current, type));
            setPicked([id]);
            return;
        }
        setPicked(toggled(picked, id));
    }

    function clear() {
        setKind(null);
        setPicked([]);
        setFilters(defaults);
        setPage(1);
    }

    if (!genres || (genres.movie.length === 0 && genres.tv.length === 0)) {
        return <>{fallback}</>;
    }

    const filterCount = kind ? activeFilterCount(filters, kind) : 0;
    const names = new Map((kind ? genres[kind] : []).map((genre) => [genre.id, genre.name]));
    const genreLists: [Kind, Choice[]][] = kind
        ? [[kind, genres[kind]]]
        : [
              ['movie', genres.movie],
              ['tv', genres.tv],
          ];
    const tv = draftKind === 'tv';

    return (
        <>
            <div className="grid gap-3">
                <div className="flex flex-wrap items-center gap-2">
                    <KindTabs value={kind ?? 'featured'} onChange={switchKind} featured />
                    <Popover>
                        <PopoverTrigger asChild>
                            <Button variant="outline" size="sm">
                                <Tags />
                                {__('Genres')}
                                <CountBadge count={picked.length} />
                                <ChevronDown className="opacity-50" />
                            </Button>
                        </PopoverTrigger>
                        <PopoverContent align="start" className="grid max-h-[70vh] w-96 gap-3 overflow-y-auto">
                            {genreLists.map(([type, list]) =>
                                list.length > 0 ? (
                                    <div key={type} className="grid gap-1.5">
                                        <Label className="flex items-center gap-1.5 text-xs text-muted-foreground">
                                            {type === 'tv' ? <Tv className="size-3.5" /> : <Film className="size-3.5" />}
                                            {type === 'tv' ? __('TV Shows') : __('Movies')}
                                        </Label>
                                        <div className="flex flex-wrap gap-1">
                                            {list.map((genre) => (
                                                <Chip
                                                    key={genre.id}
                                                    on={kind === type && picked.includes(genre.id)}
                                                    onClick={() => toggleGenre(genre.id, type)}
                                                >
                                                    {genre.name}
                                                </Chip>
                                            ))}
                                        </div>
                                    </div>
                                ) : null,
                            )}
                        </PopoverContent>
                    </Popover>
                    <Popover
                        open={filtersOpen}
                        onOpenChange={(open) => {
                            setFiltersOpen(open);
                            if (open) {
                                setDraft(filters);
                                setDraftKind(kind ?? 'movie');
                            }
                        }}
                    >
                        <PopoverTrigger asChild>
                            <Button variant="outline" size="sm">
                                <SlidersHorizontal />
                                {__('Filters')}
                                <CountBadge count={filterCount} />
                            </Button>
                        </PopoverTrigger>
                        <PopoverContent align="start" className="grid max-h-[80vh] w-96 gap-3 overflow-y-auto">
                            <KindTabs
                                value={draftKind}
                                onChange={(next) => {
                                    const nextKind = next as Kind;
                                    setDraftKind(nextKind);
                                    setDraft((current) => ({ ...forKind(current, nextKind), providers: [] }));
                                }}
                            />
                            <div className="grid grid-cols-2 gap-2">
                                <div className="grid gap-1">
                                    <Label className="text-xs">{__('Sort By')}</Label>
                                    <Select value={draft.sort} onValueChange={(sort) => setDraft({ ...draft, sort })}>
                                        <SelectTrigger size="sm" className="w-full">
                                            <SelectValue />
                                        </SelectTrigger>
                                        <SelectContent>
                                            <SelectItem value="popularity">{__('Most Popular')}</SelectItem>
                                            <SelectItem value="rating">{__('Highest Rated')}</SelectItem>
                                            <SelectItem value="votes">{__('Most Voted')}</SelectItem>
                                            <SelectItem value="newest">{tv ? __('Latest Air Date') : __('Newest Release')}</SelectItem>
                                            <SelectItem value="oldest">{tv ? __('Earliest Air Date') : __('Oldest Release')}</SelectItem>
                                            {!tv && <SelectItem value="revenue">{__('Box Office')}</SelectItem>}
                                        </SelectContent>
                                    </Select>
                                </div>
                                <div className="grid gap-1">
                                    <Label className="text-xs">{__('Original Language')}</Label>
                                    <Select
                                        value={draft.language || 'any'}
                                        onValueChange={(language) => setDraft({ ...draft, language: language === 'any' ? '' : language })}
                                    >
                                        <SelectTrigger size="sm" className="w-full">
                                            <SelectValue />
                                        </SelectTrigger>
                                        <SelectContent>
                                            <SelectItem value="any">{__('Any Language')}</SelectItem>
                                            {languages.map(([code, name]) => (
                                                <SelectItem key={code} value={code}>
                                                    {__(name)}
                                                </SelectItem>
                                            ))}
                                        </SelectContent>
                                    </Select>
                                </div>
                            </div>
                            <div className="grid grid-cols-2 gap-2">
                                <NumberField
                                    label={`${tv ? __('First Air Year') : __('Release Year')} ${__('From')}`}
                                    value={draft.year_from}
                                    onChange={(year_from) => setDraft({ ...draft, year_from })}
                                />
                                <NumberField label={__('To')} value={draft.year_to} onChange={(year_to) => setDraft({ ...draft, year_to })} />
                                <NumberField
                                    label={__('Min Rating')}
                                    value={draft.min_rating}
                                    placeholder={__('Any')}
                                    onChange={(min_rating) => setDraft({ ...draft, min_rating })}
                                />
                                <NumberField
                                    label={__('Min Vote Count')}
                                    value={draft.min_votes}
                                    placeholder={__('Any')}
                                    onChange={(min_votes) => setDraft({ ...draft, min_votes })}
                                />
                                <NumberField
                                    label={`${__('Runtime (minutes)')} ${__('Min')}`}
                                    value={draft.min_runtime}
                                    onChange={(min_runtime) => setDraft({ ...draft, min_runtime })}
                                />
                                <NumberField
                                    label={__('Max')}
                                    value={draft.max_runtime}
                                    onChange={(max_runtime) => setDraft({ ...draft, max_runtime })}
                                />
                            </div>
                            {tv ? (
                                <div className="grid gap-1">
                                    <Label className="text-xs">{__('Show Status')}</Label>
                                    <div className="flex flex-wrap gap-1">
                                        {statuses.map(([value, label]) => (
                                            <Chip
                                                key={value}
                                                on={draft.statuses.includes(value)}
                                                onClick={() => setDraft({ ...draft, statuses: toggled(draft.statuses, value) })}
                                            >
                                                {__(label)}
                                            </Chip>
                                        ))}
                                    </div>
                                </div>
                            ) : null}
                            <div className="grid gap-1">
                                <div className="flex items-center justify-between gap-2">
                                    <Label className="text-xs">{__('Streaming On')}</Label>
                                    <Select value={draft.region} onValueChange={(region) => setDraft({ ...draft, region, providers: [] })}>
                                        <SelectTrigger size="sm" className="h-7 w-32">
                                            <SelectValue />
                                        </SelectTrigger>
                                        <SelectContent>
                                            {regions.map(([code, name]) => (
                                                <SelectItem key={code} value={code}>
                                                    {__(name)}
                                                </SelectItem>
                                            ))}
                                        </SelectContent>
                                    </Select>
                                </div>
                                <div className="flex max-h-32 flex-wrap gap-1 overflow-y-auto">
                                    {providers[providerKey] ? (
                                        providers[providerKey].slice(0, 40).map((provider) => (
                                            <Chip
                                                key={provider.id}
                                                on={draft.providers.includes(provider.id)}
                                                onClick={() => setDraft({ ...draft, providers: toggled(draft.providers, provider.id) })}
                                            >
                                                {provider.name}
                                            </Chip>
                                        ))
                                    ) : (
                                        <Spinner className="size-4" />
                                    )}
                                </div>
                            </div>
                            <div className="flex justify-end gap-2">
                                <Button size="sm" variant="ghost" onClick={() => setDraft(defaults)}>
                                    {__('Reset All')}
                                </Button>
                                <Button
                                    size="sm"
                                    onClick={() => {
                                        if (draftKind !== kind) {
                                            setPicked([]);
                                            setKind(draftKind);
                                        }
                                        setFilters(draft);
                                        setPage(1);
                                        setFiltersOpen(false);
                                    }}
                                >
                                    {__('Apply')}
                                </Button>
                            </div>
                        </PopoverContent>
                    </Popover>
                    {picked.map((id) => (
                        <Badge key={id} variant="secondary" className="h-7 gap-1 rounded-md pr-1">
                            {names.get(id) ?? id}
                            <button
                                type="button"
                                className="rounded-sm opacity-60 hover:opacity-100"
                                aria-label={__('Remove')}
                                onClick={() => {
                                    setPage(1);
                                    setPicked(picked.filter((item) => item !== id));
                                }}
                            >
                                <X className="size-3" />
                            </button>
                        </Badge>
                    ))}
                    {kind ? (
                        <Button size="sm" variant="ghost" onClick={clear}>
                            <X />
                            {__('Clear')}
                        </Button>
                    ) : null}
                </div>
            </div>
            {!kind ? (
                fallback
            ) : loading && !found ? (
                <div className="flex justify-center py-8">
                    <Spinner className="size-5" />
                </div>
            ) : found && found.results.length === 0 ? (
                <p className="text-sm text-muted-foreground">{__('No titles match these genres and filters.')}</p>
            ) : found ? (
                <div className="grid gap-3">
                    <TitleGrid>
                        {found.results.map((item) => (
                            <TitleCard
                                key={`${item.media_type}-${item.tmdb_id}`}
                                title={item.title}
                                year={item.year}
                                poster={item.poster_url}
                                series={item.media_type === 'tv'}
                                rating={item.vote_average}
                                description={item.overview}
                                badges={
                                    item.isDownloaded ? (
                                        <TitleCardBadge>{__('Downloaded')}</TitleCardBadge>
                                    ) : item.existsInLibrary ? (
                                        <TitleCardBadge>{__('In library')}</TitleCardBadge>
                                    ) : null
                                }
                                onOpen={() => onPick(item)}
                            />
                        ))}
                    </TitleGrid>
                    {found.total_pages > 1 ? (
                        <div className="flex items-center justify-center gap-2 text-sm">
                            <Button
                                size="icon-sm"
                                variant="outline"
                                disabled={page <= 1 || loading}
                                onClick={() => setPage(page - 1)}
                                aria-label={__('Previous')}
                            >
                                <ChevronLeft />
                            </Button>
                            <span className="text-muted-foreground tabular-nums">
                                {page} / {Math.min(found.total_pages, 500)}
                            </span>
                            <Button
                                size="icon-sm"
                                variant="outline"
                                disabled={page >= Math.min(found.total_pages, 500) || loading}
                                onClick={() => setPage(page + 1)}
                                aria-label={__('Next')}
                            >
                                <ChevronRight />
                            </Button>
                        </div>
                    ) : null}
                </div>
            ) : null}
        </>
    );
}
