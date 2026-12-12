import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** Channel Scrubbers (`ChannelScrubberResource`). */
export default function Index({ table }: PageProps<'channel-scrubbers/Index'>) {
    return (
        <>
            <Head title={__('Channel Scrubbers')} />
            <PageHeader title={__('Channel Scrubbers')} actions={<HeaderActions actions={table.header_actions} />} />
            <div className="grid gap-4 p-4">
                <p className="text-sm text-muted-foreground">
                    {__(
                        'Scrubber tasks run after Playlist sync to check for dead URLs and automatically disable failing channels based on the configuration.',
                    )}
                </p>
                <DataTable table={table} />
            </div>
        </>
    );
}
