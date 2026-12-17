import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** The live channels, one tab per playlist. */
export default function Index({ subheading, table }: PageProps<'channels/Index'>) {
    return (
        <>
            <Head title={__('Channels')} />
            <PageHeader title={__('Channels')} actions={<HeaderActions actions={table.header_actions} />} description={subheading} />
            <div className="grid gap-4 p-4">
                <DataTable table={table} />
            </div>
        </>
    );
}
