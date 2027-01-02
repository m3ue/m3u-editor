import { ChevronLeft, ChevronRight } from 'lucide-react';
import { type ReactNode, useLayoutEffect, useRef, useState } from 'react';

import { Button } from '@/components/ui/button';
import { TabsList } from '@/components/ui/tabs';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';

/**
 * A `TabsList` that may hold more tabs than fit: one row that scrolls sideways in its rounded bar, by
 * touch, trackpad or mouse wheel. It has no scrollbar, so an edge with more tabs past it fades out under
 * an arrow that scrolls that way. `TabsList` keeps the picked tab in view.
 */
export function ScrollTabsList({ className, listClassName, children }: { className?: string; listClassName?: string; children: ReactNode }) {
    const scroller = useRef<HTMLDivElement>(null);
    const [overflow, setOverflow] = useState({ left: false, right: false });
    useLayoutEffect(() => {
        const box = scroller.current;
        if (!box) {
            return;
        }
        const measure = () => {
            const left = box.scrollLeft > 1;
            const right = box.scrollLeft + box.clientWidth < box.scrollWidth - 1;
            setOverflow((was) => (was.left === left && was.right === right ? was : { left, right }));
        };
        const onWheel = (event: WheelEvent) => {
            // At the end of the row, the wheel goes back to scrolling the page
            const more = event.deltaY > 0 ? box.scrollLeft + box.clientWidth < box.scrollWidth - 1 : box.scrollLeft > 1;
            if (more && Math.abs(event.deltaY) > Math.abs(event.deltaX)) {
                event.preventDefault();
                box.scrollLeft += event.deltaY;
            }
        };
        const resize = new ResizeObserver(measure);
        resize.observe(box);
        if (box.firstElementChild) {
            resize.observe(box.firstElementChild);
        }
        measure();
        box.addEventListener('wheel', onWheel, { passive: false });
        box.addEventListener('scroll', measure, { passive: true });
        return () => {
            resize.disconnect();
            box.removeEventListener('wheel', onWheel);
            box.removeEventListener('scroll', measure);
        };
    }, []);
    const scrollBy = (direction: number) => {
        const box = scroller.current;
        box?.scrollBy({ left: direction * box.clientWidth * 0.8, behavior: 'smooth' });
    };
    // Gone under the arrow, then fading in beside it
    const mask = `linear-gradient(to right, ${overflow.left ? 'transparent 1.75rem, black 3.25rem' : 'black'}, ${
        overflow.right ? 'black calc(100% - 3.25rem), transparent calc(100% - 1.75rem)' : 'black'
    })`;
    return (
        <div className={cn('relative flex w-fit max-w-full min-w-0 self-center rounded-lg bg-muted dark:bg-muted/50', className)}>
            {overflow.left && (
                <Button
                    type="button"
                    variant="ghost"
                    size="icon-sm"
                    className="absolute inset-y-0 left-[3px] z-10 my-auto"
                    aria-label={__('Scroll left')}
                    onClick={() => scrollBy(-1)}
                >
                    <ChevronLeft />
                </Button>
            )}
            <div
                ref={scroller}
                className="min-w-0 overflow-x-auto overflow-y-hidden scrollbar-none"
                style={{ maskImage: mask, WebkitMaskImage: mask }}
            >
                <TabsList
                    className={cn(
                        'w-max justify-start rounded-none bg-transparent max-md:max-w-none max-md:overflow-visible dark:bg-transparent',
                        listClassName,
                    )}
                >
                    {children}
                </TabsList>
            </div>
            {overflow.right && (
                <Button
                    type="button"
                    variant="ghost"
                    size="icon-sm"
                    className="absolute inset-y-0 right-[3px] z-10 my-auto"
                    aria-label={__('Scroll right')}
                    onClick={() => scrollBy(1)}
                >
                    <ChevronRight />
                </Button>
            )}
        </div>
    );
}
