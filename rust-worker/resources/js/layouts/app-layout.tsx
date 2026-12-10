import { usePage } from '@inertiajs/react';
import { type ReactNode, useEffect } from 'react';
import { toast } from 'sonner';

import { AppSidebar } from '@/components/app-sidebar';
import { Separator } from '@/components/ui/separator';
import { SidebarInset, SidebarProvider, SidebarTrigger } from '@/components/ui/sidebar';

/** The app shell: the sidebar, a header with the page's title and actions, and its content. */
export default function AppLayout({ children }: { children: ReactNode }) {
    const { flash } = usePage();

    useEffect(() => {
        if (flash.toast) {
            toast[flash.toast.type](flash.toast.message);
        }
    }, [flash]);

    return (
        <SidebarProvider>
            <AppSidebar />
            <SidebarInset>{children}</SidebarInset>
        </SidebarProvider>
    );
}

/** A page's header: its title, and actions on the right. */
export function PageHeader({ title, actions }: { title: string; actions?: ReactNode }) {
    return (
        <header className="sticky top-0 z-10 flex h-14 shrink-0 items-center gap-2 border-b bg-background/80 px-4 backdrop-blur">
            <SidebarTrigger className="-ml-1" />
            <Separator orientation="vertical" className="mr-2 data-[orientation=vertical]:h-4" />
            <h1 className="truncate text-base font-semibold">{title}</h1>
            <div className="ml-auto flex items-center gap-2">{actions}</div>
        </header>
    );
}
