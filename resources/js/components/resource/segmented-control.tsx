import { RadioGroup as RadioGroupPrimitive } from 'radix-ui';
import { Fragment } from 'react';

import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { cn } from '@/lib/utils';

export interface Segment {
    value: string;
    label: string;
    /** A tooltip explaining the choice. */
    description?: string | null;
    /** Picked, it takes the primary color rather than the neutral one. */
    emphasis?: boolean;
}

/**
 * One choice of a few, as a track with its options side by side in equal widths and the picked
 * one raised (a radio group, so arrow keys move between them).
 */
export function SegmentedControl({
    value,
    segments,
    onValueChange,
    className,
    ...props
}: {
    value: string;
    segments: Segment[];
    onValueChange: (value: string) => void;
    className?: string;
    'aria-labelledby'?: string;
    'aria-label'?: string;
}) {
    return (
        <RadioGroupPrimitive.Root
            value={value}
            onValueChange={onValueChange}
            orientation="horizontal"
            className={cn('grid auto-cols-fr grid-flow-col gap-0.5 rounded-lg bg-muted p-0.5', className)}
            {...props}
        >
            {segments.map((segment) => {
                const item = (
                    <RadioGroupPrimitive.Item
                        value={segment.value}
                        className={cn(
                            'h-8 min-w-0 truncate rounded-md px-2 text-xs font-medium whitespace-nowrap text-muted-foreground transition-colors',
                            'hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:outline-none',
                            // `aria-checked`, as a tooltip's trigger takes over `data-state`
                            'aria-checked:bg-background aria-checked:text-foreground aria-checked:shadow-sm',
                            segment.emphasis && 'aria-checked:bg-primary aria-checked:text-primary-foreground',
                        )}
                    >
                        {segment.label}
                    </RadioGroupPrimitive.Item>
                );
                return segment.description ? (
                    <Tooltip key={segment.value}>
                        <TooltipTrigger asChild>{item}</TooltipTrigger>
                        <TooltipContent>{segment.description}</TooltipContent>
                    </Tooltip>
                ) : (
                    <Fragment key={segment.value}>{item}</Fragment>
                );
            })}
        </RadioGroupPrimitive.Root>
    );
}
