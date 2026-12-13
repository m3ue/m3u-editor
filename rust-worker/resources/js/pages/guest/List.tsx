import { Head } from '@inertiajs/react';

import { DataTable } from '@/components/resource/data-table';
import { type PageProps } from '@/wayfinder/pages';

/** The playlist's VOD or Series (`ListVod`, `ListSeries`), each row opening its view page. */
export default function List({ title, table }: PageProps<'guest/List'>) {
    return (
        <>
            <Head title={title} />
            <DataTable table={table} />
        </>
    );
}
