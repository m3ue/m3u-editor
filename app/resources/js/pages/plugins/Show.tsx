import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { RecordTabs } from '@/components/resource/record-tabs';
import { DataTable } from '@/components/resource/data-table';
import { DetailList } from '@/components/resource/details';
import { ResourceForm } from '@/components/resource/resource-form';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** A plugin's page (`EditPlugin`): its details, settings and runs. */
export default function Show({ title, description, actions, details, settings, table }: PageProps<'plugins/Show'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} />} />
            <RecordTabs
                tabs={[
                    {
                        value: 'details',
                        label: 'Details',
                        content: (
                            <>
                                <Card>
                                    <CardHeader>
                                        <CardTitle>{__('Plugin Details')}</CardTitle>
                                        {description && <CardDescription>{description}</CardDescription>}
                                    </CardHeader>
                                    <CardContent>
                                        <DetailList details={details} />
                                    </CardContent>
                                </Card>
                                {settings && (
                                    <Card>
                                        <CardHeader>
                                            <CardTitle>{__('Settings')}</CardTitle>
                                        </CardHeader>
                                        <CardContent>
                                            <ResourceForm form={settings} />
                                        </CardContent>
                                    </Card>
                                )}
                            </>
                        ),
                    },
                    { value: 'runs', label: 'Runs', count: table.pagination.total, content: <DataTable table={table} headerActions /> },
                ]}
            />
        </>
    );
}
