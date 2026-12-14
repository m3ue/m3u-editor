import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { RecordTabs } from '@/components/resource/record-tabs';
import { DataTable } from '@/components/resource/data-table';
import { DetailList } from '@/components/resource/details';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** A scrubber run's page (`ViewChannelScrubberLog`): its summary and the dead channels it found. */
export default function Log({ title, breadcrumbs, actions, details, table }: PageProps<'channel-scrubbers/Log'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} breadcrumbs={breadcrumbs} actions={<HeaderActions actions={actions} />} />
            <RecordTabs
                tabs={[
                    { value: 'dead', label: 'Dead Channels', count: table.pagination.total, content: <DataTable table={table} headerActions /> },
                    {
                        value: 'summary',
                        label: 'Run Summary',
                        content: (
                            <Card>
                                <CardHeader>
                                    <CardTitle>{__('Run Summary')}</CardTitle>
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
