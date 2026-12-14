import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** Home Screens (`TvHomeScreenResource`). */
export default function HomeScreens({ table }: PageProps<'devices/HomeScreens'>) {
    return (
        <>
            <Head title={__('Home Screens')} />
            <PageHeader title={__('Home Screens')} actions={<HeaderActions actions={table.header_actions} />} />
            <div className="grid gap-4 p-4">
                <p className="text-sm text-muted-foreground">
                    {__(
                        "Lay out M3U TV's nav and Home for a playlist: the order of the sections, which show, and extra rows like a seasonal category or a sports league. Every login to the playlist gets it, Playlist Auths included. Playlists without one keep the app's own layout.",
                    )}
                </p>
                <DataTable table={table} />
            </div>
        </>
    );
}
