import { Head } from '@inertiajs/react';

import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** Watch History (`StreamWatchSessionResource`). */
export default function Index({ table }: PageProps<'watch-history/Index'>) {
    return (
        <>
            <Head title={__('Watch History')} />
            <PageHeader title={__('Watch History')} />
            <div className="grid gap-4 p-4">
                <p className="text-sm text-muted-foreground">{__('Streams played through the proxy appear here once they start.')}</p>
                <DataTable table={table} />
            </div>
        </>
    );
}
