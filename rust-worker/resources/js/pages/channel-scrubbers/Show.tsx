import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { RecordTabs } from '@/components/resource/record-tabs';
import { DataTable } from '@/components/resource/data-table';
import { DetailList } from '@/components/resource/details';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** A channel scrubber's page (`ViewChannelScrubber`): its details, collapsed, then its run logs. */
export default function Show({ title, actions, details, table }: PageProps<'channel-scrubbers/Show'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} />} />
            <RecordTabs
                tabs={[
                    { value: 'logs', label: 'Run Logs', count: table.pagination.total, content: <DataTable table={table} headerActions /> },
                    {
                        value: 'details',
                        label: 'Details',
                        content: (
                            <Card>
                                <CardHeader>
                                    <CardTitle>{__('Scrubber Details')}</CardTitle>
                                </CardHeader>
                                <CardContent>
                                    <DetailList details={details} />
                                </CardContent>
                            </Card>
                        ),
                    },
                ]}
            />
        </>
    );
}
