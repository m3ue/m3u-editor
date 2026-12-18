import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

export default function Index({ table }: PageProps<'playlist-auths/Index'>) {
    return (
        <>
            <Head title={__('Playlist Auths')} />
            <PageHeader
                title={__('Playlist Auths')}
                actions={<HeaderActions actions={table.header_actions} />}
                description={__(
                    'Create credentials and assign them to your Playlist for simple authentication. They can also be used to access the Xtream API for the assigned Playlists.',
                )}
            />
            <div className="grid gap-4 p-4">
                <DataTable table={table} />
            </div>
        </>
    );
}
