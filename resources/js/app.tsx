import '../css/app.css';
import { createInertiaApp } from '@inertiajs/react';
import { echo } from '@inertiajs/react/echo';
import { configureEcho } from '@laravel/echo-react';

import { Toaster } from '@/components/ui/sonner';
import { TooltipProvider } from '@/components/ui/tooltip';
import AppLayout from '@/layouts/app-layout';
import { loadTranslations } from '@/lib/i18n';
import { installImageFallback } from '@/lib/image-fallback';
import { installSpotlight } from '@/lib/spotlight';

// The root view names the locale and asset version, so the strings load before the first render
const root = document.documentElement;
await loadTranslations(root.dataset.locale ?? 'en', root.dataset.version ?? '');

// Reverb, behind the app's own host at `/app` (the container's Caddy proxies it), or, in local
// development, on its own port, `VITE_REVERB_PORT` from the .env (Docker builds have none). The
// key is the public application key (`crate::app::REVERB_APP_KEY`); the secret never leaves the
// server.
const secure = window.location.protocol === 'https:';
const port = Number(import.meta.env.VITE_REVERB_PORT) || Number(window.location.port) || (secure ? 443 : 80);
configureEcho({
    broadcaster: 'reverb',
    key: '5e2a227aacd3bc04713e595428195896617947b8f5ec11db31029abd13b13538',
    wsHost: window.location.hostname,
    wsPort: port,
    wssPort: port,
    forceTLS: secure,
    enabledTransports: ['ws', 'wss'],
    namespace: false,
    // Private channels authorize at `/broadcasting/auth`, which checks CSRF like any POST. The
    // pages render no `csrf-token` meta tag for Echo's default, so send the `XSRF-TOKEN` cookie
    // as Inertia's requests do, read at each request since signing in replaces it.
    authorizer: (channel: { name: string }) => ({
        authorize: (socketId: string, callback: (error: Error | null, data: { auth: string } | null) => void) => {
            const token = document.cookie.match(/(?:^|;\s*)XSRF-TOKEN=([^;]+)/)?.[1];
            fetch('/broadcasting/auth', {
                method: 'POST',
                headers: {
                    Accept: 'application/json',
                    'Content-Type': 'application/json',
                    'X-Socket-ID': socketId,
                    ...(token ? { 'X-XSRF-TOKEN': decodeURIComponent(token) } : {}),
                },
                body: JSON.stringify({ socket_id: socketId, channel_name: channel.name }),
            })
                .then((response) => (response.ok ? response.json() : Promise.reject(new Error(`Channel auth failed: ${response.status}`))))
                .then((data) => callback(null, data))
                .catch((error) => callback(error, null));
        },
    }),
});

installSpotlight();
installImageFallback();

void createInertiaApp({
    // Live props refresh when their broadcast arrives
    live: echo(),
    serverHead: true,
    title: (title) => (title ? `${title} - M3U Editor` : 'M3U Editor'),
    progress: { color: '#6366f1' },
    // Every page but the guest ones (sign-in, errors) sits in the app shell
    layout: (name: string) => (name.startsWith('auth/') || name.startsWith('player/') || name === 'Error' ? undefined : AppLayout),
    withApp: (app) => (
        <TooltipProvider>
            {app}
            <Toaster richColors closeButton />
        </TooltipProvider>
    ),
});
