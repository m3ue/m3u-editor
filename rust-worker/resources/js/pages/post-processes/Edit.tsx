import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { ResourceForm } from '@/components/resource/resource-form';
import { PageHeader } from '@/layouts/app-layout';
import { type PageProps } from '@/wayfinder/pages';

/** A post process's create and edit page: its form, then (once saved) what it's assigned to and its logs. */
export default function Edit({ title, actions, form, table }: PageProps<'post-processes/Edit'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} />} />
            <div className="grid gap-4 p-4">
                <ResourceForm form={form} />
                {table && <DataTable table={table} />}
            </div>
        </>
    );
}
