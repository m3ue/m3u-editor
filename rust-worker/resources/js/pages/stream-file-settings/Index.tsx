import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

export default function Index({ table }: PageProps<'stream-file-settings/Index'>) {
    return (
        <>
            <Head title={__('Stream File Settings')} />
            <PageHeader title={__('Stream File Settings')} actions={<HeaderActions actions={table.header_actions} />} />
            <div className="grid gap-4 p-4">
                <p className="text-sm text-muted-foreground">
                    {__(
                        'Stream file settings define how .strm files are generated and organized. They can be assigned globally in Settings, to Groups/Categories, or directly to individual Series/VOD channels. Priority: Direct > Group/Category > Global.',
                    )}
                </p>
                <DataTable table={table} />
            </div>
        </>
    );
}
