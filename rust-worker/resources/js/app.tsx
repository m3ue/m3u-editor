import '../css/app.css';
import { createInertiaApp } from '@inertiajs/react';

import { Toaster } from '@/components/ui/sonner';
import { TooltipProvider } from '@/components/ui/tooltip';
import AppLayout from '@/layouts/app-layout';
import GuestLayout from '@/layouts/guest-layout';
import { loadTranslations } from '@/lib/i18n';

// The root view names the locale and asset version, so the strings load before the first render
const root = document.documentElement;
await loadTranslations(root.dataset.locale ?? 'en', root.dataset.version ?? '');

void createInertiaApp({
    serverHead: true,
    title: (title) => (title ? `${title} - M3U Editor` : 'M3U Editor'),
    progress: { color: '#6366f1' },
    // Every page but the guest ones (sign-in, errors) sits in the app shell; the playlist
    // viewer's pages sit in their own
    layout: (name: string) => {
        if (name.startsWith('guest/')) {
            return GuestLayout;
        }
        return name.startsWith('auth/') || name === 'Error' ? undefined : AppLayout;
    },
    withApp: (app) => (
        <TooltipProvider>
            {app}
            <Toaster richColors closeButton />
        </TooltipProvider>
    ),
});
