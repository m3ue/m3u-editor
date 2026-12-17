import { Head } from '@inertiajs/react';

import { DataTable } from '@/components/resource/data-table';
import { StatCards } from '@/components/resource/stats';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** DVR Recordings (`DvrRecordingResource`): the recordings, with stat cards, refreshed while one records. */
export default function Index({ stats, table }: PageProps<'dvr-recordings/Index'>) {
    return (
        <>
            <Head title={__('Recordings')} />
            <PageHeader title={__('Recordings')} />
            <div className="grid gap-4 p-4">
                <StatCards stats={stats} />
                <DataTable table={table} pollAlso={['stats']} />
            </div>
        </>
    );
}
