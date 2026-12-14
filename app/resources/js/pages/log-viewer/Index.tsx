import { Head, router } from '@inertiajs/react';
import { ChevronLeft, ChevronRight, Search } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';

import { HeaderActions } from '@/components/resource/action-button';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card } from '@/components/ui/card';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type LogEntry, type PageProps } from '@/wayfinder/pages';

const levels = ['all', 'DEBUG', 'INFO', 'NOTICE', 'WARNING', 'ERROR', 'CRITICAL', 'ALERT', 'EMERGENCY'];

const perPageOptions = [25, 50, 100, 250];

/** Each level's badge and row tint, as the panel's log viewer colored them. */
const levelStyles: Record<string, { badge: string; row: string }> = {
    DEBUG: { badge: 'bg-muted text-muted-foreground', row: '' },
    INFO: { badge: 'bg-sky-500/10 text-sky-700 dark:text-sky-400', row: 'bg-sky-500/5' },
    NOTICE: { badge: 'bg-cyan-500/10 text-cyan-700 dark:text-cyan-400', row: 'bg-cyan-500/5' },
    WARNING: { badge: 'bg-amber-500/10 text-amber-700 dark:text-amber-400', row: 'bg-amber-500/5' },
    ERROR: { badge: 'bg-destructive/10 text-destructive dark:bg-destructive/20', row: 'bg-destructive/5' },
    CRITICAL: { badge: 'bg-destructive/20 text-destructive font-semibold', row: 'bg-destructive/10' },
    ALERT: { badge: 'bg-orange-500/15 text-orange-700 dark:text-orange-400 font-semibold', row: 'bg-orange-500/5' },
    EMERGENCY: { badge: 'bg-pink-500/20 text-pink-700 dark:text-pink-400 font-bold', row: 'bg-pink-500/10' },
};

type Filters = { file: string; level: string; search: string; per_page: number; page: number };

function visit(filters: Filters) {
    router.get('/log-viewer', filters, { preserveScroll: true, preserveState: true, replace: true });
}

/** An entry: its level, time, environment and message, opening to its context and stack trace. */
function EntryRow({ entry }: { entry: LogEntry }) {
    const [open, setOpen] = useState(false);
    const style = levelStyles[entry.level] ?? levelStyles.DEBUG;
    const detail = entry.context !== '' || entry.stack !== '';
    const summary = (
        <>
            <ChevronRight
                className={cn('mt-0.5 size-4 shrink-0 text-muted-foreground transition-transform', open && 'rotate-90', !detail && 'invisible')}
            />
            <Badge variant="secondary" className={cn('w-24 shrink-0 justify-center uppercase', style.badge)}>
                {entry.level}
            </Badge>
            <span className="shrink-0 font-mono text-xs leading-5 text-muted-foreground">{entry.date}</span>
            <Badge variant="outline" className="hidden shrink-0 sm:inline-flex">
                {entry.env}
            </Badge>
            <span className="min-w-0 flex-1 font-mono text-xs leading-5 break-words">{entry.message}</span>
        </>
    );
    return (
        <Collapsible open={open} onOpenChange={setOpen} className={style.row}>
            {detail ? (
                <CollapsibleTrigger className="flex w-full items-start gap-3 px-4 py-2 text-left hover:bg-muted/50">{summary}</CollapsibleTrigger>
            ) : (
                <div className="flex items-start gap-3 px-4 py-2">{summary}</div>
            )}
            {detail && (
                <CollapsibleContent className="grid gap-3 px-11 pt-1 pb-3">
                    {entry.context !== '' && (
                        <div className="grid gap-1">
                            <p className="text-xs font-medium text-muted-foreground">{__('Context')}</p>
                            <pre className="overflow-x-auto rounded-md bg-muted p-3 font-mono text-xs whitespace-pre-wrap">{entry.context}</pre>
                        </div>
                    )}
                    {entry.stack !== '' && (
                        <div className="grid gap-1">
                            <p className="text-xs font-medium text-muted-foreground">{__('Stack trace')}</p>
                            <pre className="max-h-96 overflow-auto rounded-md bg-muted p-3 font-mono text-xs">{entry.stack}</pre>
                        </div>
                    )}
                </CollapsibleContent>
            )}
        </Collapsible>
    );
}

/** Debug Logs (`LogViewer`): the editor's log files, parsed, filtered and paged. */
export default function Index({ actions, files, file, level, search, per_page, page, entries, total, pages }: PageProps<'log-viewer/Index'>) {
    const filters: Filters = { file, level, search, per_page, page };
    const [typed, setTyped] = useState(search);
    const first = useRef(true);

    useEffect(() => {
        if (first.current) {
            first.current = false;
            return;
        }
        const timer = setTimeout(() => visit({ ...filters, search: typed, page: 1 }), 300);
        return () => clearTimeout(timer);
        // Only typing searches
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [typed]);

    return (
        <>
            <Head title={__('Debug Logs')} />
            <PageHeader title={__('Debug Logs')} actions={<HeaderActions actions={actions} />} />
            <div className="grid gap-4 p-4">
                <div className="flex flex-wrap items-end gap-3">
                    <div className="grid min-w-48 gap-1.5">
                        <Label>{__('Log file')}</Label>
                        <Select value={file} onValueChange={(picked) => visit({ ...filters, file: picked, page: 1 })} disabled={files.length === 0}>
                            <SelectTrigger className="min-w-48">
                                <SelectValue placeholder={__('No log files found')} />
                            </SelectTrigger>
                            <SelectContent>
                                {files.map((name) => (
                                    <SelectItem key={name} value={name}>
                                        {name}
                                    </SelectItem>
                                ))}
                            </SelectContent>
                        </Select>
                    </div>
                    <div className="grid gap-1.5">
                        <Label>{__('Level')}</Label>
                        <Select value={level} onValueChange={(picked) => visit({ ...filters, level: picked, page: 1 })}>
                            <SelectTrigger className="min-w-36">
                                <SelectValue />
                            </SelectTrigger>
                            <SelectContent>
                                {levels.map((option) => (
                                    <SelectItem key={option} value={option}>
                                        {option === 'all' ? __('All levels') : option}
                                    </SelectItem>
                                ))}
                            </SelectContent>
                        </Select>
                    </div>
                    <div className="grid min-w-56 flex-1 gap-1.5">
                        <Label htmlFor="log-search">{__('Search')}</Label>
                        <div className="relative">
                            <Search className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground" />
                            <Input
                                id="log-search"
                                value={typed}
                                onChange={(event) => setTyped(event.target.value)}
                                placeholder={__('Filter log entries...')}
                                className="pl-8"
                            />
                        </div>
                    </div>
                    <div className="grid gap-1.5">
                        <Label>{__('Per page')}</Label>
                        <Select value={String(per_page)} onValueChange={(picked) => visit({ ...filters, per_page: Number(picked), page: 1 })}>
                            <SelectTrigger className="min-w-20">
                                <SelectValue />
                            </SelectTrigger>
                            <SelectContent>
                                {perPageOptions.map((size) => (
                                    <SelectItem key={size} value={String(size)}>
                                        {size}
                                    </SelectItem>
                                ))}
                            </SelectContent>
                        </Select>
                    </div>
                    <div className="pb-2 text-sm text-muted-foreground tabular-nums">
                        {total === 1
                            ? __(':count entry', { count: total.toLocaleString() })
                            : __(':count entries', { count: total.toLocaleString() })}
                    </div>
                </div>
                <Card className="gap-0 divide-y overflow-hidden py-0">
                    {files.length === 0 ? (
                        <div className="p-8 text-center text-sm text-muted-foreground">
                            {__('No log files found in the configured log directory.')}
                        </div>
                    ) : entries.length === 0 ? (
                        <div className="p-8 text-center text-sm text-muted-foreground">{__('No entries match your filters.')}</div>
                    ) : (
                        entries.map((entry, index) => <EntryRow key={`${file}-${page}-${index}`} entry={entry} />)
                    )}
                </Card>
                {pages > 1 && (
                    <div className="flex items-center justify-between text-sm text-muted-foreground">
                        <span>{__('Page :page of :pages', { page, pages })}</span>
                        <div className="flex gap-2">
                            <Button variant="outline" size="sm" disabled={page <= 1} onClick={() => visit({ ...filters, page: page - 1 })}>
                                <ChevronLeft />
                                {__('Previous')}
                            </Button>
                            <Button variant="outline" size="sm" disabled={page >= pages} onClick={() => visit({ ...filters, page: page + 1 })}>
                                {__('Next')}
                                <ChevronRight />
                            </Button>
                        </div>
                    </div>
                )}
            </div>
        </>
    );
}
