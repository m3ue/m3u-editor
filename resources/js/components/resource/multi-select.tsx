import { ArrowDown, ArrowUp, Check, ChevronsUpDown, X } from 'lucide-react';
import { useState } from 'react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Command, CommandEmpty, CommandGroup, CommandInput, CommandItem, CommandList } from '@/components/ui/command';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type Choice } from '@/wayfinder/pages';

/**
 * Several options, searchable (Filament's `Select::multiple()->searchable()`): the picked ones
 * as badges in the trigger, each removable, and a searchable list to pick more from.
 */
export function MultiSelect({
    id,
    options,
    value,
    placeholder,
    reorderable = false,
    onChange,
}: {
    id: string;
    options: Choice[];
    value: string[];
    placeholder?: string;
    reorderable?: boolean;
    onChange: (value: string[]) => void;
}) {
    const [open, setOpen] = useState(false);
    // In the order they were put in when it matters, else the options'
    const picked = reorderable
        ? value.flatMap((item) => options.filter((option) => option.value === item))
        : options.filter((option) => value.includes(option.value));
    const move = (from: number, to: number) => {
        const next = [...value];
        const [moved] = next.splice(from, 1);
        next.splice(to, 0, moved);
        onChange(next);
    };
    const toggle = (option: string) => onChange(value.includes(option) ? value.filter((item) => item !== option) : [...value, option]);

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
                            {picked.length === 0 && <span className="px-1 text-muted-foreground">{placeholder ?? __('Select an option')}</span>}
                            {picked.map((option) => (
                                <Badge key={option.value} variant="secondary" className="gap-1">
                                    {__(option.label)}
                                    <span
                                        role="button"
                                        tabIndex={0}
                                        aria-label={`${__('Remove')} ${__(option.label)}`}
                                        className="rounded-sm opacity-70 hover:opacity-100"
                                        onPointerDown={(event) => event.preventDefault()}
                                        onClick={(event) => {
                                            event.stopPropagation();
                                            toggle(option.value);
                                        }}
                                        onKeyDown={(event) => {
                                            if (event.key === 'Enter' || event.key === ' ') {
                                                event.preventDefault();
                                                event.stopPropagation();
                                                toggle(option.value);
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
                    <Command>
                        <CommandInput placeholder={__('Search')} />
                        <CommandList>
                            <CommandEmpty>{__('No options match your search.')}</CommandEmpty>
                            <CommandGroup>
                                {options.map((option) => (
                                    <CommandItem key={option.value} value={`${option.label} ${option.value}`} onSelect={() => toggle(option.value)}>
                                        <Check className={cn(value.includes(option.value) ? 'opacity-100' : 'opacity-0')} />
                                        {__(option.label)}
                                    </CommandItem>
                                ))}
                            </CommandGroup>
                        </CommandList>
                    </Command>
                </PopoverContent>
            </Popover>
            {reorderable && picked.length > 1 && (
                <ol className="grid gap-1 rounded-md border p-1 text-sm">
                    {picked.map((option, index) => (
                        <li key={option.value} className="flex items-center gap-2 rounded px-2 py-1 hover:bg-muted/50">
                            <span className="w-5 text-right text-muted-foreground tabular-nums">{index + 1}.</span>
                            <span className="min-w-0 flex-1 truncate">{__(option.label)}</span>
                            <Button
                                type="button"
                                variant="ghost"
                                size="icon-xs"
                                aria-label={__('Move up')}
                                disabled={index === 0}
                                onClick={() => move(value.indexOf(option.value), value.indexOf(picked[index - 1].value))}
                            >
                                <ArrowUp />
                            </Button>
                            <Button
                                type="button"
                                variant="ghost"
                                size="icon-xs"
                                aria-label={__('Move down')}
                                disabled={index === picked.length - 1}
                                onClick={() => move(value.indexOf(option.value), value.indexOf(picked[index + 1].value))}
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
