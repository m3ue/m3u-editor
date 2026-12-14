import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

export default function Index({ table }: PageProps<'custom-playlists/Index'>) {
    return (
        <>
            <Head title={__('Custom Playlists')} />
            <PageHeader title={__('Custom Playlists')} actions={<HeaderActions actions={table.header_actions} />} />
            <div className="grid gap-4 p-4">
                <p className="text-sm text-muted-foreground">
                    {__(
                        'Create playlists composed of channels from your other playlists. Head to channels to bulk add channels to your custom playlist.',
                    )}
                </p>
                <DataTable table={table} />
            </div>
        </>
    );
}
