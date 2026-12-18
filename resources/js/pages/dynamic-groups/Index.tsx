import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** The VOD or Series Dynamic Groups, one tab per playlist. */
export default function Index({ title, subheading, table }: PageProps<'dynamic-groups/Index'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} actions={<HeaderActions actions={table.header_actions} />} description={subheading} />
            <div className="grid gap-4 p-4">
                <DataTable table={table} />
            </div>
        </>
    );
}
