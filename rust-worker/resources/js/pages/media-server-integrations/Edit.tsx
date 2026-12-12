import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { ResourceForm } from '@/components/resource/resource-form';
import { Card, CardContent } from '@/components/ui/card';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** A media server's form page, with its movies or series below (its relation managers' tabs). */
export default function Edit({ title, actions, form, table }: PageProps<'media-server-integrations/Edit'>) {
    return (
        <>
            <Head title={`${__('Edit')} ${title}`} />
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
