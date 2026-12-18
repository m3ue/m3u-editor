import { Head } from '@inertiajs/react';
import { useEffect, useMemo } from 'react';

import { newClientId, notifyStreamStop } from '@/components/player/store';
import { VideoPlayer } from '@/components/player/video-player';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/**
 * The player in a tab of its own (the panel's `player.popout`): the stream fills the window
 * under its title, carrying on the floating player's client id, and the proxy hears when the
 * tab closes.
 */
export default function Popout({ item, client_id }: PageProps<'player/Popout'>) {
    const clientId = useMemo(() => client_id ?? newClientId(), [client_id]);

    useEffect(() => {
        const leave = () => notifyStreamStop(item, clientId);
        window.addEventListener('pagehide', leave);
        return () => window.removeEventListener('pagehide', leave);
    }, [item, clientId]);

    return (
        <>
            <Head title={item.display_title || __('Player')} />
            <div className="flex h-svh flex-col bg-black">
                <div className="flex h-11 shrink-0 items-center gap-2 border-b border-white/10 bg-neutral-950 px-3 text-white">
                    {item.logo && (
                        <img
                            src={item.logo}
                            alt=""
                            className="size-6 rounded object-contain"
                            onError={(event) => (event.currentTarget.style.display = 'none')}
                        />
                    )}
                    <span className="truncate text-sm font-medium">{item.display_title || item.title}</span>
                </div>
                <VideoPlayer item={item} clientId={clientId} className="min-h-0 flex-1" />
            </div>
        </>
    );
}
