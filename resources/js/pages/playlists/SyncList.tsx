import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { type PageProps } from '@/wayfinder/pages';

/** A source's Sync Runs, Sync Logs or failovers to review. */
export default function SyncList({ title, breadcrumbs, actions, table }: PageProps<'playlists/SyncList'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} breadcrumbs={breadcrumbs} actions={<HeaderActions actions={actions} />} />
            <div className="grid gap-4 p-4">
                <DataTable table={table} />
            </div>
        </>
    );
}
