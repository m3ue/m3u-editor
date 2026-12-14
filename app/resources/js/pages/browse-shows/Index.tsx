import { Head, Link, router } from '@inertiajs/react';
import {
    Check,
    CheckCircle2,
    ChevronLeft,
    ChevronRight,
    ChevronsUpDown,
    Clock,
    EllipsisVertical,
    Film,
    Info,
    ListVideo,
    Search,
    Sparkles,
    Star,
    TriangleAlert,
} from 'lucide-react';
import { createContext, useContext, useEffect, useState } from 'react';

import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import { Command, CommandEmpty, CommandGroup, CommandInput, CommandItem, CommandList } from '@/components/ui/command';
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import { Spinner } from '@/components/ui/spinner';
import { PageHeader } from '@/layouts/app-layout';
import { fetchJson } from '@/lib/http';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type BrowseState, type Choice, type PageProps, type ShowCard } from '@/wayfinder/pages';

/** Where the page's routes are: `/browse-shows`, or the playlist viewer's. */
const Base = createContext('/browse-shows');

/** A show's upcoming airing (`crate::dvr::browse::Airing`). */
type Airing = {
    id: number;
    channel_name: string | null;
    start_time_human: string | null;
    end_time_human: string | null;
    duration_human: string | null;
    season: number | null;
    episode: number | null;
    subtitle: string | null;
    description: string | null;
    is_new: boolean;
    premiere: boolean;
};

/** A show's details (`crate::dvr::browse::ShowDetail`). */
type ShowDetail = {
    title: string;
    is_new: boolean;
    premiere: boolean;
    previously_shown: boolean;
    has_series_rule: boolean;
    airings: Airing[];
};

type Filters = {
    dvr_setting_id: number | null;
    keyword: string;
    category: string;
    description_keyword: string;
    group_id: number | null;
    channel_id: number | null;
    days: number;
};

/** The search as the page's query string (empty values left out). */
function queryOf(filters: Filters, extra: Record<string, string | number> = {}): string {
    const query = new URLSearchParams();
    for (const [name, value] of Object.entries({ ...filters, ...extra })) {
        if (value !== null && value !== '' && value !== undefined) {
            query.set(name, String(value));
        }
    }
    return query.toString();
}

/** A select of the page's options, cleared back to "- Any -" when `clearable`. */
function ChoiceSelect({
    value,
    options,
    placeholder,
    disabled,
    clearable,
    onChange,
}: {
    value: string;
    options: Choice[];
    placeholder: string;
    disabled?: boolean;
    clearable?: boolean;
    onChange: (value: string) => void;
}) {
    return (
        <Select value={value === '' ? '__none' : value} onValueChange={(picked) => onChange(picked === '__none' ? '' : picked)} disabled={disabled}>
            <SelectTrigger className="w-full">
                <SelectValue placeholder={placeholder} />
            </SelectTrigger>
            <SelectContent>
                {clearable && <SelectItem value="__none">{placeholder}</SelectItem>}
                {options.map((option) => (
                    <SelectItem key={option.value} value={option.value}>
                        {option.label}
                    </SelectItem>
                ))}
            </SelectContent>
        </Select>
    );
}

/** A channel of the DVR setting's playlist, found by searching (`getSearchResultsUsing()`). */
function ChannelPicker({
    filters,
    value,
    label,
    fixed = [],
    series = false,
    placeholder,
    disabled,
    onChange,
}: {
    filters: Filters;
    value: string;
    label: string | null;
    /** Options offered before the found channels. */
    fixed?: Choice[];
    series?: boolean;
    placeholder: string;
    disabled?: boolean;
    onChange: (value: string, label: string | null) => void;
}) {
    const [open, setOpen] = useState(false);
    const [term, setTerm] = useState('');
    const [results, setResults] = useState<Choice[]>([]);
    const [loading, setLoading] = useState(false);
    const base = useContext(Base);

    useEffect(() => {
        if (!open || term.trim() === '') {
            setResults([]);
            return;
        }
        let current = true;
        setLoading(true);
        const timer = setTimeout(async () => {
            const query = queryOf(filters, { search: term, ...(series ? { series: 1 } : {}) });
            const response = await fetchJson(`${base}/channels?${query}`);
            const found = response.ok ? ((await response.json()) as Choice[]) : [];
            if (current) {
                setResults(found);
                setLoading(false);
            }
        }, 300);
        return () => {
            current = false;
            clearTimeout(timer);
        };
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [open, term, filters.dvr_setting_id, series]);

    const shown = fixed.find((option) => option.value === value)?.label ?? (value !== '' ? (label ?? `#${value}`) : null);

    return (
        <Popover open={open} onOpenChange={setOpen}>
            <PopoverTrigger asChild>
                <Button variant="outline" role="combobox" className="w-full justify-between font-normal" disabled={disabled}>
                    <span className={cn('truncate', shown === null && 'text-muted-foreground')}>{shown ?? placeholder}</span>
                    <ChevronsUpDown className="size-4 opacity-50" />
                </Button>
            </PopoverTrigger>
            <PopoverContent className="w-(--radix-popover-trigger-width) p-0" align="start">
                <Command shouldFilter={false}>
                    <CommandInput value={term} onValueChange={setTerm} placeholder={__('Start typing to search.')} />
                    <CommandList>
                        {loading && (
                            <div className="flex justify-center p-3">
                                <Spinner />
                            </div>
                        )}
                        {!loading && term.trim() !== '' && results.length === 0 && <CommandEmpty>{__('No options match your search.')}</CommandEmpty>}
                        <CommandGroup>
                            {!series && value !== '' && (
                                <CommandItem
                                    onSelect={() => {
                                        onChange('', null);
                                        setOpen(false);
                                    }}
                                >
                                    {placeholder}
                                </CommandItem>
                            )}
                            {[...fixed, ...results].map((option) => (
                                <CommandItem
                                    key={option.value}
                                    value={option.value}
                                    onSelect={() => {
                                        onChange(option.value, option.label);
                                        setOpen(false);
                                    }}
                                >
                                    <Check className={cn('size-4', option.value === value ? 'opacity-100' : 'opacity-0')} />
                                    {option.label}
                                </CommandItem>
                            ))}
                        </CommandGroup>
                    </CommandList>
                </Command>
            </PopoverContent>
        </Popover>
    );
}

/** A badge over a poster's corner. */
function PosterBadge({ className, icon: Icon, children }: { className: string; icon: typeof Star; children: string }) {
    return (
        <Badge className={cn('gap-1 shadow-sm', className)}>
            <Icon className="size-3" />
            {children}
        </Badge>
    );
}

/** A show's card: its poster (or guide icon), flags, rule badge and next airing, with its menu. */
function ShowTile({
    show,
    poster,
    postersLoaded,
    onOpen,
    onRecordNext,
    onRecordSeries,
}: {
    show: ShowCard;
    poster: string | null | undefined;
    postersLoaded: boolean;
    onOpen: () => void;
    onRecordNext: () => void;
    onRecordSeries: () => void;
}) {
    return (
        <div className="flex flex-col overflow-hidden rounded-xl border bg-card">
            <button
                type="button"
                onClick={onOpen}
                className="relative aspect-[2/3] w-full overflow-hidden bg-muted text-left focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
            >
                {poster ? (
                    <img src={poster} alt={show.title} className="absolute inset-0 size-full object-cover" loading="lazy" decoding="async" />
                ) : postersLoaded && show.epg_icon ? (
                    <img
                        src={show.epg_icon}
                        alt={show.title}
                        className="absolute inset-0 size-full object-contain p-6"
                        loading="lazy"
                        decoding="async"
                    />
                ) : postersLoaded ? (
                    <div className="absolute inset-0 flex flex-col items-center justify-center gap-2 px-3 text-center text-muted-foreground">
                        <Film className="size-10 opacity-40" />
                        <span className="text-xs leading-tight opacity-60">{show.title}</span>
                    </div>
                ) : (
                    <div className="absolute inset-0 animate-pulse bg-gradient-to-b from-muted-foreground/20 to-muted" />
                )}
                <div className="absolute top-2 right-2">
                    {show.has_series_rule ? (
                        <PosterBadge className="bg-emerald-600 text-white" icon={ListVideo}>
                            {__('Series')}
                        </PosterBadge>
                    ) : show.has_once_rule ? (
                        <PosterBadge className="bg-sky-600 text-white" icon={Clock}>
                            {__('Scheduled')}
                        </PosterBadge>
                    ) : null}
                </div>
                <div className="absolute top-2 left-2 flex flex-col items-start gap-1">
                    {show.is_new && (
                        <PosterBadge className="bg-emerald-600 text-white" icon={Sparkles}>
                            {__('New')}
                        </PosterBadge>
                    )}
                    {show.premiere && (
                        <PosterBadge className="bg-amber-500 text-white" icon={Star}>
                            {__('Premiere')}
                        </PosterBadge>
                    )}
                </div>
            </button>
            <div className="flex items-start justify-between gap-2 p-3">
                <button type="button" className="min-w-0 flex-1 text-left" onClick={onOpen}>
                    <p className="truncate text-sm font-semibold">{show.title}</p>
                    <p className="mt-0.5 text-xs text-muted-foreground">
                        <span className="font-semibold text-foreground/80">{__('Airing Next:')}</span> {show.next_air_date_human ?? '-'}
                    </p>
                </button>
                <DropdownMenu>
                    <DropdownMenuTrigger asChild>
                        <Button variant="ghost" size="icon-sm" aria-label={__('Actions')}>
                            <EllipsisVertical />
                        </Button>
                    </DropdownMenuTrigger>
                    <DropdownMenuContent align="end">
                        <DropdownMenuItem onSelect={onOpen}>{__('View Details')}</DropdownMenuItem>
                        <DropdownMenuItem onSelect={onRecordNext}>{__('Quick Record Next Airing')}</DropdownMenuItem>
                        <DropdownMenuItem onSelect={onRecordSeries}>{__('Record Series (defaults)')}</DropdownMenuItem>
                    </DropdownMenuContent>
                </DropdownMenu>
            </div>
        </div>
    );
}

type SeriesForm = {
    new_only: boolean;
    channel: string;
    channel_label: string | null;
    priority: string;
    start_amount: string;
    start_unit: string;
    start_direction: string;
    end_amount: string;
    end_unit: string;
    end_direction: string;
    keep_last: string;
};

const blankSeries: SeriesForm = {
    new_only: false,
    channel: '0',
    channel_label: null,
    priority: '50',
    start_amount: '0',
    start_unit: 'sec',
    start_direction: 'extend',
    end_amount: '0',
    end_unit: 'sec',
    end_direction: 'extend',
    keep_last: '',
};

/** `DvrPaddingFields::formatSeconds()`. */
function paddingLabel(amount: string, unit: string, direction: string): string {
    return `${direction === 'trim' ? '-' : '+'}${Number(amount) || 0}${unit === 'min' ? 'm' : 's'}`;
}

function limit(text: string, length: number): string {
    return text.length > length ? `${text.slice(0, length)}...` : text;
}

/** A padding's amount, unit and direction (`DvrPaddingFields::inputs()`). */
function PaddingInputs({ title, start, form, set }: { title: string; start: boolean; form: SeriesForm; set: (values: Partial<SeriesForm>) => void }) {
    const prefix = start ? 'start' : 'end';
    const amount = form[`${prefix}_amount`];
    const unit = form[`${prefix}_unit`];
    const direction = form[`${prefix}_direction`];
    return (
        <fieldset className="grid gap-2 rounded-lg border p-3">
            <legend className="px-1 text-sm font-medium">{title}</legend>
            <Select value={direction} onValueChange={(picked) => set({ [`${prefix}_direction`]: picked })}>
                <SelectTrigger className="w-full">
                    <SelectValue />
                </SelectTrigger>
                <SelectContent>
                    <SelectItem value="extend">{start ? __('Early') : __('Late')}</SelectItem>
                    <SelectItem value="trim">{start ? __('Late') : __('Early')}</SelectItem>
                </SelectContent>
            </Select>
            <div className="grid grid-cols-2 gap-2">
                <Input type="number" min={0} value={amount} onChange={(event) => set({ [`${prefix}_amount`]: event.target.value })} />
                <Select value={unit} onValueChange={(picked) => set({ [`${prefix}_unit`]: picked })}>
                    <SelectTrigger className="w-full">
                        <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                        <SelectItem value="sec">{__('sec')}</SelectItem>
                        <SelectItem value="min">{__('min')}</SelectItem>
                    </SelectContent>
                </Select>
            </div>
        </fieldset>
    );
}

type ShowAnswer = { show: ShowDetail | null; source_channel_id: number | null; source_channel_name: string | null };

/** The show's slide-over: its flags, upcoming airings (each recordable) and series options. */
function ShowSheet({
    title,
    filters,
    reload,
    onClose,
    record,
}: {
    title: string | null;
    filters: Filters;
    reload: number;
    onClose: () => void;
    record: (path: string, data: Record<string, unknown>) => void;
}) {
    const base = useContext(Base);
    const [answer, setAnswer] = useState<ShowAnswer | null>(null);
    const [loading, setLoading] = useState(false);
    const [series, setSeries] = useState<SeriesForm>(blankSeries);
    const set = (values: Partial<SeriesForm>) => setSeries((current) => ({ ...current, ...values }));

    useEffect(() => {
        if (title !== null) {
            setSeries(blankSeries);
        }
    }, [title]);

    useEffect(() => {
        if (title === null) {
            setAnswer(null);
            return;
        }
        let current = true;
        setLoading(true);
        fetchJson(`${base}/show?${queryOf(filters, { title })}`).then(async (response) => {
            const found = response.ok ? ((await response.json()) as ShowAnswer) : null;
            if (current) {
                setAnswer(found);
                setLoading(false);
            }
        });
        return () => {
            current = false;
        };
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [title, reload]);

    const show = answer?.show ?? null;
    const sourceName = answer?.source_channel_name ?? null;
    const originalLabel = __('From Original Source') + (sourceName ? ` - ${limit(sourceName, 20)}` : '');
    const channelHint =
        series.channel === '0'
            ? sourceName
                ? limit(sourceName, 18)
                : __('original source')
            : series.channel === '-1'
              ? __('any channel')
              : series.channel_label
                ? limit(series.channel_label, 18)
                : `${__('channel')} #${series.channel}`;
    const padded = (Number(series.start_amount) || 0) !== 0 || (Number(series.end_amount) || 0) !== 0;
    const hint = [
        channelHint,
        series.new_only ? __('new only') : null,
        series.priority !== '50' ? `P:${series.priority}` : null,
        padded
            ? `${paddingLabel(series.start_amount, series.start_unit, series.start_direction)}/${paddingLabel(series.end_amount, series.end_unit, series.end_direction)}`
            : null,
        series.keep_last ? `${__('keep')} ${series.keep_last}` : null,
    ]
        .filter(Boolean)
        .join(' · ');

    return (
        <Sheet open={title !== null} onOpenChange={(open) => !open && onClose()}>
            <SheetContent className="w-full gap-0 overflow-y-auto sm:max-w-2xl">
                <SheetHeader>
                    <SheetTitle>{title}</SheetTitle>
                    <SheetDescription className="sr-only">{__('Upcoming Airings')}</SheetDescription>
                </SheetHeader>
                <div className="grid gap-5 px-4 pb-6">
                    {loading && !show ? (
                        <div className="flex justify-center py-12">
                            <Spinner className="size-5" />
                        </div>
                    ) : !show ? (
                        <div className="flex flex-col items-center justify-center py-12 text-center text-muted-foreground">
                            <Info className="mb-3 size-12 opacity-40" />
                            <p className="text-sm">{__('Show details unavailable.')}</p>
                        </div>
                    ) : (
                        <>
                            {(show.is_new || show.premiere || show.previously_shown) && (
                                <div className="flex flex-wrap gap-1.5">
                                    {show.is_new && <Badge className="bg-emerald-600 text-white">{__('New')}</Badge>}
                                    {show.premiere && <Badge className="bg-amber-500 text-white">{__('Premiere')}</Badge>}
                                    {show.previously_shown && <Badge variant="secondary">{__('Previously Shown')}</Badge>}
                                </div>
                            )}
                            {show.airings.length > 0 && (
                                <div className="grid gap-2">
                                    <h3 className="text-sm font-semibold">{__('Upcoming Airings')}</h3>
                                    {show.airings.map((airing) => {
                                        const numbered = airing.season !== null || airing.episode !== null;
                                        const pad = (value: number | null) => (value === null ? '?' : String(value).padStart(2, '0'));
                                        return (
                                            <div key={airing.id} className="overflow-hidden rounded-lg border bg-muted/40">
                                                <div className="grid gap-1 p-3 pb-2">
                                                    {numbered && (
                                                        <Badge variant="outline" className="font-mono">
                                                            S{pad(airing.season)}E{pad(airing.episode)}
                                                        </Badge>
                                                    )}
                                                    {airing.subtitle ? (
                                                        <p className="text-sm leading-snug font-semibold">{airing.subtitle}</p>
                                                    ) : (
                                                        !numbered && <p className="text-sm leading-snug font-semibold">{show.title}</p>
                                                    )}
                                                    {(airing.is_new || airing.premiere) && (
                                                        <div className="flex gap-1.5">
                                                            {airing.is_new && <Badge className="bg-emerald-600 text-white">{__('New')}</Badge>}
                                                            {airing.premiere && <Badge className="bg-amber-500 text-white">{__('Premiere')}</Badge>}
                                                        </div>
                                                    )}
                                                    {airing.description && <p className="text-xs text-muted-foreground">{airing.description}</p>}
                                                </div>
                                                <div className="flex items-center justify-between gap-3 border-t bg-background/50 px-3 py-2">
                                                    <div className="flex min-w-0 items-center gap-1.5 text-xs text-muted-foreground">
                                                        <span className="truncate font-medium text-foreground/80">{airing.channel_name}</span>
                                                        <span aria-hidden="true">&middot;</span>
                                                        <span className="shrink-0">
                                                            {airing.start_time_human}
                                                            {airing.end_time_human && ` -${airing.end_time_human}`}
                                                            {airing.duration_human && ` (${airing.duration_human})`}
                                                        </span>
                                                    </div>
                                                    <Button
                                                        size="xs"
                                                        variant="outline"
                                                        onClick={() => record('record-once', { programme_id: airing.id })}
                                                    >
                                                        {__('Record')}
                                                    </Button>
                                                </div>
                                            </div>
                                        );
                                    })}
                                </div>
                            )}
                            <div className="grid gap-3">
                                <h3 className="text-sm font-semibold">{__('Record Series')}</h3>
                                {show.has_series_rule ? (
                                    <div className="flex items-center gap-2 rounded-lg border border-emerald-200 bg-emerald-50 p-3 text-sm text-emerald-800 dark:border-emerald-800 dark:bg-emerald-900/20 dark:text-emerald-200">
                                        <CheckCircle2 className="size-4 shrink-0" />
                                        {__('Series rule already exists for this show.')}
                                    </div>
                                ) : (
                                    <Button className="w-full" onClick={() => record('record-series', { title: show.title, defaults: true })}>
                                        {__('Record Series (defaults)')}
                                    </Button>
                                )}
                                <Collapsible className="rounded-lg border">
                                    <CollapsibleTrigger className="group flex w-full items-center justify-between gap-2 p-3 text-left">
                                        <div className="min-w-0">
                                            <p className="text-sm font-medium">{__('Advanced options')}</p>
                                            <p className="truncate text-xs text-muted-foreground">{hint}</p>
                                        </div>
                                        <ChevronRight className="size-4 shrink-0 transition-transform group-data-[state=open]:rotate-90" />
                                    </CollapsibleTrigger>
                                    <CollapsibleContent className="grid gap-4 border-t p-3">
                                        <div className="grid gap-4 sm:grid-cols-2">
                                            <div className="grid gap-1.5">
                                                <Label>{__('New episodes only')}</Label>
                                                <Select
                                                    value={series.new_only ? '1' : '0'}
                                                    onValueChange={(picked) => set({ new_only: picked === '1' })}
                                                >
                                                    <SelectTrigger className="w-full">
                                                        <SelectValue />
                                                    </SelectTrigger>
                                                    <SelectContent>
                                                        <SelectItem value="0">{__('No')}</SelectItem>
                                                        <SelectItem value="1">{__('Yes')}</SelectItem>
                                                    </SelectContent>
                                                </Select>
                                            </div>
                                            <div className="grid gap-1.5">
                                                <Label>{__('Channel')}</Label>
                                                <ChannelPicker
                                                    filters={filters}
                                                    series
                                                    value={series.channel}
                                                    label={series.channel_label}
                                                    fixed={[
                                                        { value: '0', label: originalLabel, description: null, icon: null },
                                                        { value: '-1', label: __('Any channel'), description: null, icon: null },
                                                    ]}
                                                    placeholder={originalLabel}
                                                    onChange={(value, label) =>
                                                        set({ channel: value, channel_label: Number(value) > 0 ? label : null })
                                                    }
                                                />
                                            </div>
                                            <div className="grid gap-1.5">
                                                <Label>{__('Priority')}</Label>
                                                <Input
                                                    type="number"
                                                    min={1}
                                                    max={99}
                                                    value={series.priority}
                                                    onChange={(event) => set({ priority: event.target.value })}
                                                />
                                            </div>
                                            <div className="grid gap-1.5">
                                                <Label>{__('Keep last N recordings')}</Label>
                                                <Input
                                                    type="number"
                                                    min={1}
                                                    placeholder={__('All recordings')}
                                                    value={series.keep_last}
                                                    onChange={(event) => set({ keep_last: event.target.value })}
                                                />
                                            </div>
                                            <PaddingInputs title={__('Start Padding')} start form={series} set={set} />
                                            <PaddingInputs title={__('End Padding')} start={false} form={series} set={set} />
                                        </div>
                                        <div>
                                            <Button
                                                onClick={() =>
                                                    record('record-series', {
                                                        title: show.title,
                                                        new_only: series.new_only,
                                                        channel: Number(series.channel),
                                                        priority: series.priority === '' ? null : Number(series.priority),
                                                        start_amount: Number(series.start_amount) || 0,
                                                        start_unit: series.start_unit,
                                                        start_direction: series.start_direction,
                                                        end_amount: Number(series.end_amount) || 0,
                                                        end_unit: series.end_unit,
                                                        end_direction: series.end_direction,
                                                        keep_last: series.keep_last === '' ? null : Number(series.keep_last),
                                                    })
                                                }
                                            >
                                                {__('Save Series Rule')}
                                            </Button>
                                        </div>
                                    </CollapsibleContent>
                                </Collapsible>
                            </div>
                        </>
                    )}
                </div>
            </SheetContent>
        </Sheet>
    );
}

/** Prev, the page numbers around the current one, and Next. */
function Pager({ page, pages, onPage }: { page: number; pages: number; onPage: (page: number) => void }) {
    const start = Math.max(1, page - 2);
    const end = Math.min(pages, page + 2);
    const numbers = Array.from({ length: end - start + 1 }, (_, index) => start + index);
    return (
        <div className="flex flex-wrap items-center justify-between gap-3">
            <span className="text-sm text-muted-foreground">{__('Page :page of :total', { page, total: pages })}</span>
            <div className="flex flex-wrap items-center gap-1">
                <Button variant="outline" size="sm" disabled={page <= 1} onClick={() => onPage(page - 1)}>
                    <ChevronLeft />
                    {__('Prev')}
                </Button>
                {start > 1 && (
                    <>
                        <Button variant="outline" size="sm" onClick={() => onPage(1)}>
                            1
                        </Button>
                        {start > 2 && <span className="px-1 text-muted-foreground">...</span>}
                    </>
                )}
                {numbers.map((number) => (
                    <Button key={number} variant={number === page ? 'default' : 'outline'} size="sm" onClick={() => onPage(number)}>
                        {number}
                    </Button>
                ))}
                {end < pages && (
                    <>
                        {end < pages - 1 && <span className="px-1 text-muted-foreground">...</span>}
                        <Button variant="outline" size="sm" onClick={() => onPage(pages)}>
                            {pages}
                        </Button>
                    </>
                )}
                <Button variant="outline" size="sm" disabled={page >= pages} onClick={() => onPage(page + 1)}>
                    {__('Next')}
                    <ChevronRight />
                </Button>
            </div>
        </div>
    );
}

/** Browse Shows (`BrowseShows`): the guide's upcoming shows, searched, with recording rules made from them. */
export default function Index({ browse }: PageProps<'browse-shows/Index'>) {
    return (
        <>
            <Head title={__('Browse Shows')} />
            <PageHeader title={__('Browse Shows')} />
            <div className="p-4">
                <BrowseShows state={browse} />
            </div>
        </>
    );
}

/** The page's search, shows and show sheet, for the main UI's page and the playlist viewer's. */
export function BrowseShows({ state: props }: { state: BrowseState }) {
    const { base, fixed_setting, settings, groups, channel_label, searched, page, shows, total, pages, timezone_not_set } = props;
    const current: Filters = {
        dvr_setting_id: props.dvr_setting_id,
        keyword: props.keyword,
        category: props.category,
        description_keyword: props.description_keyword,
        group_id: props.group_id,
        channel_id: props.channel_id,
        days: props.days,
    };
    const [filters, setFilters] = useState<Filters>(current);
    const [channelLabel, setChannelLabel] = useState<string | null>(channel_label);
    const [searching, setSearching] = useState(false);
    const [posters, setPosters] = useState<Record<string, string | null>>({});
    const [postersLoaded, setPostersLoaded] = useState(false);
    const [opened, setOpened] = useState<string | null>(null);
    const [reload, setReload] = useState(0);
    const set = (values: Partial<Filters>) => setFilters((before) => ({ ...before, ...values }));
    const titles = shows.map((show) => show.title).join('\n');

    // `loadPosters()`: after the grid renders
    useEffect(() => {
        if (shows.length === 0) {
            setPostersLoaded(true);
            return;
        }
        let live = true;
        setPostersLoaded(false);
        fetchJson(`${base}/posters`, { method: 'POST', body: JSON.stringify({ titles: shows.map((show) => show.title) }) }).then(async (response) => {
            const found = response.ok ? ((await response.json()) as Record<string, string | null>) : {};
            if (live) {
                setPosters(found);
                setPostersLoaded(true);
            }
        });
        return () => {
            live = false;
        };
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [titles]);

    const visit = (search: Filters, toPage: number) => {
        router.get(`${base}?${queryOf(search, { searched: 1, page: toPage })}`, undefined, {
            preserveState: true,
            preserveScroll: toPage === page,
            onStart: () => setSearching(true),
            onFinish: () => setSearching(false),
        });
    };

    // The record actions post with the page's own search, so the shows (and their badges) reload
    const record = (path: string, data: Record<string, unknown>) => {
        const query = queryOf(current, searched ? { searched: 1, page } : {});
        router.post(`${base}/${path}?${query}`, data as never, {
            preserveState: true,
            preserveScroll: true,
            onSuccess: () => setReload((count) => count + 1),
        });
    };

    const from = total === 0 ? 0 : (page - 1) * 20 + 1;
    const to = Math.min(page * 20, total);

    return (
        <Base.Provider value={base}>
            <div className="grid gap-4">
                {timezone_not_set && (
                    <Alert className="border-amber-300 bg-amber-50 text-amber-900 dark:border-amber-800 dark:bg-amber-950/40 dark:text-amber-100">
                        <TriangleAlert />
                        <AlertTitle>{__('Timezone not configured')}</AlertTitle>
                        <AlertDescription>
                            <p>
                                {__('Air times are shown in UTC. To see times in your local timezone,')}{' '}
                                <Link href="/settings/general" className="font-medium underline">
                                    {__('set your timezone in Preferences')}
                                </Link>
                            </p>
                        </AlertDescription>
                    </Alert>
                )}
                <Alert>
                    <Search />
                    <AlertDescription>
                        {__(
                            'Search your EPG guide to find shows and movies, then create recording rules to capture them automatically. Schedule a single airing or set up a series rule to record every episode as it airs.',
                        )}
                    </AlertDescription>
                </Alert>
                <form
                    className="grid gap-4 rounded-xl border bg-card p-4"
                    onSubmit={(event) => {
                        event.preventDefault();
                        visit(filters, 1);
                    }}
                >
                    <div className="grid gap-4 sm:grid-cols-2 lg:grid-cols-3">
                        {!fixed_setting && (
                            <div className="grid gap-1.5">
                                <Label>{__('DVR Setting (Playlist)')}</Label>
                                <ChoiceSelect
                                    value={filters.dvr_setting_id === null ? '' : String(filters.dvr_setting_id)}
                                    options={settings}
                                    placeholder={__('No DVR settings configured')}
                                    onChange={(picked) => {
                                        // A new setting: its own groups and channels
                                        set({ dvr_setting_id: picked === '' ? null : Number(picked), group_id: null, channel_id: null });
                                        setChannelLabel(null);
                                        router.reload({ data: { dvr_setting_id: picked }, only: ['browse'] });
                                    }}
                                />
                            </div>
                        )}
                        <div className="grid gap-1.5">
                            <Label htmlFor="keyword">{__('Title Keyword')}</Label>
                            <Input
                                id="keyword"
                                value={filters.keyword}
                                placeholder={__('e.g. Breaking Bad')}
                                onChange={(event) => set({ keyword: event.target.value })}
                            />
                        </div>
                        <div className="grid gap-1.5">
                            <Label htmlFor="category">{__('Category')}</Label>
                            <Input
                                id="category"
                                value={filters.category}
                                placeholder={__('e.g. Drama')}
                                onChange={(event) => set({ category: event.target.value })}
                            />
                        </div>
                        <div className="grid gap-1.5">
                            <Label htmlFor="description_keyword">{__('Description Keyword')}</Label>
                            <Input
                                id="description_keyword"
                                value={filters.description_keyword}
                                placeholder={__('e.g. detective')}
                                onChange={(event) => set({ description_keyword: event.target.value })}
                            />
                        </div>
                        <div className="grid gap-1.5">
                            <Label>{__('Group')}</Label>
                            <ChoiceSelect
                                value={filters.group_id === null ? '' : String(filters.group_id)}
                                options={groups}
                                placeholder={__('- Any -')}
                                clearable
                                disabled={filters.dvr_setting_id === null}
                                onChange={(picked) => set({ group_id: picked === '' ? null : Number(picked) })}
                            />
                        </div>
                        <div className="grid gap-1.5">
                            <Label>{__('Channel')}</Label>
                            <ChannelPicker
                                filters={filters}
                                value={filters.channel_id === null ? '' : String(filters.channel_id)}
                                label={channelLabel}
                                placeholder={__('- Any -')}
                                disabled={filters.dvr_setting_id === null}
                                onChange={(value, label) => {
                                    set({ channel_id: value === '' ? null : Number(value) });
                                    setChannelLabel(label);
                                }}
                            />
                        </div>
                        <div className="grid gap-1.5">
                            <Label>{__('Look-ahead Window')}</Label>
                            <ChoiceSelect
                                value={String(filters.days)}
                                options={[
                                    { value: '7', label: __('7 days'), description: null, icon: null },
                                    { value: '14', label: __('14 days'), description: null, icon: null },
                                    { value: '30', label: __('30 days'), description: null, icon: null },
                                ]}
                                placeholder={__('14 days')}
                                onChange={(picked) => set({ days: Number(picked) || 14 })}
                            />
                        </div>
                    </div>
                    <div>
                        <Button type="submit" disabled={searching}>
                            {searching ? <Spinner /> : <Search />}
                            {__('Search')}
                        </Button>
                    </div>
                </form>

                {searching && (
                    <div className="flex items-center gap-2 text-sm text-muted-foreground">
                        <Spinner className="size-5" />
                        {__('Loading results...')}
                    </div>
                )}

                {searched &&
                    (shows.length === 0 ? (
                        <div className="rounded-xl border bg-card p-8 text-center text-sm text-muted-foreground">
                            {__('No EPG programmes matched your search in the selected window.')}
                        </div>
                    ) : (
                        <>
                            <div className="flex flex-wrap items-center justify-between gap-3">
                                <span className="text-sm text-muted-foreground">{__(':from-:to of :total shows', { from, to, total })}</span>
                            </div>
                            <div className="grid grid-cols-2 gap-4 sm:grid-cols-3 lg:grid-cols-4">
                                {shows.map((show) => (
                                    <ShowTile
                                        key={show.title}
                                        show={show}
                                        poster={posters[show.title]}
                                        postersLoaded={postersLoaded}
                                        onOpen={() => setOpened(show.title)}
                                        onRecordNext={() => record('record-next', { title: show.title })}
                                        onRecordSeries={() => record('record-series', { title: show.title, defaults: true })}
                                    />
                                ))}
                            </div>
                            {pages > 1 && <Pager page={page} pages={pages} onPage={(next) => visit(current, next)} />}
                        </>
                    ))}
            </div>
            <ShowSheet title={opened} filters={current} reload={reload} onClose={() => setOpened(null)} record={record} />
        </Base.Provider>
    );
}
