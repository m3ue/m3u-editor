import { ArrowDown, ArrowUp, Check, ChevronsUpDown, X } from 'lucide-react';
import { useEffect, useState } from 'react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Command, CommandEmpty, CommandGroup, CommandInput, CommandItem, CommandList } from '@/components/ui/command';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { Spinner } from '@/components/ui/spinner';
import { xsrfToken } from '@/lib/http';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type Choice } from '@/wayfinder/pages';

/** The options `url` finds for `search`, sent the form's `params` too (each as a list). */
async function search(url: string, term: string, params: Record<string, unknown>, post: boolean): Promise<Choice[]> {
    if (post) {
        const response = await fetch(url, {
            method: 'POST',
            headers: {
                Accept: 'application/json',
                'Content-Type': 'application/json',
                'X-XSRF-TOKEN': xsrfToken(),
            },
            body: JSON.stringify({ search: term, ...params }),
        });
        return response.ok ? ((await response.json()) as Choice[]) : [];
    }
    const query = new URLSearchParams({ search: term });
    for (const [name, value] of Object.entries(params)) {
        for (const item of Array.isArray(value) ? value : value == null ? [] : [value]) {
            query.append(`${name}[]`, String(item));
        }
    }
    const response = await fetch(`${url}?${query}`, { headers: { Accept: 'application/json' } });
    return response.ok ? ((await response.json()) as Choice[]) : [];
}

/**
 * Several options (or one, `single`) found by searching the server as the user types (Filament's searchable
 * `multiple()` select with `getSearchResultsUsing()`): the picked ones as badges, named by
 * `labels` (or by the results they were picked from).
 */
export function SearchSelect({
    id,
    url,
    params,
    labels,
    single = false,
    post = false,
    reorderable = false,
    value,
    placeholder,
    onChange,
}: {
    id: string;
    url: string;
    params: Record<string, unknown>;
    labels: Record<string, string>;
    /** One value at most: picking another replaces it. */
    single?: boolean;
    /** Searched with a POST, so the `params` stay out of the URL. */
    post?: boolean;
    /** The picks are ranked: listed in order under the field, with arrows to move them. */
    reorderable?: boolean;
    value: string[];
    placeholder?: string;
    onChange: (value: string[]) => void;
}) {
    const [open, setOpen] = useState(false);
    const [term, setTerm] = useState('');
    const [results, setResults] = useState<Choice[]>([]);
    const [loading, setLoading] = useState(false);
    // The labels of values picked here, beside those the page named
    const [picked, setPicked] = useState<Record<string, string>>({});
    const paramsKey = JSON.stringify(params);

    useEffect(() => {
        if (!open || term.trim() === '') {
            setResults([]);
            return;
        }
        let current = true;
        setLoading(true);
        // Wait for a pause in typing
        const timer = setTimeout(() => {
            search(url, term, JSON.parse(paramsKey) as Record<string, unknown>, post)
                .then((found) => current && setResults(found))
                .finally(() => current && setLoading(false));
        }, 300);
        return () => {
            current = false;
            clearTimeout(timer);
        };
    }, [open, term, url, paramsKey, post]);

    const labelOf = (item: string) => picked[item] ?? labels[item] ?? item;
    const move = (from: number, to: number) => {
        const next = [...value];
        const [moved] = next.splice(from, 1);
        next.splice(to, 0, moved);
        onChange(next);
    };
    const toggle = (choice: Choice) => {
        if (value.includes(choice.value)) {
            onChange(value.filter((item) => item !== choice.value));
        } else {
            setPicked({ ...picked, [choice.value]: choice.label });
            onChange(single ? [choice.value] : [...value, choice.value]);
            if (single) {
                setOpen(false);
            }
        }
    };

    return (
        <div className="grid gap-2">
            <Popover open={open} onOpenChange={setOpen}>
                <PopoverTrigger asChild>
                    <Button
                        id={id}
                        type="button"
                        variant="outline"
                        role="combobox"
                        aria-expanded={open}
                        className="h-auto min-h-9 w-full justify-between px-2 py-1.5 font-normal"
                    >
                        <span className="flex flex-wrap gap-1">
                            {value.length === 0 && <span className="px-1 text-muted-foreground">{placeholder ?? __('Select an option')}</span>}
                            {value.map((item) => (
                                <Badge key={item} variant="secondary" className="gap-1">
                                    {labelOf(item)}
                                    <span
                                        role="button"
                                        tabIndex={0}
                                        aria-label={`${__('Remove')} ${labelOf(item)}`}
                                        className="rounded-sm opacity-70 hover:opacity-100"
                                        onPointerDown={(event) => event.preventDefault()}
                                        onClick={(event) => {
                                            event.stopPropagation();
                                            onChange(value.filter((other) => other !== item));
                                        }}
                                        onKeyDown={(event) => {
                                            if (event.key === 'Enter' || event.key === ' ') {
                                                event.preventDefault();
                                                event.stopPropagation();
                                                onChange(value.filter((other) => other !== item));
                                            }
                                        }}
                                    >
                                        <X className="size-3" />
                                    </span>
                                </Badge>
                            ))}
                        </span>
                        <ChevronsUpDown className="shrink-0 opacity-50" />
                    </Button>
                </PopoverTrigger>
                <PopoverContent className="w-(--radix-popover-trigger-width) p-0" align="start">
                    <Command shouldFilter={false}>
                        <CommandInput placeholder={__('Search')} value={term} onValueChange={setTerm} />
                        <CommandList>
                            {loading ? (
                                <div className="flex justify-center py-4">
                                    <Spinner />
                                </div>
                            ) : (
                                <CommandEmpty>
                                    {term.trim() === '' ? __('Start typing to search.') : __('No options match your search.')}
                                </CommandEmpty>
                            )}
                            <CommandGroup>
                                {results.map((choice) => (
                                    <CommandItem key={choice.value} value={choice.value} onSelect={() => toggle(choice)}>
                                        <Check className={cn(value.includes(choice.value) ? 'opacity-100' : 'opacity-0')} />
                                        {choice.label}
                                    </CommandItem>
                                ))}
                            </CommandGroup>
                        </CommandList>
                    </Command>
                </PopoverContent>
            </Popover>
            {reorderable && value.length > 1 && (
                <ol className="grid gap-1 rounded-md border p-1 text-sm">
                    {value.map((item, index) => (
                        <li key={item} className="flex items-center gap-2 rounded px-2 py-1 hover:bg-muted/50">
                            <span className="w-5 text-right text-muted-foreground tabular-nums">{index + 1}.</span>
                            <span className="min-w-0 flex-1 truncate">{labelOf(item)}</span>
                            <Button
                                type="button"
                                variant="ghost"
                                size="icon-xs"
                                aria-label={__('Move up')}
                                disabled={index === 0}
                                onClick={() => move(index, index - 1)}
                            >
                                <ArrowUp />
                            </Button>
                            <Button
                                type="button"
                                variant="ghost"
                                size="icon-xs"
                                aria-label={__('Move down')}
                                disabled={index === value.length - 1}
                                onClick={() => move(index, index + 1)}
                            >
                                <ArrowDown />
                            </Button>
                        </li>
                    ))}
                </ol>
            )}
        </div>
    );
}
