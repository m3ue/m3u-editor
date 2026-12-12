import { Head } from '@inertiajs/react';

import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** DVR Recordings (`DvrRecordingResource`): the recordings, refreshed while one records. */
export default function Index({ table }: PageProps<'dvr-recordings/Index'>) {
    return (
        <>
            <Head title={__('DVR Recordings')} />
            <PageHeader title={__('DVR Recordings')} />
            <div className="grid gap-4 p-4">
                <DataTable table={table} />
            </div>
        </>
    );
}
