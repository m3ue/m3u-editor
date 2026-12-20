import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { RecordTabs } from '@/components/resource/record-tabs';
import { ResourceForm } from '@/components/resource/resource-form';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** A group's edit page (`EditGroup`, `EditVodGroup`): its settings, then its channels or merged groups. */
export default function Edit({ title, actions, values, form, table_title, table, reorder }: PageProps<'groups/Edit'>) {
    return (
        <>
            <Head title={`${__('Edit')} ${title}`} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} values={values} />} />
            <RecordTabs
                tabs={[
                    {
                        value: 'content',
                        label: table_title,
                        count: table.pagination.total,
                        content: <DataTable table={table} reorder={reorder} headerActions />,
                    },
                    { value: 'details', label: 'Details', content: <ResourceForm form={form} /> },
                ]}
            />
        </>
    );
}
