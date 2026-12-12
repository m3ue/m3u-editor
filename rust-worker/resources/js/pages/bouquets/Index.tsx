import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** The bouquets: reusable group selections the playlist aliases allow or block. */
export default function Index({ table }: PageProps<'bouquets/Index'>) {
    return (
        <>
            <Head title={__('Bouquets')} />
            <PageHeader title={__('Bouquets')} actions={<HeaderActions actions={table.header_actions} />} />
            <div className="grid gap-4 p-4">
                <p className="text-sm text-muted-foreground">
                    {__(
                        "Create reusable selections of a playlist's groups, then assign them to playlist aliases. An alias delivers the union of its assigned bouquets and its own manual group selections.",
                    )}
                </p>
                <DataTable table={table} />
            </div>
        </>
    );
}
