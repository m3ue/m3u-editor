import { Head, Link } from '@inertiajs/react';
import { Film, Search, Send, TrendingUp, Tv, X } from 'lucide-react';
import { type FormEvent, useEffect, useState } from 'react';
import { toast } from 'sonner';

import { ArrServerActions } from '@/components/media/arr-server-actions';
import { GenreBrowser } from '@/components/media/genre-browser';
import { type TitleDetail, TitleCard, TitleCardBadge, TitleDetailSheet, TitleGrid, TitleSection } from '@/components/media/title-browser';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent } from '@/components/ui/card';
import { Checkbox } from '@/components/ui/checkbox';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Spinner } from '@/components/ui/spinner';
import { PageHeader } from '@/layouts/app-layout';
import { fetchJson } from '@/lib/http';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

const adminBase = '/media-server-integrations/request-content';

/** A search result: the server's lookup item and the server that found it. */
interface Result {
    title: string;
    year?: number | null;
    overview?: string | null;
    poster?: string | null;
    genres?: string[];
    seasons?: { seasonNumber: number }[];
    rating?: { value: number; source: string } | null;
    existsInLibrary?: boolean;
    hasFile?: boolean;
    integrationId: number;
    integrationName: string;
    integrationType: string;
    [key: string]: unknown;
}

/** A TMDB title in a browse row. */
export interface DiscoverItem {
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

interface DiscoverRow {
    key: string;
    label: string;
    items: DiscoverItem[];
}

/** The title a detail sheet shows, and the servers' matches for it (null while they load). */
interface Opened {
    detail: TitleDetail;
    candidates: Result[] | null;
}

/** A server's match, kept apart from the same title on another server. */
function resultKey(result: Result): string {
    return `${result.integrationId}-${String(result.tvdbId ?? result.tmdbId ?? result.title)}`;
}

function resultDetail(result: Result): TitleDetail {
    return {
        title: result.title,
        year: result.year,
        description: result.overview,
        poster: result.poster,
        series: result.integrationType === 'sonarr',
        rating: result.rating ? { value: result.rating.value, source: result.rating.source.toUpperCase() } : null,
        facts: result.genres?.length ? <p className="text-xs text-muted-foreground">{result.genres.slice(0, 4).join(' · ')}</p> : null,
    };
}

interface Outcome {
    success: boolean;
    message: string;
}

export default function Index({ title, servers, servers_url, tmdb }: PageProps<'request-content/Index'>) {
    return (
        <>
            <Head title={__('Request Content')} />
            <PageHeader title={title} />
            <div className="grid gap-4 p-4">
                <p className="text-sm text-muted-foreground">
                    {__('Search your Sonarr (TV) and Radarr (Movies) servers and submit download requests for content not already in your library.')}
                </p>
                {servers === 0 ? (
                    <Card>
                        <CardContent className="flex flex-col items-start gap-3">
                            <p className="text-sm">{__('Add a Sonarr or Radarr server to enable content requesting.')}</p>
                            <Button asChild variant="outline">
                                <Link href={servers_url}>{__('Sonarr & Radarr')}</Link>
                            </Button>
                        </CardContent>
                    </Card>
                ) : (
                    <RequestContent base={adminBase} tmdb={tmdb} />
                )}
            </div>
        </>
    );
}

/**
 * A title's request sheet: the servers' matches for it, each requestable (a series' picked
 * seasons) with its server actions. `pick` opens it for a TMDB title, resolving the matches;
 * `open` for matches already found. `onRequested` runs after a request goes through, and
 * `onLibrary` when a server action adds the title.
 */
export function useRequestSheet(
    base: string,
    { onRequested, onLibrary }: { onRequested?: () => void; onLibrary?: (key: string, libraryId: number) => void } = {},
) {
    const [requesting, setRequesting] = useState<string | null>(null);
    const [requested, setRequested] = useState<Set<string>>(new Set());
    const [seasonPicks, setSeasonPicks] = useState<Record<string, Set<number>>>({});
    const [opened, setOpened] = useState<Opened | null>(null);

    function open(detail: TitleDetail, candidates: Result[] | null) {
        setOpened({ detail, candidates });
        const picks: Record<string, Set<number>> = {};
        for (const candidate of candidates ?? []) {
            picks[resultKey(candidate)] = allSeasons(candidate);
        }
        setSeasonPicks(picks);
    }

    /** A TMDB title's sheet, with the servers' own lookups of it. */
    async function pick(item: DiscoverItem) {
        const detail: TitleDetail = {
            title: item.title,
            year: item.year,
            description: item.overview,
            poster: item.poster_url,
            backdrop: item.backdrop_url,
            series: item.media_type === 'tv',
            rating: item.vote_average ? { value: item.vote_average.toFixed(1), source: 'TMDB' } : null,
        };
        open(detail, null);
        const query = new URLSearchParams({ tmdb_id: String(item.tmdb_id), media_type: item.media_type, title: item.title });
        const response = await fetchJson(`${base}/resolve?${query}`).catch(() => null);
        const found = response?.ok ? ((await response.json()) as Result[]) : [];
        setOpened((current) => (current?.detail === detail ? { detail, candidates: found } : current));
        setSeasonPicks(Object.fromEntries(found.map((candidate) => [resultKey(candidate), allSeasons(candidate)])));
    }

    async function request(item: Result) {
        const key = resultKey(item);
        const seasons = item.integrationType === 'sonarr' ? [...(seasonPicks[key] ?? [])] : undefined;
        setRequesting(key);
        try {
            const response = await fetchJson(`${base}/request`, {
                method: 'POST',
                body: JSON.stringify({ integration_id: item.integrationId, item, seasons }),
            });
            const outcome = (await response.json().catch(() => null)) as Outcome | null;
            if (response.ok && outcome?.success) {
                toast.success(__('Request Submitted'), { description: outcome.message });
                setRequested((current) => new Set(current).add(key));
                onRequested?.();
            } else {
                toast.error(__('Request Failed'), { description: outcome?.message });
            }
        } finally {
            setRequesting(null);
        }
    }

    function toggleSeason(key: string, season: number, checked: boolean) {
        setSeasonPicks((current) => {
            const seasons = new Set(current[key] ?? []);
            if (checked) {
                seasons.add(season);
            } else {
                seasons.delete(season);
            }
            return { ...current, [key]: seasons };
        });
    }

    /** A title the sheet's server actions just added: its library id kept, and in the library now. */
    function inLibraryNow(key: string, libraryId: number) {
        const mark = (result: Result) => (resultKey(result) === key ? { ...result, libraryId, existsInLibrary: true } : result);
        setOpened((current) => (current?.candidates ? { ...current, candidates: current.candidates.map(mark) } : current));
        onLibrary?.(key, libraryId);
    }

    const candidates = opened?.candidates;

    const sheet = (
        <TitleDetailSheet open={opened !== null} onClose={() => setOpened(null)} detail={opened?.detail ?? null}>
            {candidates === null || candidates === undefined ? (
                <div className="flex justify-center py-4">
                    <Spinner className="size-5" />
                </div>
            ) : candidates.length === 0 ? (
                <p className="text-sm text-muted-foreground">
                    {__('Could not find this title on your Sonarr/Radarr servers. Try searching for it directly.')}
                </p>
            ) : (
                candidates.map((candidate) => {
                    const key = resultKey(candidate);
                    const sonarr = candidate.integrationType === 'sonarr';
                    const inLibrary = candidate.existsInLibrary || requested.has(key);
                    const picks = seasonPicks[key] ?? new Set<number>();
                    return (
                        <div key={key} className="space-y-3 rounded-lg border p-3">
                            <div className="flex items-center justify-between gap-2">
                                <div className="flex min-w-0 items-center gap-2">
                                    <Badge variant="secondary">{candidate.integrationName}</Badge>
                                    {inLibrary ? <Badge>{__('In library')}</Badge> : null}
                                </div>
                                <Button
                                    size="sm"
                                    disabled={inLibrary || requesting !== null || (sonarr && picks.size === 0)}
                                    onClick={() => request(candidate)}
                                >
                                    {requesting === key ? <Spinner /> : <Send />}
                                    {__('Request')}
                                </Button>
                            </div>
                            <ArrServerActions base={base} item={candidate} onLibrary={(libraryId) => inLibraryNow(key, libraryId)} />
                            {sonarr && !inLibrary && (candidate.seasons ?? []).length > 0 ? (
                                <div className="space-y-2">
                                    <p className="text-xs text-muted-foreground">{__('Pick the seasons to request.')}</p>
                                    <div className="grid max-h-56 grid-cols-2 gap-2 overflow-y-auto">
                                        {(candidate.seasons ?? []).map(({ seasonNumber }) => (
                                            <Label key={seasonNumber} className="flex items-center gap-2 font-normal">
                                                <Checkbox
                                                    checked={picks.has(seasonNumber)}
                                                    onCheckedChange={(checked) => toggleSeason(key, seasonNumber, checked === true)}
                                                />
                                                {seasonNumber === 0 ? __('Specials') : __('Season :n', { n: seasonNumber })}
                                            </Label>
                                        ))}
                                    </div>
                                </div>
                            ) : null}
                        </div>
                    );
                })
            )}
        </TitleDetailSheet>
    );

    return { open, pick, requested, sheet };
}

/**
 * The search, TMDB's browse rows and the requests over the servers `base`'s routes reach.
 * `onRequested` runs after a request goes through.
 */
export function RequestContent({ base, tmdb, onRequested }: { base: string; tmdb: boolean; onRequested?: () => void }) {
    const [term, setTerm] = useState('');
    const [results, setResults] = useState<Result[] | null>(null);
    const [searching, setSearching] = useState(false);
    const [discover, setDiscover] = useState<DiscoverRow[] | null>(null);
    const { open, pick, requested, sheet } = useRequestSheet(base, {
        onRequested,
        onLibrary: (key, libraryId) =>
            setResults(
                (current) =>
                    current?.map((result) => (resultKey(result) === key ? { ...result, libraryId, existsInLibrary: true } : result)) ?? current,
            ),
    });

    // TMDB's titles to browse before a search
    useEffect(() => {
        if (!tmdb) {
            return;
        }
        fetchJson(`${base}/discover`)
            .then(async (response) => setDiscover(response.ok ? ((await response.json()) as DiscoverRow[]) : []))
            .catch(() => setDiscover([]));
    }, [base, tmdb]);

    function clearSearch() {
        setTerm('');
        setResults(null);
    }

    async function search(event: FormEvent) {
        event.preventDefault();
        if (term.trim().length < 2) {
            setResults(null);
            return;
        }
        setSearching(true);
        try {
            const response = await fetchJson(`${base}/search?${new URLSearchParams({ q: term.trim() })}`);
            setResults(response.ok ? ((await response.json()) as Result[]) : []);
        } finally {
            setSearching(false);
        }
    }

    return (
        <>
            <div className="grid gap-4">
                <form onSubmit={search} className="flex gap-2">
                    <Input
                        value={term}
                        onChange={(event) => setTerm(event.target.value)}
                        placeholder={__('Search movies & TV series...')}
                        className="max-w-xl"
                    />
                    <Button type="submit" disabled={searching}>
                        {searching ? <Spinner /> : <Search />}
                        {__('Search')}
                    </Button>
                    {results !== null ? (
                        <Button type="button" variant="ghost" onClick={clearSearch}>
                            <X />
                            {__('Clear')}
                        </Button>
                    ) : null}
                </form>
                {results === null && tmdb ? (
                    <GenreBrowser
                        base={base}
                        onPick={pick}
                        fallback={
                            discover === null ? (
                                <div className="flex justify-center py-8">
                                    <Spinner className="size-5" />
                                </div>
                            ) : (
                                discover.map((row) => (
                                    <TitleSection
                                        key={row.key}
                                        title={row.label}
                                        icon={row.key === 'popular_tv' ? <Tv /> : row.key === 'trending' ? <TrendingUp /> : <Film />}
                                        count={row.items.length}
                                    >
                                        <TitleGrid>
                                            {row.items.map((item) => (
                                                <TitleCard
                                                    key={`${row.key}-${item.media_type}-${item.tmdb_id}`}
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
                                                    onOpen={() => pick(item)}
                                                />
                                            ))}
                                        </TitleGrid>
                                    </TitleSection>
                                ))
                            )
                        }
                    />
                ) : null}
                {results !== null && results.length === 0 && !searching && <p className="text-sm text-muted-foreground">{__('No results found')}</p>}
                {results !== null && results.length > 0 ? (
                    <TitleGrid>
                        {results.map((result) => (
                            <TitleCard
                                key={resultKey(result)}
                                title={result.title}
                                year={result.year}
                                poster={result.poster}
                                series={result.integrationType === 'sonarr'}
                                rating={result.rating?.value}
                                description={result.overview}
                                badges={
                                    <>
                                        <TitleCardBadge>{result.integrationName}</TitleCardBadge>
                                        {result.existsInLibrary || requested.has(resultKey(result)) ? (
                                            <TitleCardBadge>{__('In library')}</TitleCardBadge>
                                        ) : null}
                                    </>
                                }
                                onOpen={() => open(resultDetail(result), [result])}
                            />
                        ))}
                    </TitleGrid>
                ) : null}
            </div>
            {sheet}
        </>
    );
}

/** A series' seasons, without the specials, picked by default. */
function allSeasons(result: Result): Set<number> {
    return new Set((result.seasons ?? []).map((season) => season.seasonNumber).filter((number) => number > 0));
}
