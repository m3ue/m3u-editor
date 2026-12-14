import { ArrowDown, ArrowUp, ChevronDown, GripVertical, RefreshCw, TriangleAlert } from 'lucide-react';
import { useEffect, useState } from 'react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import { Spinner } from '@/components/ui/spinner';
import { fetchJson } from '@/lib/http';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';

/** A stream as the route answers it (`aiostreams_candidates::CandidateRow`). */
type Candidate = {
    key: string;
    name: string;
    details: string;
    tags: string;
    excluded: string | null;
    selected: boolean;
    outcome: string | null;
};

/**
 * AIOStreams' manual stream picker (`AioStreamsRescanAction`'s "Pick streams" step): the title's
 * current streams, fetched from `url` as it shows, the current pick first and checked. Check the
 * streams to use and drag them into order; the value is the checked keys in order, the first
 * played and the rest its failovers.
 */
export function StreamPicker({ url, onChange }: { url: string; onChange: (keys: string[]) => void }) {
    const [rows, setRows] = useState<Candidate[] | null>(null);
    const [loading, setLoading] = useState(true);
    const [dragging, setDragging] = useState<number | null>(null);
    const [over, setOver] = useState<number | null>(null);
    const [armed, setArmed] = useState<number | null>(null);

    const update = (next: Candidate[]) => {
        setRows(next);
        onChange(next.filter((row) => row.selected).map((row) => row.key));
    };

    const load = async () => {
        setLoading(true);
        try {
            const response = await fetchJson(url);
            update(response.ok ? ((await response.json()) as Candidate[]) : []);
        } finally {
            setLoading(false);
        }
    };

    useEffect(() => {
        void load();
        // Once, as the picker shows
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [url]);

    if (loading) {
        return (
            <div className="flex flex-col items-center gap-2 rounded-lg border border-dashed py-10 text-sm text-muted-foreground">
                <Spinner className="size-5" />
                {__('Fetching streams...')}
            </div>
        );
    }

    if (!rows || rows.length === 0) {
        return (
            <div className="flex flex-col items-center gap-3 rounded-lg border border-dashed py-10 text-sm text-muted-foreground">
                {__('No streams found for this title right now')}
                <Button type="button" variant="outline" size="sm" onClick={() => void load()}>
                    <RefreshCw />
                    {__('Try again')}
                </Button>
            </div>
        );
    }

    const move = (from: number, to: number) => {
        if (from === to || to < 0 || to >= rows.length) {
            return;
        }
        const next = [...rows];
        const [moved] = next.splice(from, 1);
        next.splice(to, 0, moved);
        update(next);
    };
    const endDrag = () => {
        setDragging(null);
        setOver(null);
        setArmed(null);
    };
    // Where each checked stream plays: first, then its failovers
    let position = 0;
    const picked = rows.filter((row) => row.selected).length;

    return (
        <div className="grid gap-2">
            <p className="text-xs text-muted-foreground">
                {__(':picked of :total streams picked', { picked: String(picked), total: String(rows.length) })}
            </p>
            <ol className="grid max-h-[55vh] gap-2 overflow-y-auto pr-1">
                {rows.map((row, index) => {
                    const order = row.selected ? position++ : null;
                    return (
                        <li
                            key={row.key}
                            draggable={armed === index}
                            onDragStart={(event) => {
                                event.dataTransfer.effectAllowed = 'move';
                                event.dataTransfer.setData('text/plain', String(index));
                                setDragging(index);
                            }}
                            onDragOver={(event) => {
                                if (dragging === null) {
                                    return;
                                }
                                event.preventDefault();
                                setOver(index);
                            }}
                            onDrop={(event) => {
                                event.preventDefault();
                                if (dragging !== null) {
                                    move(dragging, index);
                                }
                                endDrag();
                            }}
                            onDragEnd={endDrag}
                            className={cn(
                                'rounded-lg border bg-card transition-colors',
                                row.selected && 'border-primary/40 bg-primary/5',
                                dragging === index && 'opacity-50',
                                over === index && dragging !== index && 'ring-2 ring-primary',
                            )}
                        >
                            <Collapsible>
                                <div className="flex items-start gap-2 p-2">
                                    <Button
                                        type="button"
                                        variant="ghost"
                                        size="icon-sm"
                                        className="cursor-grab active:cursor-grabbing"
                                        aria-label={__('Drag to reorder')}
                                        onPointerDown={() => setArmed(index)}
                                        onPointerUp={() => dragging === null && setArmed(null)}
                                    >
                                        <GripVertical />
                                    </Button>
                                    <Checkbox
                                        className="mt-1.5"
                                        checked={row.selected}
                                        aria-label={__('Use this stream')}
                                        onCheckedChange={(checked) =>
                                            update(rows.map((item, at) => (at === index ? { ...item, selected: checked === true } : item)))
                                        }
                                    />
                                    <div className="grid min-w-0 flex-1 gap-1">
                                        <div className="flex flex-wrap items-center gap-2">
                                            {order !== null && (
                                                <Badge variant={order === 0 ? 'default' : 'secondary'}>
                                                    {order === 0 ? __('Primary') : __('Failover :number', { number: String(order) })}
                                                </Badge>
                                            )}
                                            <span className="truncate text-sm font-medium">{row.name}</span>
                                        </div>
                                        <span className="text-xs text-muted-foreground">{row.tags}</span>
                                        {row.excluded && (
                                            <span className="flex items-center gap-1 text-xs text-amber-600 dark:text-amber-400">
                                                <TriangleAlert className="size-3" />
                                                {__('Excluded by profile: :reason', { reason: row.excluded })}
                                            </span>
                                        )}
                                    </div>
                                    <div className="flex items-center">
                                        <Button
                                            type="button"
                                            variant="ghost"
                                            size="icon-sm"
                                            disabled={index === 0}
                                            aria-label={__('Move up')}
                                            onClick={() => move(index, index - 1)}
                                        >
                                            <ArrowUp />
                                        </Button>
                                        <Button
                                            type="button"
                                            variant="ghost"
                                            size="icon-sm"
                                            disabled={index === rows.length - 1}
                                            aria-label={__('Move down')}
                                            onClick={() => move(index, index + 1)}
                                        >
                                            <ArrowDown />
                                        </Button>
                                        {row.details && (
                                            <CollapsibleTrigger asChild>
                                                <Button type="button" variant="ghost" size="icon-sm" aria-label={__('Details')} className="group">
                                                    <ChevronDown className="transition-transform group-data-[state=open]:rotate-180" />
                                                </Button>
                                            </CollapsibleTrigger>
                                        )}
                                    </div>
                                </div>
                                {row.details && (
                                    <CollapsibleContent>
                                        <p className="border-t px-3 py-2 text-xs whitespace-pre-line text-muted-foreground">{row.details}</p>
                                    </CollapsibleContent>
                                )}
                            </Collapsible>
                        </li>
                    );
                })}
            </ol>
        </div>
    );
}
