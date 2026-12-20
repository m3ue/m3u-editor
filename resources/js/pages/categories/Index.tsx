import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** The series categories, one tab per playlist. */
export default function Index({ subheading, table, reorder }: PageProps<'categories/Index'>) {
    return (
        <>
            <Head title={__('Categories')} />
            <PageHeader title={__('Categories')} actions={<HeaderActions actions={table.header_actions} />} description={subheading} />
            <div className="grid gap-4 p-4">
                <DataTable table={table} reorder={reorder} />
            </div>
        </>
    );
}
