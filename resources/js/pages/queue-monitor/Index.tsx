import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { StatCards } from '@/components/resource/stats';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

export default function Index({ stats, table }: PageProps<'queue-monitor/Index'>) {
    return (
        <>
            <Head title={__('Job Monitor')} />
            <PageHeader title={__('Job Monitor')} actions={<HeaderActions actions={table.header_actions} />} />
            <div className="grid gap-4 p-4">
                <StatCards stats={stats} />
                <DataTable table={table} />
            </div>
        </>
    );
}
