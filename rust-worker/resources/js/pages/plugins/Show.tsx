import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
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
            <div className="grid gap-4 p-4">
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
                <Card className="min-w-0">
                    <CardHeader>
                        <CardTitle>{__('Runs')}</CardTitle>
                    </CardHeader>
                    <CardContent className="min-w-0">
                        <DataTable table={table} />
                    </CardContent>
                </Card>
            </div>
        </>
    );
}
