import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { DetailList } from '@/components/resource/details';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** A sync log's page: its summary and the channels, groups, categories and series it added and removed. */
export default function SyncStatus({ title, actions, details, table }: PageProps<'playlists/SyncStatus'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} />} />
            <div className="grid gap-4 p-4">
                <Card>
                    <CardHeader>
                        <CardTitle>{__('Sync Information')}</CardTitle>
                    </CardHeader>
                    <CardContent>
                        <DetailList details={details} columns={3} />
                    </CardContent>
                </Card>
                <Card className="min-w-0">
                    <CardHeader>
                        <CardTitle>{__('Sync Logs')}</CardTitle>
                    </CardHeader>
                    <CardContent className="min-w-0">
                        <DataTable table={table} />
                    </CardContent>
                </Card>
            </div>
        </>
    );
}
