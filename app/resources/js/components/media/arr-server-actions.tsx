import { ChevronDown, Download, ListVideo, RefreshCw, Search, Send } from 'lucide-react';
import { useState } from 'react';
import { toast } from 'sonner';

import {
    AlertDialog,
    AlertDialogAction,
    AlertDialogCancel,
    AlertDialogContent,
    AlertDialogDescription,
    AlertDialogFooter,
    AlertDialogHeader,
    AlertDialogTitle,
} from '@/components/ui/alert-dialog';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import { Spinner } from '@/components/ui/spinner';
import { fetchJson } from '@/lib/http';
import { __ } from '@/lib/i18n';

/** A server's lookup item, as the search answered it. */
export interface ArrItem {
    integrationId: number;
    integrationType: string;
    existsInLibrary?: boolean;
    libraryId?: number | null;
    [key: string]: unknown;
}

interface Release {
    guid: string;
    title: string;
    indexerId: number;
    size: number;
    quality: string;
    protocol: string;
    rejections: string[];
    approved: boolean;
}

interface Releases {
    success: boolean;
    title: string | null;
    message: string | null;
    releases: Release[];
    library_id: number | null;
    episode_id: number | null;
    label: string | null;
}

interface Outcome {
    success: boolean;
    title: string;
    message: string | null;
}

interface Episode {
    seasonNumber: number;
    episodeNumber: number;
    title: string;
    airDate: string | null;
}

/** A release's size, as the old panel showed it. */
function size(bytes: number): string {
    if (bytes >= 1024 ** 3) {
        return `${(bytes / 1024 ** 3).toFixed(2)} GB`;
    }
    return `${Math.round(bytes / 1024 ** 2)} MB`;
}

function notify(outcome: Outcome | null) {
    if (outcome?.success) {
        toast.success(outcome.title, { description: outcome.message ?? undefined });
    } else {
        toast.error(outcome?.title ?? __('Request Failed'), { description: outcome?.message ?? undefined });
    }
}

/**
 * The detail sheet's server actions (the old panel's detail panel): an automatic search, an
 * interactive search's releases to download (a rejected one only after a confirmation), and a
 * series' episodes, each requested or searched alone.
 */
export function ArrServerActions({ base, item, onLibrary }: { base: string; item: ArrItem; onLibrary: (libraryId: number) => void }) {
    const sonarr = item.integrationType === 'sonarr';
    const inLibrary = Boolean(item.existsInLibrary);
    const [busy, setBusy] = useState<string | null>(null);
    const [releases, setReleases] = useState<Releases | null>(null);
    const [forcing, setForcing] = useState<Release | null>(null);
    const [episodes, setEpisodes] = useState<{ list: Episode[]; downloaded: Set<string> } | null>(null);
    const [lastSearch, setLastSearch] = useState<{ season?: number; episode?: number; add?: boolean }>({});

    async function post<T>(path: string, body: Record<string, unknown>): Promise<T | null> {
        const response = await fetchJson(`${base}/${path}`, {
            method: 'POST',
            body: JSON.stringify({ integration_id: item.integrationId, item, ...body }),
        }).catch(() => null);
        return response?.ok ? ((await response.json()) as T) : null;
    }

    async function search(options: { season?: number; episode?: number; add?: boolean } = {}) {
        setBusy('releases');
        setLastSearch(options);
        setReleases(null);
        try {
            const found = await post<Releases>('releases', options);
            if (found?.library_id) {
                onLibrary(found.library_id);
            }
            if (found?.success) {
                setReleases(found);
            } else {
                toast.error(found?.title ?? __('Search Failed'), { description: found?.message ?? undefined });
            }
        } finally {
            setBusy(null);
        }
    }

    async function automaticSearch() {
        setBusy('automatic');
        try {
            notify(await post<Outcome>('automatic-search', {}));
        } finally {
            setBusy(null);
        }
    }

    async function download(release: Release) {
        if (!releases?.library_id) {
            return;
        }
        setBusy(release.guid);
        try {
            const response = await fetchJson(`${base}/download`, {
                method: 'POST',
                body: JSON.stringify({
                    integration_id: item.integrationId,
                    library_id: releases.library_id,
                    guid: release.guid,
                    indexer_id: release.indexerId,
                    episode_id: releases.episode_id,
                }),
            }).catch(() => null);
            const outcome = response?.ok ? ((await response.json()) as Outcome) : null;
            notify(outcome);
            if (outcome?.success) {
                setReleases(null);
            }
        } finally {
            setBusy(null);
        }
    }

    async function loadEpisodes() {
        if (episodes !== null) {
            return;
        }
        const found = await post<{ episodes: Episode[]; downloaded: string[] }>('episodes', {});
        setEpisodes({ list: found?.episodes ?? [], downloaded: new Set(found?.downloaded ?? []) });
    }

    async function requestEpisode(season: number, episode: number) {
        setBusy(`episode-${season}-${episode}`);
        try {
            notify(await post<Outcome>('episode', { season, episode }));
        } finally {
            setBusy(null);
        }
    }

    const seasons = new Map<number, Episode[]>();
    for (const episode of episodes?.list ?? []) {
        seasons.set(episode.seasonNumber, [...(seasons.get(episode.seasonNumber) ?? []), episode]);
    }

    return (
        <div className="space-y-3">
            <div className="flex flex-wrap gap-2">
                {inLibrary ? (
                    <Button size="sm" variant="outline" disabled={busy !== null} onClick={automaticSearch}>
                        {busy === 'automatic' ? <Spinner /> : <RefreshCw />}
                        {__('Trigger Automatic Search')}
                    </Button>
                ) : null}
                {inLibrary || !sonarr ? (
                    <Button size="sm" variant="outline" disabled={busy !== null} onClick={() => search({ add: !inLibrary })}>
                        {busy === 'releases' ? <Spinner /> : <Search />}
                        {inLibrary ? __('Interactive Search') : __('Pick Release')}
                    </Button>
                ) : null}
            </div>

            {releases ? (
                <div className="space-y-2 rounded-md border p-2">
                    <div className="flex items-center justify-between gap-2">
                        <p className="text-xs font-semibold">
                            {__('Releases')}
                            {releases.label ? ` (${releases.label})` : ''}
                        </p>
                        <Button size="xs" variant="ghost" disabled={busy !== null} onClick={() => search(lastSearch)}>
                            <RefreshCw />
                            {__('Refresh')}
                        </Button>
                    </div>
                    {releases.releases.length === 0 ? (
                        <p className="text-xs text-muted-foreground">{__('No releases found.')}</p>
                    ) : (
                        <div className="max-h-80 space-y-1 overflow-y-auto">
                            {releases.releases.map((release) => (
                                <div key={release.guid} className="flex items-start gap-2 rounded px-1 py-1 text-xs hover:bg-muted/50">
                                    <div className="min-w-0 flex-1">
                                        <p className={release.approved ? 'break-all' : 'break-all text-muted-foreground'}>{release.title}</p>
                                        <div className="mt-0.5 flex flex-wrap items-center gap-1">
                                            <Badge variant="secondary" className="px-1 py-0 text-[10px]">
                                                {release.quality}
                                            </Badge>
                                            <span className="text-muted-foreground">
                                                {size(release.size)} · {release.protocol}
                                            </span>
                                            {!release.approved ? (
                                                <span className="text-destructive" title={release.rejections.join('\n')}>
                                                    {__('Rejected')}
                                                </span>
                                            ) : null}
                                        </div>
                                    </div>
                                    <Button
                                        size="icon-xs"
                                        variant={release.approved ? 'outline' : 'ghost'}
                                        title={__('Download')}
                                        disabled={busy !== null}
                                        onClick={() => (release.approved ? download(release) : setForcing(release))}
                                    >
                                        {busy === release.guid ? <Spinner /> : <Download />}
                                    </Button>
                                </div>
                            ))}
                        </div>
                    )}
                </div>
            ) : null}

            {sonarr && typeof item.tvdbId === 'number' && item.tvdbId > 0 ? (
                <Collapsible onOpenChange={(open) => open && void loadEpisodes()}>
                    <CollapsibleTrigger asChild>
                        <Button size="sm" variant="ghost" className="group -ml-2">
                            <ListVideo />
                            {__('Episodes')}
                            <ChevronDown className="transition-transform group-data-[state=open]:rotate-180" />
                        </Button>
                    </CollapsibleTrigger>
                    <CollapsibleContent className="space-y-3 pt-2">
                        {episodes === null ? (
                            <Spinner className="size-4" />
                        ) : episodes.list.length === 0 ? (
                            <p className="text-xs text-muted-foreground">{__('No episode details available.')}</p>
                        ) : (
                            [...seasons.entries()].map(([season, list]) => (
                                <div key={season} className="space-y-1">
                                    <p className="text-xs font-semibold">{season === 0 ? __('Specials') : __('Season :n', { n: season })}</p>
                                    {list.map((episode) => {
                                        const key = `${episode.seasonNumber}:${episode.episodeNumber}`;
                                        const label = `E${String(episode.episodeNumber).padStart(2, '0')}`;
                                        const busyKey = `episode-${episode.seasonNumber}-${episode.episodeNumber}`;
                                        return (
                                            <div key={key} className="flex items-center gap-2 text-xs">
                                                <span className="w-8 shrink-0 text-muted-foreground tabular-nums">{label}</span>
                                                <span className="min-w-0 flex-1 truncate">{episode.title}</span>
                                                {episodes.downloaded.has(key) ? (
                                                    <Badge className="px-1 py-0 text-[10px]">{__('Downloaded')}</Badge>
                                                ) : null}
                                                <Button
                                                    size="icon-xs"
                                                    variant="ghost"
                                                    title={__('Interactive Search')}
                                                    disabled={busy !== null}
                                                    onClick={() => search({ season: episode.seasonNumber, episode: episode.episodeNumber })}
                                                >
                                                    <Search />
                                                </Button>
                                                <Button
                                                    size="icon-xs"
                                                    variant="ghost"
                                                    title={__('Request')}
                                                    disabled={busy !== null || episodes.downloaded.has(key)}
                                                    onClick={() => requestEpisode(episode.seasonNumber, episode.episodeNumber)}
                                                >
                                                    {busy === busyKey ? <Spinner /> : <Send />}
                                                </Button>
                                            </div>
                                        );
                                    })}
                                </div>
                            ))
                        )}
                    </CollapsibleContent>
                </Collapsible>
            ) : null}

            <AlertDialog open={forcing !== null} onOpenChange={(open) => !open && setForcing(null)}>
                <AlertDialogContent>
                    <AlertDialogHeader>
                        <AlertDialogTitle>{__('Force Download?')}</AlertDialogTitle>
                        <AlertDialogDescription>{__('This release was rejected by your quality profile. Download anyway?')}</AlertDialogDescription>
                    </AlertDialogHeader>
                    <AlertDialogFooter>
                        <AlertDialogCancel>{__('Cancel')}</AlertDialogCancel>
                        <AlertDialogAction
                            variant="destructive"
                            onClick={() => {
                                if (forcing) {
                                    void download(forcing);
                                }
                                setForcing(null);
                            }}
                        >
                            {__('Download')}
                        </AlertDialogAction>
                    </AlertDialogFooter>
                </AlertDialogContent>
            </AlertDialog>
        </div>
    );
}
