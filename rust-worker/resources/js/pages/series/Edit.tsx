import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { ResourceForm } from '@/components/resource/resource-form';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** A series' edit page (`EditSeries`): its form, then its episodes (`EpisodesRelationManager`). */
export default function Edit({ title, actions, form, table }: PageProps<'series/Edit'>) {
    return (
        <>
            <Head title={`${__('Edit')} ${title}`} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} />} />
            <div className="grid gap-4 p-4">
                <ResourceForm form={form} />
                <Card className="min-w-0">
                    <CardHeader>
                        <CardTitle>{__('Episodes')}</CardTitle>
                    </CardHeader>
                    <CardContent className="min-w-0">
                        <DataTable table={table} />
                    </CardContent>
                </Card>
            </div>
        </>
    );
}
