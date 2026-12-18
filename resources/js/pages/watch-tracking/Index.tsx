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
            <PageHeader
                title={__('Watch Tracking')}
                actions={<HeaderActions actions={table.header_actions} />}
                description={__('Send watch progress from Playlist Auths to Trakt, SIMKL or MDBList, and import or export existing watch history.')}
            />
            <div className="grid gap-4 p-4">
                <DataTable table={table} />
            </div>
        </>
    );
}
