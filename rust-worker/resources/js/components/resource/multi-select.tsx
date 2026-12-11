import { Check, ChevronsUpDown, X } from 'lucide-react';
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
    onChange,
}: {
    id: string;
    options: Choice[];
    value: string[];
    placeholder?: string;
    onChange: (value: string[]) => void;
}) {
    const [open, setOpen] = useState(false);
    const picked = options.filter((option) => value.includes(option.value));
    const toggle = (option: string) =>
        onChange(value.includes(option) ? value.filter((item) => item !== option) : [...value, option]);

    return (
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
                        {picked.length === 0 && (
                            <span className="px-1 text-muted-foreground">{placeholder ?? __('Select an option')}</span>
                        )}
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
                                <CommandItem
                                    key={option.value}
                                    value={`${option.label} ${option.value}`}
                                    onSelect={() => toggle(option.value)}
                                >
                                    <Check className={cn(value.includes(option.value) ? 'opacity-100' : 'opacity-0')} />
                                    {__(option.label)}
                                </CommandItem>
                            ))}
                        </CommandGroup>
                    </CommandList>
                </Command>
            </PopoverContent>
        </Popover>
    );
}
