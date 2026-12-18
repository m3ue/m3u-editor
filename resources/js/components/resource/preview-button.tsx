import { ChevronDown, CircleCheck, Eye } from 'lucide-react';
import { useState } from 'react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { Spinner } from '@/components/ui/spinner';
import { fetchJson } from '@/lib/http';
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
    cards: { title: string; badge: { label: string; tone: Tone } | null; subtitle: string | null; details: string | null }[];
};

/** The sent fields as a query string. */
function queryOf(sends: string[], context: Record<string, unknown>): URLSearchParams {
    const query = new URLSearchParams();
    for (const name of sends) {
        const value = context[name];
        if (value !== null && value !== undefined) {
            query.set(name, String(value));
        }
    }
    return query;
}

/**
 * A preview button (`Field::preview`): opens a dialog with what its route answers for the
 * fields it sends (Filament's action modal of a view).
 */
export function PreviewButton({
    label,
    tooltip,
    url,
    sends,
    post = false,
    context,
}: {
    label: string;
    tooltip: string | null;
    url: string;
    sends: string[];
    /** Sends the fields as a JSON POST, lists intact. */
    post?: boolean;
    context: Record<string, unknown>;
}) {
    const [open, setOpen] = useState(false);
    const [panel, setPanel] = useState<PreviewPanel | null>(null);

    const show = async () => {
        setPanel(null);
        setOpen(true);
        const response = post
            ? await fetchJson(url, {
                  method: 'POST',
                  body: JSON.stringify(Object.fromEntries(sends.map((name) => [name, context[name] ?? null]))),
              })
            : await fetch(`${url}?${queryOf(sends, context)}`, {
                  headers: { Accept: 'application/json' },
                  credentials: 'same-origin',
              });
        if (!response.ok) {
            const body = (await response.json().catch(() => ({}))) as { message?: string };
            setPanel({ heading: __(label), notice: body.message ?? __('Something went wrong.'), badge: null, summary: null, lists: [], cards: [] });
            return;
        }
        setPanel((await response.json()) as PreviewPanel);
    };

    return (
        <>
            <Button type="button" title={tooltip ? __(tooltip) : undefined} onClick={show}>
                <Eye />
                {__(label)}
            </Button>
            <Dialog open={open} onOpenChange={setOpen}>
                <DialogContent scrollBody className="max-h-[85vh] sm:max-w-2xl">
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
                            {panel.notice && <div className="rounded-md border bg-muted/50 px-3 py-2 text-muted-foreground">{panel.notice}</div>}
                            {panel.lists.map((list) => (
                                <div key={list.title}>
                                    <h4 className="mb-2 font-semibold">
                                        {list.title}
                                        {list.count !== null && (
                                            <span className="ml-1 text-xs font-normal text-muted-foreground">({list.count})</span>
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
                                                {list.checked && <CircleCheck className="size-4 shrink-0 text-emerald-600" />}
                                                <span className="truncate">{item}</span>
                                            </li>
                                        ))}
                                    </ul>
                                    {list.more && <p className="mt-1 text-xs text-muted-foreground">{list.more}</p>}
                                </div>
                            ))}
                            {panel.cards.length > 0 && (
                                <ol className="grid gap-2">
                                    {panel.cards.map((card, index) => (
                                        <li key={index} className="rounded-lg border">
                                            <Collapsible>
                                                <div className="flex items-start gap-2 p-3">
                                                    <div className="grid min-w-0 flex-1 gap-1">
                                                        <div className="flex flex-wrap items-center gap-2">
                                                            {card.badge && (
                                                                <Badge variant="secondary" className={tones[card.badge.tone]}>
                                                                    {card.badge.label}
                                                                </Badge>
                                                            )}
                                                            <span className="truncate font-medium">{card.title}</span>
                                                        </div>
                                                        {card.subtitle && <span className="text-xs text-muted-foreground">{card.subtitle}</span>}
                                                    </div>
                                                    {card.details && (
                                                        <CollapsibleTrigger asChild>
                                                            <Button
                                                                type="button"
                                                                variant="ghost"
                                                                size="icon-sm"
                                                                aria-label={__('Details')}
                                                                className="group"
                                                            >
                                                                <ChevronDown className="transition-transform group-data-[state=open]:rotate-180" />
                                                            </Button>
                                                        </CollapsibleTrigger>
                                                    )}
                                                </div>
                                                {card.details && (
                                                    <CollapsibleContent>
                                                        <p className="border-t px-3 py-2 text-xs whitespace-pre-line text-muted-foreground">
                                                            {card.details}
                                                        </p>
                                                    </CollapsibleContent>
                                                )}
                                            </Collapsible>
                                        </li>
                                    ))}
                                </ol>
                            )}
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
