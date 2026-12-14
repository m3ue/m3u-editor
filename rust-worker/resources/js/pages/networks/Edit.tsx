import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { RecordTabs } from '@/components/resource/record-tabs';
import { ResourceForm } from '@/components/resource/resource-form';
import { PageHeader } from '@/layouts/app-layout';
import { type PageProps } from '@/wayfinder/pages';

/** A network's create and edit page: its form, then (once saved) the content it plays. */
export default function Edit({ title, actions, form, table }: PageProps<'networks/Edit'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} />} />
            <RecordTabs
                tabs={[
                    table && {
                        value: 'content',
                        label: 'Content',
                        count: table.pagination.total,
                        content: <DataTable table={table} headerActions />,
                    },
                    { value: 'details', label: 'Details', content: <ResourceForm form={form} /> },
                ]}
            />
        </>
    );
}
