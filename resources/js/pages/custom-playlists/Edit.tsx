import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { RecordTabs } from '@/components/resource/record-tabs';
import { ResourceForm } from '@/components/resource/resource-form';
import { PageHeader } from '@/layouts/app-layout';
import { type PageProps } from '@/wayfinder/pages';

/**
 * A custom playlist's create and edit page: its form, then (once saved) its live channels, VOD,
 * series, groups and categories, a tab each.
 */
export default function Edit({ title, actions, form, table, reorder }: PageProps<'custom-playlists/Edit'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} />} />
            <RecordTabs
                tabs={[
                    table && {
                        value: 'content',
                        label: 'Content',
                        content: <DataTable table={table} reorder={reorder ?? undefined} headerActions />,
                    },
                    { value: 'details', label: 'Details', content: <ResourceForm form={form} /> },
                ]}
            />
        </>
    );
}
