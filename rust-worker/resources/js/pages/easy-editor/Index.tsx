import { Head, router } from '@inertiajs/react';
import { CircleArrowLeft, Film, Tv } from 'lucide-react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { Label } from '@/components/ui/label';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** A new playlist or content type starts with no group picked, on the panes' first pages. */
function pick(playlistId: number | null, contentType: string) {
    router.get('/easy-editor', { playlistId, contentType }, { preserveScroll: true });
}

/** A playlist's groups on the left, the picked group's channels on the right. */
export default function EasyEditor({
    title,
    subheading,
    playlists,
    playlist_id,
    content_type,
    selected_group,
    group_name,
    groups,
    channels,
}: PageProps<'easy-editor/Index'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} />
            <div className="grid gap-4 p-4">
                <p className="text-sm text-muted-foreground">{subheading}</p>
                <div className="grid max-w-xl gap-4 sm:grid-cols-2">
                    <div className="grid gap-2">
                        <Label>{__('Playlist')}</Label>
                        <Select
                            value={playlist_id === null ? undefined : String(playlist_id)}
                            onValueChange={(value) => pick(Number(value), content_type)}
                        >
                            <SelectTrigger className="w-full">
                                <SelectValue placeholder={__('Playlist')} />
                            </SelectTrigger>
                            <SelectContent>
                                {playlists.map((playlist) => (
                                    <SelectItem key={playlist.value} value={playlist.value}>
                                        {playlist.label}
                                    </SelectItem>
                                ))}
                            </SelectContent>
                        </Select>
                    </div>
                    <div className="grid gap-2">
                        <Label>{__('Content')}</Label>
                        <div className="flex gap-2">
                            <Button variant={content_type === 'live' ? 'default' : 'outline'} size="sm" onClick={() => pick(playlist_id, 'live')}>
                                <Tv />
                                {__('Live TV')}
                            </Button>
                            <Button variant={content_type === 'vod' ? 'default' : 'outline'} size="sm" onClick={() => pick(playlist_id, 'vod')}>
                                <Film />
                                {__('VOD')}
                            </Button>
                        </div>
                    </div>
                </div>

                {groups ? (
                    <div className="flex flex-col gap-4 lg:flex-row lg:items-start">
                        <div className="w-full lg:w-[26rem] lg:shrink-0 xl:w-[30rem]">
                            <Card className="gap-3 py-4">
                                <CardHeader className="flex flex-row items-center justify-between gap-2 px-4">
                                    <CardTitle>{__('Groups')}</CardTitle>
                                    <HeaderActions actions={groups.header_actions} />
                                </CardHeader>
                                <CardContent className="px-4">
                                    <DataTable
                                        key={`groups-${playlist_id}-${content_type}`}
                                        table={groups}
                                        name="groups"
                                        reorder="/easy-editor/groups/reorder"
                                        drop="/easy-editor/groups/{key}/move"
                                    />
                                </CardContent>
                            </Card>
                        </div>
                        <div className="w-full min-w-0 flex-1">
                            {channels && selected_group !== null ? (
                                <Card className="gap-3 py-4">
                                    <CardHeader className="px-4">
                                        <CardTitle>{group_name}</CardTitle>
                                    </CardHeader>
                                    <CardContent className="px-4">
                                        <DataTable
                                            key={`channels-${selected_group}`}
                                            table={channels}
                                            name="channels"
                                            reorder="/easy-editor/channels/reorder"
                                            dragOut
                                        />
                                    </CardContent>
                                </Card>
                            ) : (
                                <Card>
                                    <CardContent className="flex flex-col items-center justify-center gap-2 py-16 text-center">
                                        <CircleArrowLeft className="size-8 text-muted-foreground" />
                                        <p className="text-sm font-medium">{__('Select a group')}</p>
                                        <p className="max-w-sm text-sm text-muted-foreground">
                                            {__(
                                                'Pick a group on the left to view, edit and sort its channels. Channels are always edited one group at a time.',
                                            )}
                                        </p>
                                    </CardContent>
                                </Card>
                            )}
                        </div>
                    </div>
                ) : (
                    <Card>
                        <CardContent className="text-sm text-muted-foreground">
                            {__('Create a playlist first, then come back here to edit its groups and channels.')}
                        </CardContent>
                    </Card>
                )}
            </div>
        </>
    );
}
