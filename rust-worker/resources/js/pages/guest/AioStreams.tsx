import { Head, usePage } from '@inertiajs/react';

import { __ } from '@/lib/i18n';
import { CatalogBrowser } from '@/pages/media-server-integrations/Browse';
import { type GuestShell, type PageProps } from '@/wayfinder/pages';

/** AIOStreams (`GuestAioStreams`): the playlist's AIOStreams catalogs, to browse only. */
export default function AioStreams({ catalogs, max_items, max_series_with_latest_season }: PageProps<'guest/AioStreams'>) {
    const { shell } = usePage<{ shell: GuestShell }>().props;
    return (
        <>
            <Head title={__('AIOStreams')} />
            <CatalogBrowser
                base={`/playlist/v/${shell.uuid}/aiostreams`}
                canAdd={false}
                catalogs={catalogs}
                profiles={[]}
                max_items={max_items}
                max_series_with_latest_season={max_series_with_latest_season}
            />
        </>
    );
}
