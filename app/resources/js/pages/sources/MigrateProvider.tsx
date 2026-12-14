import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { ResourceForm } from '@/components/resource/resource-form';
import { PageHeader } from '@/layouts/app-layout';
import { type PageProps } from '@/wayfinder/pages';

export default function MigrateProvider({ title, subheading, form, table }: PageProps<'sources/MigrateProvider'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} />
            <div className="grid gap-4 p-4">
                <p className="text-sm text-muted-foreground">{subheading}</p>
                <ResourceForm form={form} />
                <div className="flex justify-end">
                    <HeaderActions actions={table.header_actions} />
                </div>
                <DataTable table={table} />
            </div>
        </>
    );
}
