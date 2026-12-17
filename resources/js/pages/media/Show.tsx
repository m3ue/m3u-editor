import { Head } from '@inertiajs/react';

import { MediaDetailBody } from '@/components/media/media-detail';
import { HeaderActions } from '@/components/resource/action-button';
import { PageHeader } from '@/layouts/app-layout';
import { type PageProps } from '@/wayfinder/pages';

/** A series' or VOD's view page (`ViewSeries`, `ViewVod`): the hero, the cast, and a series' seasons and episodes. */
export default function Show({ title, actions, media, seasons }: PageProps<'media/Show'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} />} />
            <MediaDetailBody media={media} seasons={seasons} />
        </>
    );
}
