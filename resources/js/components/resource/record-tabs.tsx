import { router, usePage } from '@inertiajs/react';
import { type ReactNode, useState } from 'react';

import { Badge } from '@/components/ui/badge';
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { __ } from '@/lib/i18n';

export interface RecordTab {
    /** Its key in the URL's `?view=`. */
    value: string;
    label: string;
    /** A count beside the label (a related table's total). */
    count?: number | null;
    /** A tab the server draws (another relation's table): picking it visits this page. Its
     * `content` is null unless it's the page being shown. */
    href?: string;
    icon?: ReactNode;
    content: ReactNode;
}

/** The tab the URL's `?view=` names, else `fallback`. */
function viewFromUrl(url: string, tabs: RecordTab[], fallback: string): string {
    const named = new URL(url, 'http://localhost').searchParams.get('view');
    return tabs.some((tab) => tab.value === named) ? named! : fallback;
}

/**
 * A record page's sections (its form, details and related tables, Filament's relation managers),
 * a tab each under the header instead of one long page, kept in the URL's `?view=`. Every tab
 * stays mounted, so an unsaved form keeps its edits while another tab is open. A record with a
 * single section draws it without a tab list. The tab bar spans the inset as the header does, its
 * tabs and the sections kept to the content width.
 */
export function RecordTabs({ tabs, defaultValue }: { tabs: (RecordTab | null | false | undefined)[]; defaultValue?: string }) {
    const shown = tabs.filter((tab): tab is RecordTab => Boolean(tab));
    const { url } = usePage();
    const fallback = shown.some((tab) => tab.value === defaultValue) ? defaultValue! : (shown[0]?.value ?? '');
    const [view, setView] = useState(() => viewFromUrl(url, shown, fallback));

    if (shown.length <= 1) {
        return <div className="grid min-w-0 gap-4 p-4">{shown[0]?.content}</div>;
    }

    const select = (value: string) => {
        const picked = shown.find((tab) => tab.value === value);
        if (picked?.href && picked.content === null) {
            router.visit(picked.href);
            return;
        }
        setView(value);
        const next = new URL(window.location.href);
        next.searchParams.set('view', value);
        // A client-side replace, so the page Inertia keeps in history names the tab too: going back
        // to this page (from a run opened on its Runs tab) reopens that tab.
        router.replace({ url: next.pathname + next.search + next.hash, preserveState: true, preserveScroll: true });
    };

    return (
        <Tabs value={view} onValueChange={select} data-full-width className="min-w-0 gap-0">
            {/* On a phone the header may be taller (its tabs on a row of their own), so the tabs scroll with the page, and sideways when they're wider than it */}
            <div className="border-b bg-background/95 px-4 backdrop-blur supports-[backdrop-filter]:bg-background/80 lg:sticky lg:top-14 lg:z-[9] max-lg:overflow-x-auto max-lg:overflow-y-hidden max-lg:scrollbar-none">
                <TabsList variant="line" className="mx-auto flex h-11 w-full max-w-(--content-width) justify-start max-lg:w-max max-lg:min-w-full">
                    {shown.map((tab) => (
                        <TabsTrigger key={tab.value} value={tab.value} className="gap-2">
                            {tab.icon}
                            {__(tab.label)}
                            {tab.count !== undefined && tab.count !== null && (
                                <Badge variant="secondary" className="h-5 min-w-5 rounded-full px-1.5 font-normal tabular-nums">
                                    {tab.count.toLocaleString()}
                                </Badge>
                            )}
                        </TabsTrigger>
                    ))}
                </TabsList>
            </div>
            {shown
                .filter((tab) => tab.content !== null)
                .map((tab) => (
                    <TabsContent
                        key={tab.value}
                        value={tab.value}
                        forceMount
                        className="mx-auto grid w-full max-w-(--content-width) min-w-0 gap-4 p-4 data-[state=inactive]:hidden"
                    >
                        {tab.content}
                    </TabsContent>
                ))}
        </Tabs>
    );
}
