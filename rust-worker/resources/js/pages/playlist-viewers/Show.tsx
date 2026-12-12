import { Head } from '@inertiajs/react';

import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { type PageProps } from '@/wayfinder/pages';

/** A playlist viewer's page (`ViewPlaylistViewer`): its watch progress, one tab per content type. */
export default function Show({ title, table }: PageProps<'playlist-viewers/Show'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} />
            <div className="grid gap-4 p-4">
                <DataTable table={table} />
            </div>
        </>
    );
}
