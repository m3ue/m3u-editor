import { Head, useForm } from '@inertiajs/react';
import { Clapperboard, Film, Plus } from 'lucide-react';
import { type FormEvent, useEffect, useState } from 'react';

import { DataTable } from '@/components/resource/data-table';
import { TmdbSearch } from '@/components/resource/tmdb-search';
import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { Field, FieldDescription, FieldError, FieldGroup, FieldLabel } from '@/components/ui/field';
import { Input } from '@/components/ui/input';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Spinner } from '@/components/ui/spinner';
import { Switch } from '@/components/ui/switch';
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { PageHeader } from '@/layouts/app-layout';
import { fetchJson } from '@/lib/http';
import { __ } from '@/lib/i18n';
import { type AddProgress, type Choice, type PageProps } from '@/wayfinder/pages';

type ProgressForm = {
    media_type: string;
    tmdb_id: string;
    season_number: string;
    episode_number: string;
    position: string;
    duration: string;
    completed: boolean;
};

/** A GET of one of the dialog's helper routes, with the pick as its query. */
async function getJson<T>(url: string, params: Record<string, string>): Promise<T | null> {
    const response = await fetchJson(`${url}?${new URLSearchParams(params)}`);
    return response.ok ? ((await response.json()) as T) : null;
}

/**
 * Add Progress (`addProgressAction()`): pick a movie or series on TMDB (and, for a series, the
 * season and episode), then where the viewer is in it. Titles the playlist lacks are added
 * unlinked, to relink once they arrive.
 */
function AddProgressDialog({ add, open, onOpenChange }: { add: AddProgress; open: boolean; onOpenChange: (open: boolean) => void }) {
    const blank: ProgressForm = {
        media_type: add.media_type,
        tmdb_id: '',
        season_number: '1',
        episode_number: '',
        position: '0:00',
        duration: '',
        completed: false,
    };
    const form = useForm<ProgressForm>(blank);
    const { data, setData } = form;
    const series = data.media_type === 'tv';
    const [episodes, setEpisodes] = useState<Choice[] | null>(null);
    const [loadingEpisodes, setLoadingEpisodes] = useState(false);

    useEffect(() => {
        if (open) {
            form.setDefaults(blank);
            form.reset();
            form.clearErrors();
        }
        // Reset only as the dialog opens
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [open, add.media_type]);

    // A series' episodes for the picked season
    useEffect(() => {
        if (!series || data.tmdb_id === '' || data.season_number === '') {
            setEpisodes(null);
            return;
        }
        let current = true;
        setLoadingEpisodes(true);
        void getJson<Choice[]>(add.episodes_url, { tmdb_id: data.tmdb_id, season: data.season_number })
            .then((found) => current && setEpisodes(found ?? []))
            .finally(() => current && setLoadingEpisodes(false));
        return () => {
            current = false;
        };
    }, [add.episodes_url, series, data.tmdb_id, data.season_number]);

    // The pick's runtime fills the duration
    useEffect(() => {
        if (data.tmdb_id === '' || (series && data.episode_number === '')) {
            return;
        }
        let current = true;
        void getJson<{ duration: string | null }>(add.duration_url, {
            media_type: data.media_type,
            tmdb_id: data.tmdb_id,
            season: data.season_number,
            episode: data.episode_number,
        }).then((found) => current && setData('duration', found?.duration ?? ''));
        return () => {
            current = false;
        };
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [add.duration_url, data.tmdb_id, data.episode_number]);

    const switchType = (mediaType: string) =>
        setData((current) => ({ ...current, media_type: mediaType, tmdb_id: '', episode_number: '', duration: '' }));

    const submit = (event: FormEvent) => {
        event.preventDefault();
        form.post(add.url, { preserveScroll: true, preserveState: true, onSuccess: () => onOpenChange(false) });
    };

    return (
        <Dialog open={open} onOpenChange={onOpenChange}>
            <DialogContent className="sm:max-w-3xl">
                <form onSubmit={submit} className="grid max-h-[85vh] gap-4 overflow-y-auto">
                    <DialogHeader>
                        <DialogTitle>{__('Add Watch Progress')}</DialogTitle>
                        <DialogDescription>
                            {__(
                                "Search TMDB for a movie or episode. Titles that aren't in this playlist are added as unlinked and can be relinked once the content is available.",
                            )}
                        </DialogDescription>
                    </DialogHeader>
                    <FieldGroup>
                        <Tabs value={data.media_type} onValueChange={switchType}>
                            <TabsList>
                                <TabsTrigger value="movie">
                                    <Film />
                                    {__('Movie')}
                                </TabsTrigger>
                                <TabsTrigger value="tv">
                                    <Clapperboard />
                                    {__('Series')}
                                </TabsTrigger>
                            </TabsList>
                        </Tabs>
                        <Field data-invalid={!!form.errors.tmdb_id}>
                            <FieldLabel>{__('Search TMDB')}</FieldLabel>
                            <TmdbSearch
                                key={data.media_type}
                                kind={data.media_type}
                                url={add.search_url}
                                value={null}
                                submits={false}
                                onChange={(id) => setData((current) => ({ ...current, tmdb_id: id, episode_number: '', duration: '' }))}
                            />
                            <FieldDescription>{__('Search by title, or enter a TMDB ID or themoviedb.org link.')}</FieldDescription>
                            {form.errors.tmdb_id && <FieldError>{form.errors.tmdb_id}</FieldError>}
                        </Field>
                        {series && data.tmdb_id !== '' && (
                            <div className="grid gap-4 sm:grid-cols-[8rem_1fr]">
                                <Field data-invalid={!!form.errors.season_number}>
                                    <FieldLabel htmlFor="season_number">{__('Season')}</FieldLabel>
                                    <Input
                                        id="season_number"
                                        type="number"
                                        min={0}
                                        value={data.season_number}
                                        onChange={(event) =>
                                            setData((current) => ({ ...current, season_number: event.target.value, episode_number: '' }))
                                        }
                                    />
                                    {form.errors.season_number && <FieldError>{form.errors.season_number}</FieldError>}
                                </Field>
                                <Field data-invalid={!!form.errors.episode_number}>
                                    <FieldLabel htmlFor="episode_number">{__('Episode')}</FieldLabel>
                                    <Select value={data.episode_number} onValueChange={(value) => setData('episode_number', value)}>
                                        <SelectTrigger id="episode_number" className="w-full" disabled={loadingEpisodes || !episodes?.length}>
                                            {loadingEpisodes ? <Spinner /> : null}
                                            <SelectValue
                                                placeholder={
                                                    episodes && episodes.length === 0
                                                        ? __('No episodes found for this season')
                                                        : __('Select an episode')
                                                }
                                            />
                                        </SelectTrigger>
                                        <SelectContent>
                                            {(episodes ?? []).map((episode) => (
                                                <SelectItem key={episode.value} value={episode.value}>
                                                    {episode.label}
                                                </SelectItem>
                                            ))}
                                        </SelectContent>
                                    </Select>
                                    {form.errors.episode_number && <FieldError>{form.errors.episode_number}</FieldError>}
                                </Field>
                            </div>
                        )}
                        <div className="grid gap-4 sm:grid-cols-2">
                            <Field data-invalid={!!form.errors.position}>
                                <FieldLabel htmlFor="position">{__('Position')}</FieldLabel>
                                <Input
                                    id="position"
                                    placeholder="42:09"
                                    value={data.position}
                                    onChange={(event) => setData('position', event.target.value)}
                                />
                                <FieldDescription>{__('h:mm:ss, m:ss or minutes')}</FieldDescription>
                                {form.errors.position && <FieldError>{form.errors.position}</FieldError>}
                            </Field>
                            <Field data-invalid={!!form.errors.duration}>
                                <FieldLabel htmlFor="duration">{__('Duration')}</FieldLabel>
                                <Input
                                    id="duration"
                                    placeholder="1:26:03"
                                    value={data.duration}
                                    onChange={(event) => setData('duration', event.target.value)}
                                />
                                {form.errors.duration && <FieldError>{form.errors.duration}</FieldError>}
                            </Field>
                        </div>
                        <Field orientation="horizontal">
                            <Switch id="completed" checked={data.completed} onCheckedChange={(checked) => setData('completed', checked)} />
                            <FieldLabel htmlFor="completed">{__('Completed')}</FieldLabel>
                        </Field>
                    </FieldGroup>
                    <DialogFooter>
                        <Button type="button" variant="outline" onClick={() => onOpenChange(false)}>
                            {__('Cancel')}
                        </Button>
                        <Button type="submit" disabled={form.processing || data.tmdb_id === '' || (series && data.episode_number === '')}>
                            {form.processing && <Spinner />}
                            {__('Add')}
                        </Button>
                    </DialogFooter>
                </form>
            </DialogContent>
        </Dialog>
    );
}

/** A playlist viewer's page (`ViewPlaylistViewer`): its watch progress, one tab per content type. */
export default function Show({ title, table, add_progress }: PageProps<'playlist-viewers/Show'>) {
    const [adding, setAdding] = useState(false);
    const addButton = add_progress && (
        <Tooltip>
            <TooltipTrigger asChild>
                {/* A disabled button doesn't raise its tooltip, so the span does */}
                <span tabIndex={add_progress.unavailable ? 0 : -1}>
                    <Button size="sm" disabled={!!add_progress.unavailable} onClick={() => setAdding(true)}>
                        <Plus />
                        {__('Add Progress')}
                    </Button>
                </span>
            </TooltipTrigger>
            {add_progress.unavailable && <TooltipContent>{add_progress.unavailable}</TooltipContent>}
        </Tooltip>
    );
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} actions={addButton} />
            <div className="grid gap-4 p-4">
                <DataTable table={table} headerActions />
            </div>
            {add_progress && <AddProgressDialog add={add_progress} open={adding} onOpenChange={setAdding} />}
        </>
    );
}
