import { Head, Link } from '@inertiajs/react';
import { Film, Tv, User } from 'lucide-react';

import { PageHeader } from '@/layouts/app-layout';
import { useRequestSheet } from '@/pages/request-content/Index';
import { __ } from '@/lib/i18n';
import { type Credit, type PageProps, type Person } from '@/wayfinder/pages';

/** A credit's poster with its kind and year, its title and role shown on hover. */
function CreditTile({ item, onRequest }: { item: Credit; onRequest?: () => void }) {
    const isTv = item.media_type === 'tv';
    const tile = (
        <div className="relative aspect-[2/3]">
            {item.poster_url ? (
                <img data-placeholder="poster" src={item.poster_url} alt={item.title} className="size-full object-cover" loading="lazy" />
            ) : (
                <div className="flex size-full items-center justify-center bg-muted">
                    {isTv ? <Tv className="size-10 text-muted-foreground" /> : <Film className="size-10 text-muted-foreground" />}
                </div>
            )}
            <span className="absolute top-2 left-2 rounded bg-black/60 px-1.5 py-0.5 text-xs font-semibold text-white">
                {isTv ? __('TV') : __('Movie')}
            </span>
            {item.year && (
                <span className="absolute top-2 right-2 rounded bg-black/60 px-1.5 py-0.5 text-xs font-medium text-white">{item.year}</span>
            )}
            <div className="absolute inset-0 flex flex-col justify-end gap-1 bg-gradient-to-t from-black/95 via-black/65 to-black/20 p-3 opacity-0 transition-opacity duration-200 group-hover:opacity-100 group-focus-visible:opacity-100">
                <h3 className="line-clamp-2 text-sm leading-tight font-semibold text-white">{item.title}</h3>
                {item.character && (
                    <p className="line-clamp-1 text-xs text-white/70">
                        {__('as')} {item.character}
                    </p>
                )}
            </div>
        </div>
    );
    const className = 'group relative overflow-hidden rounded-lg bg-muted shadow-sm transition-shadow duration-200 hover:shadow-xl';
    return item.url ? (
        <Link href={item.url} className={`${className} focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none`}>
            {tile}
        </Link>
    ) : onRequest ? (
        <button
            type="button"
            onClick={onRequest}
            className={`${className} cursor-pointer text-left focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none`}
        >
            {tile}
        </button>
    ) : (
        <div className={className} tabIndex={0}>
            {tile}
        </div>
    );
}

/** Actor Filmography (`ActorFilmography`): an actor's photo, biography and credits. */
export default function Index({ title, searched_name, person, filmography, request_url }: PageProps<'actor-filmography/Index'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} />
            <div className="p-4">
                <Filmography name={searched_name} person={person} filmography={filmography} requestUrl={request_url} />
            </div>
        </>
    );
}

/**
 * The actor's photo and biography above their credits. A credit without a page opens its
 * request sheet over `requestUrl`'s routes, when given (`openFilmographyItem()`).
 */
export function Filmography({
    name,
    person,
    filmography,
    requestUrl,
}: {
    name: string;
    person: Person | null;
    filmography: Credit[];
    requestUrl?: string | null;
}) {
    const { pick, sheet } = useRequestSheet(requestUrl ?? '');
    const request = (item: Credit) =>
        void pick({
            tmdb_id: item.tmdb_id,
            title: item.title,
            media_type: item.media_type === 'tv' ? 'tv' : 'movie',
            year: item.year,
            overview: null,
            poster_url: item.poster_url,
            vote_average: null,
            existsInLibrary: false,
            isDownloaded: false,
        });
    return (
        <>
            <div className="grid gap-6">
                <div className="flex items-center gap-4">
                    <div className="size-20 shrink-0 overflow-hidden rounded-full bg-muted">
                        {person?.photo ? (
                            <img src={person.photo} alt={person.name} className="size-full object-cover" />
                        ) : (
                            <div className="flex size-full items-center justify-center">
                                <User className="size-8 text-muted-foreground" />
                            </div>
                        )}
                    </div>
                    <div className="min-w-0 flex-1">
                        <h2 className="text-2xl font-bold">{person?.name || name || __('Actor')}</h2>
                        {person?.bio && <p className="mt-1 line-clamp-3 text-sm text-muted-foreground">{person.bio}</p>}
                    </div>
                </div>
                {filmography.length === 0 ? (
                    <p className="py-8 text-center text-sm text-muted-foreground">{__('No filmography available.')}</p>
                ) : (
                    <div className="grid grid-cols-2 gap-3 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5">
                        {filmography.map((item) => (
                            <CreditTile
                                key={`${item.media_type}-${item.tmdb_id}`}
                                item={item}
                                onRequest={requestUrl && item.tmdb_id > 0 ? () => request(item) : undefined}
                            />
                        ))}
                    </div>
                )}
            </div>
            {requestUrl && sheet}
        </>
    );
}
