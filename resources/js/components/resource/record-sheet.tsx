import { Link, router, usePage } from '@inertiajs/react';
import { SquareArrowOutUpRight, X } from 'lucide-react';
import { type ReactNode, useEffect, useState } from 'react';
import { toast } from 'sonner';

import { ChannelDetails } from '@/components/channel-details';
import { HeaderActions } from '@/components/resource/action-button';
import { closeRecordSheet, useRecordSheet } from '@/components/resource/record-sheet-store';
import { ResourceForm } from '@/components/resource/resource-form';
import { Button } from '@/components/ui/button';
import { Sheet, SheetClose, SheetContent, SheetDescription, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import { Spinner } from '@/components/ui/spinner';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { __ } from '@/lib/i18n';
import { type Action, type Form, type PageProps } from '@/wayfinder/pages';

/** A page, as Inertia answers it: its component and props. */
type SheetPage = { component: string; props: Record<string, unknown> & { title?: string; actions?: Action[]; values?: Record<string, unknown> } };

/** The pages a sheet draws other than by their form, by component. */
const bodies: Record<string, (props: SheetPage['props']) => ReactNode> = {
    'channels/Show': (props) => <ChannelDetails {...(props as unknown as PageProps<'channels/Show'>)} />,
};

/**
 * The page's header actions as the sheet runs them: no Back (the sheet closes instead), and a
 * Delete going back to the page under the sheet rather than to the list (`AfterDelete`'s
 * `?to=index`).
 */
function sheetActions(actions: Action[]): Action[] {
    return actions
        .filter((action) => action.name !== 'back')
        .map((action) => {
            if (action.method !== 'delete' || !action.url.includes('to=')) {
                return action;
            }
            const url = new URL(action.url, window.location.origin);
            url.searchParams.delete('to');
            return { ...action, url: `${url.pathname}${url.search}` };
        });
}

/**
 * The record sheet (Filament's `slideOver()`): the page an `Action::slide_over()` opens, fetched
 * as Inertia answers it and drawn over the current page. A form saves back to that page, which
 * reloads under the sheet as the sheet closes; a page it can't draw opens in place instead.
 */
export function RecordSheet() {
    const sheet = useRecordSheet();
    const { version } = usePage();
    const [page, setPage] = useState<SheetPage | null>(null);

    useEffect(() => {
        setPage(null);
        if (!sheet) {
            return;
        }
        const controller = new AbortController();
        fetch(sheet.url, {
            signal: controller.signal,
            credentials: 'same-origin',
            headers: {
                'X-Inertia': 'true',
                'X-Inertia-Version': version ?? '',
                'X-Requested-With': 'XMLHttpRequest',
                Accept: 'text/html, application/xhtml+xml',
            },
        })
            .then(async (response) => {
                const loaded = response.ok && response.headers.get('X-Inertia') ? ((await response.json()) as SheetPage) : null;
                // A new build (409), a redirect elsewhere, or a page the sheet can't draw: open it in place
                if (!loaded || !(loaded.component in bodies || loaded.props.form)) {
                    closeRecordSheet();
                    if (response.status === 409 || loaded) {
                        router.visit(sheet.url);
                    } else {
                        toast.error(__('Something went wrong.'));
                    }
                    return;
                }
                setPage(loaded);
            })
            .catch((error: unknown) => {
                if (!controller.signal.aborted) {
                    closeRecordSheet();
                    toast.error(__('Something went wrong.'));
                    console.error(error);
                }
            });
        return () => controller.abort();
    }, [sheet, version]);

    // A visit to another page (a View page, a delete's list) leaves the sheet behind
    useEffect(
        () =>
            router.on('navigate', (event) => {
                if (sheet && new URL(event.detail.page.url, window.location.origin).pathname !== sheet.over) {
                    closeRecordSheet();
                }
            }),
        [sheet],
    );

    const title = page?.props.title ?? '';
    const actions = sheetActions(page?.props.actions ?? []);
    const body =
        page &&
        (bodies[page.component]?.(page.props) ?? (
            <ResourceForm key={sheet?.key} form={page.props.form as Form} embedded onSaved={closeRecordSheet} onCancel={closeRecordSheet} />
        ));

    return (
        <Sheet open={sheet !== null} onOpenChange={(open) => !open && closeRecordSheet()}>
            <SheetContent
                className="w-full gap-0 overflow-y-auto p-0 data-[side=right]:w-full data-[side=right]:sm:max-w-3xl"
                showCloseButton={false}
            >
                <SheetHeader className="sticky top-0 z-10 flex-row items-center gap-2 border-b bg-popover px-6 py-4">
                    <SheetTitle className="min-w-0 flex-1 truncate text-base">{title}</SheetTitle>
                    <SheetDescription className="sr-only">{title}</SheetDescription>
                    {page && (
                        <div className="flex shrink-0 items-center gap-1">
                            <HeaderActions actions={actions} values={page.props.values} onSuccess={closeRecordSheet} />
                            <Tooltip>
                                <TooltipTrigger asChild>
                                    <Button variant="outline" size="icon-sm" aria-label={__('Open full page')} asChild>
                                        <Link href={sheet?.url ?? ''}>
                                            <SquareArrowOutUpRight />
                                        </Link>
                                    </Button>
                                </TooltipTrigger>
                                <TooltipContent>{__('Open full page')}</TooltipContent>
                            </Tooltip>
                        </div>
                    )}
                    {/* The sheet's own close button, in the header so it stays put while the sheet scrolls */}
                    <SheetClose asChild>
                        <Button variant="ghost" size="icon-sm" aria-label={__('Close')}>
                            <X />
                        </Button>
                    </SheetClose>
                </SheetHeader>
                <div className="p-6">
                    {body ?? (
                        <div className="flex justify-center py-16">
                            <Spinner className="size-6 text-muted-foreground" />
                        </div>
                    )}
                </div>
            </SheetContent>
        </Sheet>
    );
}
