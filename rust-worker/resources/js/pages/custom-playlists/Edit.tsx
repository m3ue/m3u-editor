import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { ResourceForm } from '@/components/resource/resource-form';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** A custom playlist's create and edit page: its form, then (once saved) its groups and categories. */
export default function Edit({ title, actions, form, table }: PageProps<'custom-playlists/Edit'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} />} />
            <div className="grid gap-4 p-4">
                <ResourceForm form={form} />
                {table && (
                    <Card className="min-w-0">
                        <CardHeader>
                            <CardTitle>{__('Groups & Categories')}</CardTitle>
                        </CardHeader>
                        <CardContent className="min-w-0">
                            <DataTable table={table} />
                        </CardContent>
                    </Card>
                )}
            </div>
        </>
    );
}
