import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

export default function Index({ table }: PageProps<'epg-maps/Index'>) {
    return (
        <>
            <Head title={__('EPG Maps')} />
            <PageHeader
                title={__('EPG Maps')}
                actions={<HeaderActions actions={table.header_actions} />}
                description={__('View the EPG channel mapping jobs and progress here.')}
            />
            <div className="grid gap-4 p-4">
                <DataTable table={table} />
            </div>
        </>
    );
}
