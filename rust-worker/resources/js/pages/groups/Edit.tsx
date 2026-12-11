import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { ResourceForm } from '@/components/resource/resource-form';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** A group's edit page (`EditGroup`, `EditVodGroup`): its settings, then its channels or merged groups. */
export default function Edit({ title, actions, values, form, table_title, table }: PageProps<'groups/Edit'>) {
    return (
        <>
            <Head title={`${__('Edit')} ${title}`} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} values={values} />} />
            <div className="grid gap-4 p-4">
                <ResourceForm form={form} />
                <Card className="min-w-0">
                    <CardHeader>
                        <CardTitle>{table_title}</CardTitle>
                    </CardHeader>
                    <CardContent className="min-w-0">
                        <DataTable table={table} />
                    </CardContent>
                </Card>
            </div>
        </>
    );
}
