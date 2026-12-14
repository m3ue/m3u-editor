import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

export default function Index({ table }: PageProps<'aiostreams-profiles/Index'>) {
    return (
        <>
            <Head title={__('AIOStreams Profiles')} />
            <PageHeader title={__('AIOStreams Profiles')} actions={<HeaderActions actions={table.header_actions} />} />
            <div className="grid gap-4 p-4">
                <p className="text-sm text-muted-foreground">
                    {__(
                        'Rules the AIOStreams matcher ranks and filters streams by. Pick a profile on an AIOStreams media server, or per title when rescanning.',
                    )}
                </p>
                <DataTable table={table} />
            </div>
        </>
    );
}
