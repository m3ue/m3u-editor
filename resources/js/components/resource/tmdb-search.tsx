import { Film, Search, Star } from 'lucide-react';
import { type KeyboardEvent, useRef, useState } from 'react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Spinner } from '@/components/ui/spinner';
import { __ } from '@/lib/i18n';

type Found = {
    id: number;
    name: string;
    original_name: string | null;
    year: string | null;
    overview: string;
    poster_path: string | null;
    vote_average: number | null;
    origin_country: string | null;
};

type Start = { query?: string; year?: number | null; current?: Record<string, string | null> };

/**
 * The Manual TMDB Search (Filament's `TmdbSearchResults`): the record's current IDs, a query and
 * year searched through `url`, and the results as cards. Picking one makes its TMDB ID the
 * field's value and submits the action's form, which applies it.
 */
export function TmdbSearch({
    kind,
    url,
    value,
    onChange,
    submits = true,
}: {
    kind: string;
    url: string;
    value: unknown;
    onChange: (value: string) => void;
    /** Whether a pick submits the form; else it's only marked picked, and another may be picked. */
    submits?: boolean;
}) {
    const start: Start = value && typeof value === 'object' ? (value as Start) : {};
    const [query, setQuery] = useState(start.query ?? '');
    const [year, setYear] = useState(start.year ? String(start.year) : '');
    const [results, setResults] = useState<Found[] | null>(null);
    const [searching, setSearching] = useState(false);
    const [picked, setPicked] = useState<number | null>(null);
    const root = useRef<HTMLDivElement>(null);
    const current = Object.entries(start.current ?? {});

    const search = async () => {
        if (query.trim() === '') {
            return;
        }
        setSearching(true);
        try {
            const params = new URLSearchParams({ kind, query });
            if (year.trim() !== '') {
                params.set('year', year.trim());
            }
            const response = await fetch(`${url}?${params}`, { headers: { Accept: 'application/json' }, credentials: 'same-origin' });
            setResults(response.ok ? ((await response.json()) as Found[]) : []);
        } finally {
            setSearching(false);
        }
    };

    const pick = (found: Found) => {
        setPicked(found.id);
        onChange(String(found.id));
        if (submits) {
            // After the value is in the form's state
            window.setTimeout(() => root.current?.closest('form')?.requestSubmit());
        }
    };

    // Enter searches rather than submitting the dialog
    const onKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
        if (event.key === 'Enter') {
            event.preventDefault();
            void search();
        }
    };

    return (
        <div ref={root} className="grid gap-3">
            {current.length > 0 && (
                <div className="flex flex-wrap gap-2 text-xs">
                    {current.map(([name, id]) => (
                        <Badge key={name} variant="secondary" className="font-mono">
                            {name.toUpperCase()}: {id ?? __('Not set')}
                        </Badge>
                    ))}
                </div>
            )}
            <div className="flex gap-2">
                <Input
                    value={query}
                    placeholder={kind === 'tv' ? __('Enter series name...') : __('Enter movie name...')}
                    onChange={(event) => setQuery(event.target.value)}
                    onKeyDown={onKeyDown}
                />
                <Input
                    value={year}
                    inputMode="numeric"
                    placeholder={__('Year')}
                    className="w-24"
                    onChange={(event) => setYear(event.target.value.replace(/\D/g, '').slice(0, 4))}
                    onKeyDown={onKeyDown}
                />
                <Button type="button" variant="secondary" disabled={searching || query.trim() === ''} onClick={() => void search()}>
                    {searching ? <Spinner /> : <Search />}
                    {__('Search TMDB')}
                </Button>
            </div>
            {results !== null &&
                (results.length === 0 ? (
                    <p className="py-6 text-center text-sm text-muted-foreground">{__('No results found. Try a different title or year.')}</p>
                ) : (
                    <ul className="grid max-h-[50vh] gap-2 overflow-y-auto pr-1">
                        {results.map((found) => (
                            <li key={found.id}>
                                <button
                                    type="button"
                                    disabled={submits && picked !== null}
                                    aria-pressed={!submits && picked === found.id}
                                    onClick={() => pick(found)}
                                    className="flex w-full gap-3 rounded-lg border p-2 text-left transition-colors hover:border-foreground/20 hover:bg-muted/50 disabled:opacity-60 aria-pressed:border-primary aria-pressed:bg-primary/5 aria-pressed:ring-1 aria-pressed:ring-primary"
                                >
                                    {found.poster_path ? (
                                        <img
                                            data-placeholder="poster"
                                            src={`https://image.tmdb.org/t/p/w92${found.poster_path}`}
                                            alt=""
                                            loading="lazy"
                                            className="h-24 w-16 shrink-0 rounded object-cover"
                                        />
                                    ) : (
                                        <div className="flex h-24 w-16 shrink-0 items-center justify-center rounded bg-muted">
                                            <Film className="size-5 text-muted-foreground" />
                                        </div>
                                    )}
                                    <div className="min-w-0 flex-1">
                                        <div className="flex flex-wrap items-center gap-2">
                                            <span className="font-medium">{found.name}</span>
                                            {found.year && <span className="text-sm text-muted-foreground">({found.year})</span>}
                                            {submits && picked === found.id && <Spinner className="size-4" />}
                                        </div>
                                        {found.original_name && found.original_name !== found.name && (
                                            <p className="text-xs text-muted-foreground">{found.original_name}</p>
                                        )}
                                        <div className="mt-1 flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
                                            <span className="font-mono">TMDB: {found.id}</span>
                                            {found.vote_average ? (
                                                <span className="flex items-center gap-1">
                                                    <Star className="size-3 fill-amber-400 text-amber-400" />
                                                    {found.vote_average.toFixed(1)}
                                                </span>
                                            ) : null}
                                            {found.origin_country && <span>{found.origin_country}</span>}
                                        </div>
                                        {found.overview && <p className="mt-1 line-clamp-2 text-xs text-muted-foreground">{found.overview}</p>}
                                    </div>
                                </button>
                            </li>
                        ))}
                    </ul>
                ))}
        </div>
    );
}
