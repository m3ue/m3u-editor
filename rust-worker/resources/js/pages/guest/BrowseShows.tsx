import { Head } from '@inertiajs/react';

import { __ } from '@/lib/i18n';
import { BrowseShows as BrowseShowsBody } from '@/pages/browse-shows/Index';
import { type PageProps } from '@/wayfinder/pages';

/** Browse Shows (`GuestBrowseShows`): the main UI's search over the playlist's own DVR setting. */
export default function BrowseShows({ browse }: PageProps<'guest/BrowseShows'>) {
    return (
        <>
            <Head title={__('Browse Shows')} />
            <BrowseShowsBody state={browse} />
        </>
    );
}
