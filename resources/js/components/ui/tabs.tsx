'use client';

import * as React from 'react';
import { cva, type VariantProps } from 'class-variance-authority';
import { cn } from 'cn';
import { Tabs as TabsPrimitive } from 'radix-ui';

function Tabs({ className, orientation = 'horizontal', ...props }: React.ComponentProps<typeof TabsPrimitive.Root>) {
    return (
        <TabsPrimitive.Root
            data-slot="tabs"
            data-orientation={orientation}
            className={cn('group/tabs flex min-w-0 gap-2 data-horizontal:flex-col', className)}
            {...props}
        />
    );
}

const tabsListVariants = cva(
    'group/tabs-list inline-flex w-fit items-center justify-center rounded-lg p-[3px] text-muted-foreground max-md:max-w-full max-md:justify-start max-md:overflow-x-auto max-md:overflow-y-hidden max-md:scrollbar-none group-data-horizontal/tabs:h-9 group-data-vertical/tabs:h-fit group-data-vertical/tabs:flex-col group-data-vertical/tabs:rounded-lg data-[variant=line]:rounded-none',
    {
        variants: {
            variant: {
                default: 'bg-muted dark:bg-muted/50',
                line: 'gap-1 bg-transparent',
            },
        },
        defaultVariants: {
            variant: 'default',
        },
    },
);

/** Scrolls a row of tabs wider than its box sideways to the picked one: at once when it's drawn, then smoothly. */
function usePickedTabInView() {
    const ref = React.useRef<HTMLDivElement>(null);
    React.useLayoutEffect(() => {
        const list = ref.current;
        if (!list) {
            return;
        }
        const show = (behavior: ScrollBehavior) => {
            const picked = list.querySelector('[data-slot=tabs-trigger][data-state=active]');
            // The list scrolls itself, or the box around it does
            let scroller: HTMLElement | null = list;
            while (scroller && (scroller.scrollWidth <= scroller.clientWidth || getComputedStyle(scroller).overflowX !== 'auto')) {
                scroller = scroller.dataset.slot === 'tabs' ? null : scroller.parentElement;
            }
            if (!picked || !scroller) {
                return;
            }
            const box = scroller.getBoundingClientRect();
            const tab = picked.getBoundingClientRect();
            // Not `scrollIntoView`, which may scroll the page too
            scroller.scrollBy({ left: tab.left + tab.width / 2 - (box.left + box.width / 2), behavior });
        };
        show('instant');
        const observer = new MutationObserver(() => show(window.matchMedia('(prefers-reduced-motion: reduce)').matches ? 'instant' : 'smooth'));
        observer.observe(list, { attributes: true, attributeFilter: ['data-state'], subtree: true });
        // A font that loads late changes the tabs' widths
        const resize = new ResizeObserver(() => show('instant'));
        resize.observe(list);
        return () => {
            observer.disconnect();
            resize.disconnect();
        };
    }, []);
    return ref;
}

function TabsList({
    className,
    variant = 'default',
    ...props
}: Omit<React.ComponentProps<typeof TabsPrimitive.List>, 'ref'> & VariantProps<typeof tabsListVariants>) {
    const ref = usePickedTabInView();
    return (
        <TabsPrimitive.List
            ref={ref}
            data-slot="tabs-list"
            data-variant={variant}
            className={cn(tabsListVariants({ variant }), className)}
            {...props}
        />
    );
}

function TabsTrigger({ className, ...props }: React.ComponentProps<typeof TabsPrimitive.Trigger>) {
    return (
        <TabsPrimitive.Trigger
            data-slot="tabs-trigger"
            className={cn(
                "relative inline-flex h-[calc(100%-1px)] flex-1 items-center justify-center gap-1 rounded-md border border-transparent px-2.5 py-1 text-sm font-medium whitespace-nowrap text-foreground sm:px-3 transition-all group-data-vertical/tabs:w-full group-data-vertical/tabs:justify-start group-data-vertical/tabs:px-2.5 group-data-vertical/tabs:py-1.5 hover:text-foreground focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/50 focus-visible:outline-1 focus-visible:outline-ring disabled:pointer-events-none disabled:opacity-50 has-data-[icon=inline-end]:pr-1.5 has-data-[icon=inline-start]:pl-1.5 dark:text-muted-foreground dark:hover:text-foreground [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4",
                'group-data-[variant=line]/tabs-list:bg-transparent group-data-[variant=line]/tabs-list:data-active:bg-transparent dark:group-data-[variant=line]/tabs-list:data-active:border-transparent dark:group-data-[variant=line]/tabs-list:data-active:bg-transparent',
                'data-active:bg-background data-active:text-foreground data-active:shadow-sm group-data-[variant=line]/tabs-list:data-active:shadow-none dark:data-active:border-input dark:data-active:bg-background dark:data-active:shadow-md dark:hover:bg-background/40 dark:data-active:hover:bg-background dark:data-active:text-foreground',
                'after:absolute after:bg-foreground after:opacity-0 after:transition-opacity group-data-horizontal/tabs:after:inset-x-0 group-data-horizontal/tabs:after:bottom-[-5px] group-data-horizontal/tabs:after:h-0.5 group-data-vertical/tabs:after:inset-y-0 group-data-vertical/tabs:after:-right-1 group-data-vertical/tabs:after:w-0.5 group-data-[variant=line]/tabs-list:data-active:after:opacity-100',
                className,
            )}
            {...props}
        />
    );
}

function TabsContent({ className, ...props }: React.ComponentProps<typeof TabsPrimitive.Content>) {
    return <TabsPrimitive.Content data-slot="tabs-content" className={cn('flex-1 text-sm outline-none', className)} {...props} />;
}

export { Tabs, TabsList, TabsTrigger, TabsContent, tabsListVariants };
