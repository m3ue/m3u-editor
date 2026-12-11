import { CircleCheck, Eye } from 'lucide-react';
import { useState } from 'react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { Spinner } from '@/components/ui/spinner';
import { __ } from '@/lib/i18n';
import { type Tone } from '@/wayfinder/pages';

import { tones } from './data-table';

/** What a preview's route answers (`resource::PreviewPanel`). */
type PreviewPanel = {
    heading: string;
    notice: string | null;
    badge: { label: string; tone: Tone } | null;
    summary: string | null;
    lists: { title: string; count: number | null; items: string[]; checked: boolean; more: string | null }[];
};

/**
 * A preview button (`Field::preview`): opens a dialog with what its route answers for the
 * fields it sends (Filament's action modal of a view).
 */
export function PreviewButton({
    label,
    tooltip,
    url,
    sends,
    context,
}: {
    label: string;
    tooltip: string | null;
    url: string;
    sends: string[];
    context: Record<string, unknown>;
}) {
    const [open, setOpen] = useState(false);
    const [panel, setPanel] = useState<PreviewPanel | null>(null);

    const show = async () => {
        setPanel(null);
        setOpen(true);
        const query = new URLSearchParams();
        for (const name of sends) {
            const value = context[name];
            if (value !== null && value !== undefined) {
                query.set(name, String(value));
            }
        }
        const response = await fetch(`${url}?${query}`, {
            headers: { Accept: 'application/json' },
            credentials: 'same-origin',
        });
        setPanel((await response.json()) as PreviewPanel);
    };

    return (
        <>
            <Button type="button" title={tooltip ? __(tooltip) : undefined} onClick={show}>
                <Eye />
                {__(label)}
            </Button>
            <Dialog open={open} onOpenChange={setOpen}>
                <DialogContent className="max-h-[85vh] overflow-y-auto sm:max-w-2xl">
                    <DialogHeader>
                        <DialogTitle>{panel?.heading ?? __(label)}</DialogTitle>
                    </DialogHeader>
                    {!panel ? (
                        <div className="flex justify-center py-6">
                            <Spinner className="size-5" />
                        </div>
                    ) : (
                        <div className="space-y-4 text-sm">
                            {(panel.badge || panel.summary) && (
                                <div className="flex flex-wrap items-center gap-2">
                                    {panel.badge && (
                                        <Badge variant="secondary" className={tones[panel.badge.tone]}>
                                            {panel.badge.label}
                                        </Badge>
                                    )}
                                    {panel.summary && <span className="text-muted-foreground">{panel.summary}</span>}
                                </div>
                            )}
                            {panel.notice && (
                                <div className="rounded-md border bg-muted/50 px-3 py-2 text-muted-foreground">
                                    {panel.notice}
                                </div>
                            )}
                            {panel.lists.map((list) => (
                                <div key={list.title}>
                                    <h4 className="mb-2 font-semibold">
                                        {list.title}
                                        {list.count !== null && (
                                            <span className="ml-1 text-xs font-normal text-muted-foreground">
                                                ({list.count})
                                            </span>
                                        )}
                                    </h4>
                                    <ul
                                        className={
                                            list.checked
                                                ? 'max-h-64 space-y-1 overflow-y-auto rounded-md border bg-muted/50 p-2'
                                                : 'max-h-40 space-y-1 overflow-y-auto rounded-md border p-2 text-muted-foreground'
                                        }
                                    >
                                        {list.items.map((item, index) => (
                                            <li key={index} className="flex items-center gap-2 truncate">
                                                {list.checked && (
                                                    <CircleCheck className="size-4 shrink-0 text-emerald-600" />
                                                )}
                                                <span className="truncate">{item}</span>
                                            </li>
                                        ))}
                                    </ul>
                                    {list.more && <p className="mt-1 text-xs text-muted-foreground">{list.more}</p>}
                                </div>
                            ))}
                        </div>
                    )}
                    <DialogFooter>
                        <Button type="button" variant="outline" onClick={() => setOpen(false)}>
                            {__('Close')}
                        </Button>
                    </DialogFooter>
                </DialogContent>
            </Dialog>
        </>
    );
}
