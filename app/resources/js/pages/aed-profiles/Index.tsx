import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

export default function Index({ table }: PageProps<'aed-profiles/Index'>) {
    return (
        <>
            <Head title={__('AED Profiles')} />
            <PageHeader title={__('AED Profiles')} actions={<HeaderActions actions={table.header_actions} />} />
            <div className="grid gap-4 p-4">
                <p className="text-sm text-muted-foreground">
                    {__('Advanced EPG Dummies (AED) - extract live event info from stream titles to generate smart EPG programmes.')}
                </p>
                <DataTable table={table} />
            </div>
        </>
    );
}
