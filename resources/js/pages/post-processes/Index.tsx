import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** Post Processing (`PostProcessResource`). */
export default function Index({ table }: PageProps<'post-processes/Index'>) {
    return (
        <>
            <Head title={__('Post Processing')} />
            <PageHeader
                title={__('Post Processing')}
                actions={<HeaderActions actions={table.header_actions} />}
                description={__('Call webhooks, or run local scripts, after source sync completion.')}
            />
            <div className="grid gap-4 p-4">
                <DataTable table={table} />
            </div>
        </>
    );
}
