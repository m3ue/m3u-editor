import { Head } from '@inertiajs/react';

import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** Registered Devices (`TvDeviceResource`). */
export default function Registered({ table }: PageProps<'devices/Registered'>) {
    return (
        <>
            <Head title={__('Registered Devices')} />
            <PageHeader title={__('Registered Devices')} />
            <div className="grid gap-4 p-4">
                <DataTable table={table} />
            </div>
        </>
    );
}
