import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { StatCards } from '@/components/resource/stats';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

export default function Index({ stats, table }: PageProps<'assets/Index'>) {
    return (
        <>
            <Head title={__('Assets')} />
            <PageHeader
                title={__('Assets')}
                actions={<HeaderActions actions={table.header_actions} />}
                description={__('Manage cached logos and uploaded media assets. Placeholder images can be updated in Settings > Assets.')}
            />
            <div className="grid gap-4 p-4">
                <StatCards stats={stats} />
                <DataTable table={table} />
            </div>
        </>
    );
}
