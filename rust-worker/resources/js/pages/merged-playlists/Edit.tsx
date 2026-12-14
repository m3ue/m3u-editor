import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { RecordTabs } from '@/components/resource/record-tabs';
import { ResourceForm } from '@/components/resource/resource-form';
import { PageHeader } from '@/layouts/app-layout';
import { type PageProps } from '@/wayfinder/pages';

/** A merged playlist's create and edit page: its form, then (once saved) its source playlists. */
export default function Edit({ title, actions, form, table }: PageProps<'merged-playlists/Edit'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} />} />
            <RecordTabs
                tabs={[
                    { value: 'details', label: 'Details', content: <ResourceForm form={form} /> },
                    table && {
                        value: 'playlists',
                        label: 'Playlists',
                        count: table.pagination.total,
                        content: <DataTable table={table} headerActions />,
                    },
                ]}
            />
        </>
    );
}
