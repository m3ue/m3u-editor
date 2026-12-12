import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { tones } from '@/components/resource/data-table';
import { Badge } from '@/components/ui/badge';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { Entry } from '@/pages/epgs/Show';
import { type PageProps } from '@/wayfinder/pages';

/** A labeled image, shown only when there is one. */
function Visual({ label, src, className }: { label: string; src: string | null; className: string }) {
    if (!src) {
        return null;
    }
    return (
        <Entry label={label}>
            <img src={src} alt={__(label)} className={className} />
        </Entry>
    );
}

/** A recording's page (`ViewDvrRecording`): its artwork, show information, timing and file. */
export default function Show({ recording, actions }: PageProps<'dvr-recordings/Show'>) {
    const hasVisuals = recording.series_poster || recording.episode_cover || recording.programme_icon || recording.channel_icon;
    return (
        <>
            <Head title={__('View DVR Recording')} />
            <PageHeader title={recording.title} actions={<HeaderActions actions={actions} />} />
            <div className="grid gap-4 p-4 lg:grid-cols-3">
                {hasVisuals && (
                    <Card className="lg:col-span-1">
                        <CardHeader>
                            <CardTitle>{__('Visuals')}</CardTitle>
                        </CardHeader>
                        <CardContent className="grid gap-4">
                            <Visual label="Series Poster" src={recording.series_poster} className="max-h-[300px] rounded-lg object-cover" />
                            <Visual label="Episode Cover" src={recording.episode_cover} className="max-h-[200px] rounded-lg object-cover" />
                            <div className="grid grid-cols-2 gap-4">
                                <Visual label="Programme Icon" src={recording.programme_icon} className="h-20 w-20 rounded-md object-cover" />
                                <Visual
                                    label="Channel Icon"
                                    src={recording.channel_icon}
                                    className="h-20 w-auto max-w-full rounded-md object-contain"
                                />
                            </div>
                        </CardContent>
                    </Card>
                )}
                <div className={`grid gap-4 ${hasVisuals ? 'lg:col-span-2' : 'lg:col-span-3'}`}>
                    <Card>
                        <CardHeader>
                            <CardTitle>{__('Show Information')}</CardTitle>
                        </CardHeader>
                        <CardContent>
                            <dl className="grid gap-4 sm:grid-cols-2">
                                <div className="sm:col-span-2">
                                    <Entry label="Title">
                                        <span className="text-lg font-bold">{recording.title}</span>
                                    </Entry>
                                </div>
                                <div className="sm:col-span-2">
                                    <Entry label="Subtitle">{recording.subtitle ?? '-'}</Entry>
                                </div>
                                <Entry label="Status">
                                    <Badge variant="secondary" className={tones[recording.status_tone]}>
                                        {recording.status}
                                    </Badge>
                                </Entry>
                                {recording.post_processing_step && <Entry label="Current Step">{recording.post_processing_step}</Entry>}
                                <Entry label="Channel">{recording.channel ?? '-'}</Entry>
                                <Entry label="Playlist">{recording.playlist ?? '-'}</Entry>
                                {recording.season !== null && <Entry label="Season">{recording.season}</Entry>}
                                {recording.episode !== null && <Entry label="Episode">{recording.episode}</Entry>}
                                {recording.description && (
                                    <div className="sm:col-span-2">
                                        <Entry label="Description">
                                            <span className="font-normal whitespace-pre-line">{recording.description}</span>
                                        </Entry>
                                    </div>
                                )}
                            </dl>
                        </CardContent>
                    </Card>
                    <Card>
                        <CardHeader>
                            <CardTitle>{__('Timing')}</CardTitle>
                        </CardHeader>
                        <CardContent>
                            <dl className="grid gap-4 sm:grid-cols-2">
                                <Entry label="Scheduled start">{recording.scheduled_start}</Entry>
                                <Entry label="Scheduled end">{recording.scheduled_end}</Entry>
                                {recording.actual_start && <Entry label="Actual start">{recording.actual_start}</Entry>}
                                {recording.actual_end && <Entry label="Actual end">{recording.actual_end}</Entry>}
                                <Entry label="Duration">{recording.duration}</Entry>
                            </dl>
                        </CardContent>
                    </Card>
                    <Card>
                        <CardHeader>
                            <CardTitle>{__('File Details')}</CardTitle>
                        </CardHeader>
                        <CardContent>
                            <dl className="grid gap-4 sm:grid-cols-2">
                                <Entry label="File Size">{recording.file_size}</Entry>
                                <div className="sm:col-span-2">
                                    <Entry label="File path">
                                        <span className="font-mono break-all">{recording.file_path}</span>
                                    </Entry>
                                </div>
                                {recording.error_message && (
                                    <div className="sm:col-span-2">
                                        <Entry label="Error">
                                            <span className="text-destructive">{recording.error_message}</span>
                                        </Entry>
                                    </div>
                                )}
                            </dl>
                        </CardContent>
                    </Card>
                </div>
            </div>
        </>
    );
}
