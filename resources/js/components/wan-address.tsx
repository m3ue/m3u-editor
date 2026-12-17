import { usePage } from '@inertiajs/react';
import { Globe, RefreshCw } from 'lucide-react';
import { useEffect, useState } from 'react';
import { toast } from 'sonner';

import { refresh, show } from '@/actions/app/http/handlers/ui/account/external_ip';
import { Button } from '@/components/ui/button';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { copyText } from '@/lib/clipboard';
import { fetchJson } from '@/lib/http';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';

let cached: string | undefined;

/**
 * The server's WAN address, recessed above the sidebar's user menu (the panel's `external-ip-display`), while General's
 * "Output WAN address in menu" is on: click to copy, or look it up again. It's fetched once after
 * the first page loads, so no page waits on the lookup.
 */
export function WanAddress() {
    const { wan_address } = usePage().props;
    const [ip, setIp] = useState(cached);
    const [refreshing, setRefreshing] = useState(false);

    useEffect(() => {
        if (!wan_address || cached) return;
        let active = true;
        fetchJson(show.url())
            .then((response) => (response.ok ? response.json() : null))
            .then((body: { ip: string } | null) => {
                if (body && active) setIp((cached = body.ip));
            })
            .catch(() => {});
        return () => {
            active = false;
        };
    }, [wan_address]);

    if (!wan_address || !ip) return null;

    const copy = async () => {
        if (await copyText(ip)) toast.success(__('IP address copied to clipboard'));
    };

    const lookUpAgain = async () => {
        setRefreshing(true);
        try {
            const response = await fetchJson(refresh.url(), { method: 'POST' });
            if (response.ok) setIp((cached = ((await response.json()) as { ip: string }).ip));
        } finally {
            setRefreshing(false);
        }
    };

    return (
        <div className="flex items-center gap-1 rounded-lg border border-sidebar-border bg-sidebar-accent/40 p-1 shadow-[inset_0_1px_2px_rgb(0_0_0/0.12)] group-data-[collapsible=icon]:border-0 group-data-[collapsible=icon]:bg-transparent group-data-[collapsible=icon]:p-0 group-data-[collapsible=icon]:shadow-none dark:shadow-[inset_0_1px_3px_rgb(0_0_0/0.45)]">
            <Tooltip>
                <TooltipTrigger asChild>
                    <button
                        type="button"
                        onClick={copy}
                        aria-label={__('WAN IP, Click to copy')}
                        className="flex h-8 min-w-0 flex-1 items-center gap-2 rounded-md px-1.5 text-left transition-colors hover:bg-sidebar-accent group-data-[collapsible=icon]:size-8 group-data-[collapsible=icon]:flex-none group-data-[collapsible=icon]:justify-center group-data-[collapsible=icon]:px-0"
                    >
                        <Globe className="size-4 shrink-0 text-muted-foreground" />
                        <span className="flex min-w-0 flex-col leading-tight group-data-[collapsible=icon]:hidden">
                            <span className="text-[10px] font-medium tracking-wider text-muted-foreground uppercase">{__('WAN')}</span>
                            <span className="privacy-sensitive truncate font-mono text-xs text-sidebar-foreground">{ip}</span>
                        </span>
                    </button>
                </TooltipTrigger>
                <TooltipContent side="right">{__('WAN IP, Click to copy')}</TooltipContent>
            </Tooltip>
            <Tooltip>
                <TooltipTrigger asChild>
                    <Button
                        variant="ghost"
                        size="icon"
                        className="size-7 shrink-0 text-muted-foreground group-data-[collapsible=icon]:hidden"
                        onClick={lookUpAgain}
                        disabled={refreshing}
                        aria-label={__('Refresh')}
                    >
                        <RefreshCw className={cn('size-3.5', refreshing && 'animate-spin')} />
                    </Button>
                </TooltipTrigger>
                <TooltipContent side="right">{__('Refresh')}</TooltipContent>
            </Tooltip>
        </div>
    );
}
