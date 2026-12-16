import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { StatCards } from '@/components/resource/stats';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

export default function Index({ stats, table }: PageProps<'cached-downloads/Index'>) {
    return (
        <>
            <Head title={__('Cached Downloads')} />
            <PageHeader
                title={__('Cached Downloads')}
                actions={<HeaderActions actions={table.header_actions} />}
                description={__('Download progress for cached VOD movies and series episodes.')}
            />
            <div className="grid gap-4 p-4">
                <StatCards stats={stats} />
                <DataTable table={table} />
            </div>
        </>
    );
}
