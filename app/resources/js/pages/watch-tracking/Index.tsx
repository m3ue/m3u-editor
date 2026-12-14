import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** Watch Tracking (`WatchHistoryIntegrationResource`). */
export default function Index({ table }: PageProps<'watch-tracking/Index'>) {
    return (
        <>
            <Head title={__('Watch Tracking')} />
            <PageHeader title={__('Watch Tracking')} actions={<HeaderActions actions={table.header_actions} />} />
            <div className="grid gap-4 p-4">
                <p className="text-sm text-muted-foreground">
                    {__('Send watch progress from Playlist Auths to Trakt, SIMKL or MDBList, and import or export existing watch history.')}
                </p>
                <DataTable table={table} />
            </div>
        </>
    );
}
