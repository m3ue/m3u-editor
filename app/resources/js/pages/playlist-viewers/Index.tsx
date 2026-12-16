import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

export default function Index({ table }: PageProps<'playlist-viewers/Index'>) {
    return (
        <>
            <Head title={__('Playlist Viewers')} />
            <PageHeader
                title={__('Playlist Viewers')}
                actions={<HeaderActions actions={table.header_actions} />}
                description={__(
                    'Playlist viewers are used for in app viewing and M3U TV access. Viewers are created automatically via username used to access playlist or start playback.',
                )}
            />
            <div className="grid gap-4 p-4">
                <DataTable table={table} />
            </div>
        </>
    );
}
