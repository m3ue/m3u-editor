import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { RecordTabs } from '@/components/resource/record-tabs';
import { ResourceForm } from '@/components/resource/resource-form';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** A media server's form page, with its movies or series below (its relation managers' tabs). */
export default function Edit({ title, actions, form, table }: PageProps<'media-server-integrations/Edit'>) {
    return (
        <>
            <Head title={`${__('Edit')} ${title}`} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} />} />
            <RecordTabs
                tabs={[
                    { value: 'details', label: 'Details', content: <ResourceForm form={form} /> },
                    table && { value: 'library', label: 'Library', content: <DataTable table={table} headerActions /> },
                ]}
            />
        </>
    );
}
