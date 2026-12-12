import { Head } from '@inertiajs/react';
import { ExternalLink, Film, Tv } from 'lucide-react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable, tones } from '@/components/resource/data-table';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** A series' or VOD's view page (`ViewSeries`, `ViewVod`): the hero, the cast, and a series' episodes. */
export default function Show({ title, actions, media, table }: PageProps<'media/Show'>) {
    const Placeholder = media.kind === 'series' ? Tv : Film;
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} />} />
            <div className="grid gap-4 p-4">
                <div className="relative overflow-hidden rounded-xl border bg-muted">
                    {media.backdrop && (
                        <>
                            <img src={media.backdrop} alt="" className="absolute inset-0 h-full w-full object-cover" />
                            <div className="absolute inset-0 bg-gradient-to-r from-background via-background/85 to-background/30" />
                        </>
                    )}
                    <div className="relative flex flex-col gap-6 p-6 md:flex-row">
                        {media.poster ? (
                            <img src={media.poster} alt={media.name} className="h-72 w-48 shrink-0 rounded-lg object-cover shadow-xl" />
                        ) : (
                            <div className="flex h-72 w-48 shrink-0 items-center justify-center rounded-lg bg-background/60">
                                <Placeholder className="size-16 text-muted-foreground" />
                            </div>
                        )}
                        <div className="flex min-w-0 flex-1 flex-col gap-4">
                            {media.clear_logo ? (
                                <img src={media.clear_logo} alt={media.name} className="max-h-24 w-auto max-w-md object-contain object-left" />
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
                                {media.cast_list.map((member) => (
                                    <div key={`${member.name}-${member.character ?? ''}`} className="w-24 shrink-0 text-center">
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
                                    </div>
                                ))}
                            </div>
                        </CardContent>
                    </Card>
                )}
                {table && (
                    <Card className="min-w-0">
                        <CardHeader>
                            <CardTitle>{__('Episodes')}</CardTitle>
                        </CardHeader>
                        <CardContent className="min-w-0">
                            <DataTable table={table} />
                        </CardContent>
                    </Card>
                )}
            </div>
        </>
    );
}
