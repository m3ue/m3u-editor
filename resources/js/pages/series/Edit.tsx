import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { RecordTabs } from '@/components/resource/record-tabs';
import { ResourceForm } from '@/components/resource/resource-form';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** A series' edit page (`EditSeries`): its episodes (`EpisodesRelationManager`) first, then its form. */
export default function Edit({ title, actions, form, table }: PageProps<'series/Edit'>) {
    return (
        <>
            <Head title={`${__('Edit')} ${title}`} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} />} />
            <RecordTabs
                tabs={[
                    { value: 'episodes', label: 'Episodes', count: table.pagination.total, content: <DataTable table={table} headerActions /> },
                    { value: 'details', label: 'Details', content: <ResourceForm form={form} /> },
                ]}
            />
        </>
    );
}
