import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { ResourceForm } from '@/components/resource/resource-form';
import { Card, CardContent } from '@/components/ui/card';
import { PageHeader } from '@/layouts/app-layout';
import { type PageProps } from '@/wayfinder/pages';

/**
 * A custom playlist's create and edit page: its form, then (once saved) its live channels, VOD,
 * series, groups and categories, a tab each.
 */
export default function Edit({ title, actions, form, table }: PageProps<'custom-playlists/Edit'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} />} />
            <div className="grid gap-4 p-4">
                <ResourceForm form={form} />
                {table && (
                    <Card className="min-w-0">
                        <CardContent className="min-w-0">
                            <DataTable table={table} />
                        </CardContent>
                    </Card>
                )}
            </div>
        </>
    );
}
