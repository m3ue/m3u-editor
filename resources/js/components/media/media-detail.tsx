import { Link } from '@inertiajs/react';
import { ExternalLink, Film, Play, Tv } from 'lucide-react';

import { playFrom } from '@/components/player/store';
import { tones } from '@/components/resource/data-table';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { __ } from '@/lib/i18n';
import { type MediaDetail, type SeasonView } from '@/wayfinder/pages';

/** A series' or VOD's details (the view pages' Blade heroes): the hero, the cast, and a series' seasons and episodes. */
export function MediaDetailBody({ media, seasons }: { media: MediaDetail; seasons: SeasonView[] }) {
    const Placeholder = media.kind === 'series' ? Tv : Film;
    return (
        <div className="grid gap-4 p-4">
            <div className="relative overflow-hidden rounded-xl border bg-muted">
                {media.backdrop && (
                    <>
                        <img data-placeholder="none" src={media.backdrop} alt="" className="absolute inset-0 h-full w-full object-cover" />
                        <div className="absolute inset-0 bg-gradient-to-r from-background via-background/85 to-background/30" />
                    </>
                )}
                <div className="relative flex flex-col gap-6 p-6 md:flex-row">
                    {media.poster ? (
                        <img
                            data-placeholder="poster"
                            src={media.poster}
                            alt={media.name}
                            className="h-72 w-48 shrink-0 rounded-lg object-cover shadow-xl"
                        />
                    ) : (
                        <div className="flex h-72 w-48 shrink-0 items-center justify-center rounded-lg bg-background/60">
                            <Placeholder className="size-16 text-muted-foreground" />
                        </div>
                    )}
                    <div className="flex min-w-0 flex-1 flex-col gap-4">
                        {media.clear_logo ? (
                            <img
                                data-placeholder="none"
                                src={media.clear_logo}
                                alt={media.name}
                                className="max-h-24 w-auto max-w-md object-contain object-left"
                            />
                        ) : (
                            <h2 className="text-3xl font-bold">{media.name}</h2>
                        )}
                        <div className="flex flex-wrap items-center gap-2">
                            {media.badges.map((badge) => (
                                <Badge key={badge} variant="secondary">
                                    {badge}
                                </Badge>
                            ))}
                            <Badge variant="secondary" className={media.enabled ? tones.success : tones.danger}>
                                {media.enabled ? __('Enabled') : __('Disabled')}
                            </Badge>
                        </div>
                        {media.plot && <p className="max-w-3xl text-sm leading-relaxed">{media.plot}</p>}
                        {(media.director || media.cast) && (
                            <dl className="grid max-w-3xl gap-1 text-sm">
                                {media.director && (
                                    <div className="flex gap-2">
                                        <dt className="text-muted-foreground">{__('Director')}</dt>
                                        <dd>{media.director}</dd>
                                    </div>
                                )}
                                {media.cast && (
                                    <div className="flex gap-2">
                                        <dt className="text-muted-foreground">{__('Cast')}</dt>
                                        <dd className="line-clamp-2">{media.cast}</dd>
                                    </div>
                                )}
                            </dl>
                        )}
                        {media.links.length > 0 && (
                            <div className="flex flex-wrap gap-2">
                                {media.links.map(([label, url]) => (
                                    <Button key={label} asChild size="sm" variant="outline">
                                        <a href={url} target="_blank" rel="noreferrer">
                                            <ExternalLink />
                                            {label}
                                        </a>
                                    </Button>
                                ))}
                            </div>
                        )}
                    </div>
                </div>
            </div>
            {media.cast_list.length > 0 && (
                <Card>
                    <CardHeader>
                        <CardTitle>{__('Cast')}</CardTitle>
                    </CardHeader>
                    <CardContent>
                        <div className="flex gap-4 overflow-x-auto pb-2">
                            {media.cast_list.map((member) => {
                                const tile = (
                                    <>
                                        {member.photo ? (
                                            <img
                                                src={member.photo}
                                                alt={member.name}
                                                loading="lazy"
                                                className="mx-auto h-32 w-24 rounded-md object-cover"
                                            />
                                        ) : (
                                            <div className="mx-auto h-32 w-24 rounded-md bg-muted" />
                                        )}
                                        <p className="mt-1 truncate text-xs font-medium">{member.name}</p>
                                        {member.character && <p className="truncate text-xs text-muted-foreground">{member.character}</p>}
                                    </>
                                );
                                const key = `${member.name}-${member.character ?? ''}`;
                                return member.url ? (
                                    <Link
                                        key={key}
                                        href={member.url}
                                        title={`${__('View filmography')} - ${member.name}`}
                                        className="w-24 shrink-0 text-center transition-opacity hover:opacity-80"
                                    >
                                        {tile}
                                    </Link>
                                ) : (
                                    <div key={key} className="w-24 shrink-0 text-center">
                                        {tile}
                                    </div>
                                );
                            })}
                        </div>
                    </CardContent>
                </Card>
            )}
            {seasons.length > 0 && (
                <Card className="min-w-0">
                    <CardHeader>
                        <CardTitle>{__('Episodes')}</CardTitle>
                    </CardHeader>
                    <CardContent className="min-w-0">
                        <Tabs defaultValue={String(seasons[0].number)}>
                            {/* The strip scrolls in its own box, so its scrollbar doesn't take the tabs' height */}
                            <div className="max-w-full self-start overflow-x-auto overflow-y-hidden pb-1">
                                <TabsList className="w-max justify-start">
                                    {seasons.map((season) => (
                                        <TabsTrigger key={season.number} value={String(season.number)} className="flex-none">
                                            {season.name}
                                            <Badge variant="secondary" className="ml-1">
                                                {season.episodes.length}
                                            </Badge>
                                        </TabsTrigger>
                                    ))}
                                </TabsList>
                            </div>
                            {seasons.map((season) => (
                                <TabsContent key={season.number} value={String(season.number)} className="grid gap-3 pt-2">
                                    {season.episodes.length === 0 && <p className="text-sm text-muted-foreground">{__('No episodes')}</p>}
                                    {season.episodes.map((episode) => (
                                        <div key={episode.id} className="flex gap-4 rounded-lg border p-3">
                                            <div className="group/thumb relative aspect-video w-40 shrink-0 self-start overflow-hidden rounded-md">
                                                {episode.image ? (
                                                    <img
                                                        data-placeholder="episode"
                                                        src={episode.image}
                                                        alt=""
                                                        loading="lazy"
                                                        className="size-full object-cover"
                                                    />
                                                ) : (
                                                    <div className="flex size-full items-center justify-center bg-muted">
                                                        <Tv className="size-6 text-muted-foreground" />
                                                    </div>
                                                )}
                                                {/* The old page's play overlay, where the stream route serves the episode:
                                                    it and its series both enabled */}
                                                {media.enabled && episode.enabled && (
                                                    <button
                                                        type="button"
                                                        onClick={() => void playFrom(`/player/items/episode/${episode.id}`)}
                                                        aria-label={__('Play Episode')}
                                                        title={__('Play Episode')}
                                                        className="absolute inset-0 flex items-center justify-center bg-black/20 transition-colors group-hover/thumb:bg-black/40 focus-visible:bg-black/40 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring"
                                                    >
                                                        <span className="flex size-10 items-center justify-center rounded-full bg-white/90 shadow-md transition-transform group-hover/thumb:scale-110">
                                                            <Play className="ml-0.5 size-5 fill-current text-neutral-900" />
                                                        </span>
                                                    </button>
                                                )}
                                            </div>
                                            <div className="flex min-w-0 flex-1 flex-col gap-1.5">
                                                <p className="font-medium">
                                                    {episode.number !== null && episode.number !== undefined && (
                                                        <span className="text-muted-foreground">{episode.number}. </span>
                                                    )}
                                                    {episode.title}
                                                </p>
                                                <div className="flex flex-wrap gap-1">
                                                    {episode.badges.map((badge) => (
                                                        <Badge key={badge} variant="outline">
                                                            {badge}
                                                        </Badge>
                                                    ))}
                                                    {!episode.enabled && (
                                                        <Badge variant="secondary" className={tones.danger}>
                                                            {__('Disabled')}
                                                        </Badge>
                                                    )}
                                                </div>
                                                {episode.plot && <p className="line-clamp-2 text-sm text-muted-foreground">{episode.plot}</p>}
                                            </div>
                                        </div>
                                    ))}
                                </TabsContent>
                            ))}
                        </Tabs>
                    </CardContent>
                </Card>
            )}
        </div>
    );
}
