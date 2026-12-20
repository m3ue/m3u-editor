import { Head } from '@inertiajs/react';

import { ChannelDetails } from '@/components/channel-details';
import { HeaderActions } from '@/components/resource/action-button';
import { PageHeader } from '@/layouts/app-layout';
import { type PageProps } from '@/wayfinder/pages';

/** A live channel's page: who it is, where it streams from, and what its last probe found. */
export default function Show({ title, actions, ...details }: PageProps<'channels/Show'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} />} />
            <div className="p-4">
                <ChannelDetails {...details} />
            </div>
        </>
    );
}
