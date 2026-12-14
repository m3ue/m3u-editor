import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { RecordTabs } from '@/components/resource/record-tabs';
import { DataTable } from '@/components/resource/data-table';
import { DetailList } from '@/components/resource/details';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** A sync log's page: its summary and the channels, groups, categories and series it added and removed. */
export default function SyncStatus({ title, breadcrumbs, actions, details, table }: PageProps<'playlists/SyncStatus'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} breadcrumbs={breadcrumbs} actions={<HeaderActions actions={actions} />} />
            <RecordTabs
                tabs={[
                    { value: 'logs', label: 'Changes', count: table.pagination.total, content: <DataTable table={table} headerActions /> },
                    {
                        value: 'details',
                        label: 'Sync Information',
                        content: (
                            <Card>
                                <CardHeader>
                                    <CardTitle>{__('Sync Information')}</CardTitle>
                                </CardHeader>
                                <CardContent>
                                    <DetailList details={details} columns={3} />
                                </CardContent>
                            </Card>
                        ),
                    },
                ]}
            />
        </>
    );
}
