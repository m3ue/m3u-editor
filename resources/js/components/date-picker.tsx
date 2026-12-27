import { CalendarIcon, X } from 'lucide-react';
import { useState } from 'react';

import { Button } from '@/components/ui/button';
import { Calendar } from '@/components/ui/calendar';
import { Input } from '@/components/ui/input';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';

/** A `YYYY-MM-DD` day as a local date (not UTC midnight, which can fall on the day before). */
function parseDay(day: string): Date | undefined {
    const match = /^(\d{4})-(\d{2})-(\d{2})/.exec(day);
    return match ? new Date(Number(match[1]), Number(match[2]) - 1, Number(match[3])) : undefined;
}

function formatDay(date: Date): string {
    const pad = (part: number) => String(part).padStart(2, '0');
    return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}

/** A `HH:MM` time typed loosely (`9`, `930`, `9:30`), or null when it isn't one. */
function parseTime(text: string): string | null {
    const match = /^(\d{1,2}):?(\d{2})?$/.exec(text.trim());
    if (!match) {
        return null;
    }
    const hours = Number(match[1]);
    const minutes = Number(match[2] ?? 0);
    return hours < 24 && minutes < 60 ? `${String(hours).padStart(2, '0')}:${String(minutes).padStart(2, '0')}` : null;
}

/**
 * A date (`YYYY-MM-DD`) or date and time (`YYYY-MM-DDTHH:MM`, with `time`) picked from a popover
 * calendar, in place of the browser's own date inputs.
 */
export function DatePicker({
    id,
    value,
    onChange,
    min,
    max,
    time = false,
    clearable = false,
    disabled = false,
    placeholder,
    className,
    triggerClassName,
}: {
    id?: string;
    value: string;
    onChange: (value: string) => void;
    min?: string;
    max?: string;
    time?: boolean;
    clearable?: boolean;
    disabled?: boolean;
    placeholder?: string;
    className?: string;
    /** Classes for the button itself, as when it sits between others. */
    triggerClassName?: string;
}) {
    const [open, setOpen] = useState(false);
    const selected = parseDay(value);
    const clock = time ? (value.split('T')[1] ?? '').slice(0, 5) : '';
    const [timeText, setTimeText] = useState(clock);
    const earliest = min ? parseDay(min) : undefined;
    const latest = max ? parseDay(max) : undefined;
    // Without an end month, the year dropdown stops at the end of the current year
    const lastYear = Math.max(new Date().getFullYear(), selected?.getFullYear() ?? 0, earliest?.getFullYear() ?? 0) + 10;

    const pickDay = (date: Date | undefined) => {
        if (!date) {
            return;
        }
        onChange(time ? `${formatDay(date)}T${clock || '00:00'}` : formatDay(date));
        if (!time) {
            setOpen(false);
        }
    };

    const label = selected
        ? selected.toLocaleDateString(undefined, { month: 'short', day: 'numeric', year: 'numeric' }) + (time && clock ? `, ${clock}` : '')
        : (placeholder ?? __('Pick a date'));

    return (
        <Popover
            open={open}
            onOpenChange={(next) => {
                setOpen(next);
                setTimeText(clock);
            }}
        >
            <div className={cn('relative', className)}>
                <PopoverTrigger asChild>
                    <Button
                        id={id}
                        type="button"
                        variant="outline"
                        disabled={disabled}
                        className={cn(
                            'w-full justify-start font-normal',
                            !selected && 'text-muted-foreground',
                            clearable && selected && 'pr-9',
                            triggerClassName,
                        )}
                    >
                        <CalendarIcon />
                        {label}
                    </Button>
                </PopoverTrigger>
                {clearable && selected && !disabled && (
                    <Button
                        type="button"
                        variant="ghost"
                        size="icon-xs"
                        aria-label={__('Clear')}
                        className="absolute top-1/2 right-2 -translate-y-1/2"
                        onClick={() => onChange('')}
                    >
                        <X />
                    </Button>
                )}
            </div>
            <PopoverContent className="w-auto p-0" align="start">
                <Calendar
                    mode="single"
                    captionLayout="dropdown"
                    selected={selected}
                    defaultMonth={selected ?? earliest}
                    startMonth={earliest}
                    endMonth={latest ?? new Date(lastYear, 11)}
                    disabled={[...(earliest ? [{ before: earliest }] : []), ...(latest ? [{ after: latest }] : [])]}
                    onSelect={pickDay}
                />
                {time && (
                    <div className="flex items-center gap-2 border-t p-3">
                        <Input
                            aria-label={__('Time')}
                            value={timeText}
                            placeholder="HH:MM"
                            className="h-8"
                            onChange={(event) => setTimeText(event.target.value)}
                            onBlur={() => {
                                const parsed = parseTime(timeText);
                                setTimeText(parsed ?? clock);
                                if (parsed && selected) {
                                    onChange(`${formatDay(selected)}T${parsed}`);
                                }
                            }}
                            onKeyDown={(event) => event.key === 'Enter' && event.currentTarget.blur()}
                        />
                        <Button type="button" size="sm" onClick={() => setOpen(false)}>
                            {__('Done')}
                        </Button>
                    </div>
                )}
            </PopoverContent>
        </Popover>
    );
}
