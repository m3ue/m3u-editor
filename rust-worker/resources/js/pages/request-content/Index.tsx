import { Head, Link } from '@inertiajs/react';
import { Film, Search, Star, Tv, X } from 'lucide-react';
import { type FormEvent, useEffect, useState } from 'react';
import { toast } from 'sonner';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent } from '@/components/ui/card';
import { Checkbox } from '@/components/ui/checkbox';
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Spinner } from '@/components/ui/spinner';
import { PageHeader } from '@/layouts/app-layout';
import { fetchJson } from '@/lib/http';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

const base = '/media-server-integrations/request-content';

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
interface DiscoverItem {
    tmdb_id: number;
    title: string;
    media_type: 'movie' | 'tv';
    year: string | null;
    overview: string | null;
    poster_url: string | null;
    vote_average: number | null;
    existsInLibrary: boolean;
    isDownloaded: boolean;
}

interface DiscoverRow {
    key: string;
    label: string;
    items: DiscoverItem[];
}

interface Outcome {
    success: boolean;
    message: string;
}

export default function Index({ title, servers, servers_url, tmdb }: PageProps<'request-content/Index'>) {
    const [term, setTerm] = useState('');
    const [results, setResults] = useState<Result[] | null>(null);
    const [searching, setSearching] = useState(false);
    const [requesting, setRequesting] = useState<number | null>(null);
    const [requested, setRequested] = useState<Set<number>>(new Set());
    const [seasonPick, setSeasonPick] = useState<{ index: number; seasons: Set<number> } | null>(null);
    const [discover, setDiscover] = useState<DiscoverRow[] | null>(null);
    const [resolving, setResolving] = useState<number | null>(null);

    // TMDB's titles to browse before a search
    useEffect(() => {
        if (!tmdb || servers === 0) {
            return;
        }
        fetchJson(`${base}/discover`)
            .then(async (response) => setDiscover(response.ok ? ((await response.json()) as DiscoverRow[]) : []))
            .catch(() => setDiscover([]));
    }, [tmdb, servers]);

    /** A browsed title, as the servers' own lookups find it, shown as a search's results. */
    async function pick(item: DiscoverItem) {
        setResolving(item.tmdb_id);
        try {
            const query = new URLSearchParams({ tmdb_id: String(item.tmdb_id), media_type: item.media_type, title: item.title });
            const response = await fetchJson(`${base}/resolve?${query}`);
            const found = response.ok ? ((await response.json()) as Result[]) : [];
            if (found.length === 0) {
                toast.warning(__('Not Found'), {
                    description: __('Could not find this title on your Sonarr/Radarr servers. Try searching for it directly.'),
                });
                return;
            }
            setTerm(item.title);
            setResults(found);
            setRequested(new Set());
        } finally {
            setResolving(null);
        }
    }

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
            setRequested(new Set());
        } finally {
            setSearching(false);
        }
    }

    async function request(index: number, seasons?: number[]) {
        const item = results?.[index];
        if (!item) {
            return;
        }
        setRequesting(index);
        try {
            const response = await fetchJson(`${base}/request`, {
                method: 'POST',
                body: JSON.stringify({ integration_id: item.integrationId, item, seasons }),
            });
            const outcome = (await response.json().catch(() => null)) as Outcome | null;
            if (response.ok && outcome?.success) {
                toast.success(__('Request Submitted'), { description: outcome.message });
                setRequested((current) => new Set(current).add(index));
                setSeasonPick(null);
            } else {
                toast.error(__('Request Failed'), { description: outcome?.message });
            }
        } finally {
            setRequesting(null);
        }
    }

    function openSeasons(index: number) {
        const seasons = (results?.[index]?.seasons ?? []).map((season) => season.seasonNumber).filter((number) => number > 0);
        setSeasonPick({ index, seasons: new Set(seasons) });
    }

    const picked = seasonPick ? results?.[seasonPick.index] : undefined;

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
                    <>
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
                            discover === null ? (
                                <div className="flex justify-center py-8">
                                    <Spinner className="size-5" />
                                </div>
                            ) : (
                                discover.map((row) => (
                                    <section key={row.key} className="grid gap-2">
                                        <h2 className="text-sm font-semibold">{row.label}</h2>
                                        <div className="flex gap-3 overflow-x-auto pb-2">
                                            {row.items.map((item) => (
                                                <button
                                                    key={`${row.key}-${item.media_type}-${item.tmdb_id}`}
                                                    type="button"
                                                    title={item.overview ?? undefined}
                                                    disabled={resolving !== null}
                                                    onClick={() => pick(item)}
                                                    className="group relative w-32 shrink-0 text-left focus-visible:outline-none disabled:cursor-wait"
                                                >
                                                    <div className="relative aspect-[2/3] overflow-hidden rounded-md bg-muted ring-offset-background transition group-hover:ring-2 group-hover:ring-ring group-focus-visible:ring-2 group-focus-visible:ring-ring">
                                                        {item.poster_url ? (
                                                            <img src={item.poster_url} alt="" loading="lazy" className="size-full object-cover" />
                                                        ) : (
                                                            <div className="flex size-full items-center justify-center text-muted-foreground">
                                                                {item.media_type === 'tv' ? <Tv /> : <Film />}
                                                            </div>
                                                        )}
                                                        {resolving === item.tmdb_id ? (
                                                            <div className="absolute inset-0 flex items-center justify-center bg-background/60">
                                                                <Spinner className="size-5" />
                                                            </div>
                                                        ) : null}
                                                        <div className="absolute top-1 left-1 flex flex-col items-start gap-1">
                                                            <Badge variant="secondary">{item.media_type === 'tv' ? __('TV') : __('Movie')}</Badge>
                                                            {item.isDownloaded ? (
                                                                <Badge>{__('Downloaded')}</Badge>
                                                            ) : item.existsInLibrary ? (
                                                                <Badge>{__('In library')}</Badge>
                                                            ) : null}
                                                        </div>
                                                    </div>
                                                    <p className="mt-1 truncate text-xs font-medium">{item.title}</p>
                                                    <p className="flex items-center gap-1 text-xs text-muted-foreground">
                                                        {item.year}
                                                        {item.vote_average ? (
                                                            <>
                                                                <Star className="size-3" />
                                                                {item.vote_average}
                                                            </>
                                                        ) : null}
                                                    </p>
                                                </button>
                                            ))}
                                        </div>
                                    </section>
                                ))
                            )
                        ) : null}
                        {results !== null && results.length === 0 && !searching && (
                            <p className="text-sm text-muted-foreground">{__('No results found')}</p>
                        )}
                        <div className="grid gap-4 sm:grid-cols-2 xl:grid-cols-3">
                            {results?.map((result, index) => {
                                const sonarr = result.integrationType === 'sonarr';
                                const inLibrary = result.existsInLibrary || requested.has(index);
                                return (
                                    <Card key={`${result.integrationId}-${index}`} className="py-0">
                                        <CardContent className="flex gap-4 p-4">
                                            {result.poster ? (
                                                <img
                                                    src={result.poster}
                                                    alt=""
                                                    loading="lazy"
                                                    className="h-36 w-24 shrink-0 rounded-md object-cover"
                                                />
                                            ) : (
                                                <div className="flex h-36 w-24 shrink-0 items-center justify-center rounded-md bg-muted text-muted-foreground">
                                                    {sonarr ? <Tv /> : <Film />}
                                                </div>
                                            )}
                                            <div className="flex min-w-0 flex-1 flex-col gap-2">
                                                <div>
                                                    <p className="font-medium">
                                                        {result.title}
                                                        {result.year ? <span className="text-muted-foreground"> ({result.year})</span> : null}
                                                    </p>
                                                    <div className="mt-1 flex flex-wrap gap-1">
                                                        <Badge variant="secondary">{result.integrationName}</Badge>
                                                        {result.rating ? (
                                                            <Badge variant="outline">
                                                                {result.rating.value} {result.rating.source.toUpperCase()}
                                                            </Badge>
                                                        ) : null}
                                                        {inLibrary ? <Badge>{__('In library')}</Badge> : null}
                                                    </div>
                                                </div>
                                                {result.overview ? (
                                                    <p className="line-clamp-3 text-xs text-muted-foreground">{result.overview}</p>
                                                ) : null}
                                                <div className="mt-auto">
                                                    <Button
                                                        size="sm"
                                                        disabled={inLibrary || requesting === index}
                                                        onClick={() => (sonarr ? openSeasons(index) : request(index))}
                                                    >
                                                        {requesting === index ? <Spinner /> : null}
                                                        {__('Request')}
                                                    </Button>
                                                </div>
                                            </div>
                                        </CardContent>
                                    </Card>
                                );
                            })}
                        </div>
                    </>
                )}
            </div>
            <Dialog open={seasonPick !== null} onOpenChange={(open) => !open && setSeasonPick(null)}>
                <DialogContent>
                    <DialogHeader>
                        <DialogTitle>{picked?.title}</DialogTitle>
                        <DialogDescription>{__('Pick the seasons to request.')}</DialogDescription>
                    </DialogHeader>
                    {seasonPick && picked ? (
                        <div className="grid max-h-80 gap-2 overflow-y-auto sm:grid-cols-2">
                            {(picked.seasons ?? []).map(({ seasonNumber }) => (
                                <Label key={seasonNumber} className="flex items-center gap-2 font-normal">
                                    <Checkbox
                                        checked={seasonPick.seasons.has(seasonNumber)}
                                        onCheckedChange={(checked) => {
                                            const seasons = new Set(seasonPick.seasons);
                                            if (checked) {
                                                seasons.add(seasonNumber);
                                            } else {
                                                seasons.delete(seasonNumber);
                                            }
                                            setSeasonPick({ ...seasonPick, seasons });
                                        }}
                                    />
                                    {seasonNumber === 0 ? __('Specials') : __('Season :n', { n: seasonNumber })}
                                </Label>
                            ))}
                        </div>
                    ) : null}
                    <DialogFooter>
                        <Button variant="outline" onClick={() => setSeasonPick(null)}>
                            {__('Cancel')}
                        </Button>
                        <Button
                            disabled={!seasonPick || seasonPick.seasons.size === 0 || requesting !== null}
                            onClick={() => seasonPick && request(seasonPick.index, [...seasonPick.seasons])}
                        >
                            {requesting !== null ? <Spinner /> : null}
                            {__('Request')}
                        </Button>
                    </DialogFooter>
                </DialogContent>
            </Dialog>
        </>
    );
}
