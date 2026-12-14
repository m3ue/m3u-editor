import { usePage } from '@inertiajs/react';
import { Copy, RefreshCw } from 'lucide-react';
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
 * The server's WAN address in the header (the panel's `external-ip-display`), while General's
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
        <div className="hidden items-center rounded-md border bg-muted/40 md:flex">
            <Tooltip>
                <TooltipTrigger asChild>
                    <button
                        type="button"
                        onClick={copy}
                        className="privacy-sensitive flex h-7 items-center gap-1.5 rounded-l-md px-2 font-mono text-xs text-muted-foreground transition-colors hover:text-foreground"
                    >
                        {ip}
                        <Copy className="size-3" />
                    </button>
                </TooltipTrigger>
                <TooltipContent>{__('WAN IP, Click to copy')}</TooltipContent>
            </Tooltip>
            <Tooltip>
                <TooltipTrigger asChild>
                    <Button
                        variant="ghost"
                        size="icon"
                        className="size-7 rounded-l-none"
                        onClick={lookUpAgain}
                        disabled={refreshing}
                        aria-label={__('Refresh')}
                    >
                        <RefreshCw className={cn('size-3', refreshing && 'animate-spin')} />
                    </Button>
                </TooltipTrigger>
                <TooltipContent>{__('Refresh')}</TooltipContent>
            </Tooltip>
        </div>
    );
}
