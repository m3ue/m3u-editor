import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

export default function Index({ table }: PageProps<'aliases/Index'>) {
    return (
        <>
            <Head title={__('Playlist Aliases')} />
            <PageHeader title={__('Playlist Aliases')} actions={<HeaderActions actions={table.header_actions} />} />
            <div className="grid gap-4 p-4">
                <p className="text-sm text-muted-foreground">
                    {__(
                        'Create an alias of an existing playlist or custom playlist to use a different Xtream API credentials, while still using the same underlying Channel, VOD and Series configurations of the linked playlist.',
                    )}
                </p>
                <DataTable table={table} />
            </div>
        </>
    );
}
