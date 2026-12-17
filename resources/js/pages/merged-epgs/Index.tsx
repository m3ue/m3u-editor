import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

export default function Index({ table }: PageProps<'merged-epgs/Index'>) {
    return (
        <>
            <Head title={__('Merged EPGs')} />
            <PageHeader
                title={__('Merged EPGs')}
                actions={<HeaderActions actions={table.header_actions} />}
                description={__('Combine multiple EPGs into one unified source for external players or EPG mapping.')}
            />
            <div className="grid gap-4 p-4">
                <DataTable table={table} />
            </div>
        </>
    );
}
