import { ArrowDown, ArrowUp, ArrowUpDown, ChevronLeft, ChevronRight, Search, SquarePen, X } from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import {
    Dialog,
    DialogContent,
    DialogDescription,
    DialogFooter,
    DialogHeader,
    DialogTitle,
} from '@/components/ui/dialog';
import { InputGroup, InputGroupAddon, InputGroupInput } from '@/components/ui/input-group';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Spinner } from '@/components/ui/spinner';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table';
import { fetchJson } from '@/lib/http';
import { __ } from '@/lib/i18n';
import { type TableSelectColumn } from '@/wayfinder/pages';

type Row = { value: string; label: string; cells: Record<string, string> };
type Page = { rows: Row[]; total: number };
type Show = 'all' | 'only' | 'not';

const PER_PAGE = [15, 25, 50, 100];

/**
 * Values picked from a table in a dialog (Filament's `ModalTableSelect`), for lists too long for
 * a dropdown: the picked ones as badges, and a button that opens the table, searched, sorted,
 * filtered by what's picked and paged on the server. Picks in the dialog apply on "Confirm
 * selection".
 */
export function TableSelect({
    id,
    url,
    columns,
    labels,
    button,
    heading,
    value,
    onChange,
    summary,
}: {
    id: string;
    url: string;
    columns: TableSelectColumn[];
    labels: Record<string, string>;
    button: string;
    heading: string;
    value: string[];
    onChange: (value: string[]) => void;
    /** Draws one full-width button reading this summary of the picks, in place of their badges. */
    summary?: (count: number) => string;
}) {
    const [open, setOpen] = useState(false);
    // The labels of values seen in the table, for the badges of ones picked there
    const [known, setKnown] = useState<Record<string, string>>(labels);
    const labelOf = (item: string) => known[item] ?? labels[item] ?? item;

    return (
        <div className="grid gap-2">
            {summary ? (
                <Button
                    id={id}
                    type="button"
                    variant="outline"
                    className="w-full"
                    title={value.map(labelOf).join(', ')}
                    onClick={() => setOpen(true)}
                >
                    {value.length > 0 ? summary(value.length) : __(button)}
                    <SquarePen />
                </Button>
            ) : null}
            {!summary && value.length > 0 && (
                <div className="flex max-h-40 flex-wrap gap-1 overflow-y-auto">
                    {value.map((item) => (
                        <Badge key={item} variant="secondary" className="gap-1">
                            {labelOf(item)}
                            <button
                                type="button"
                                aria-label={`${__('Remove')} ${labelOf(item)}`}
                                className="rounded-sm opacity-70 hover:opacity-100"
                                onClick={() => onChange(value.filter((picked) => picked !== item))}
                            >
                                <X className="size-3" />
                            </button>
                        </Badge>
                    ))}
                </div>
            )}
            {!summary && (
                <Button id={id} type="button" variant="outline" className="w-fit" onClick={() => setOpen(true)}>
                    {__(button)}
                    {value.length > 0 && <Badge variant="secondary">{value.length.toLocaleString()}</Badge>}
                </Button>
            )}
            {open && (
                <TableSelectDialog
                    url={url}
                    columns={columns}
                    heading={heading}
                    initial={value}
                    labelOf={labelOf}
                    onClose={() => setOpen(false)}
                    onConfirm={(picked, seen) => {
                        setKnown((current) => ({ ...current, ...seen }));
                        onChange(picked);
                        setOpen(false);
                    }}
                />
            )}
        </div>
    );
}

function TableSelectDialog({
    url,
    columns,
    heading,
    initial,
    labelOf,
    onClose,
    onConfirm,
}: {
    url: string;
    columns: TableSelectColumn[];
    heading: string;
    initial: string[];
    labelOf: (value: string) => string;
    onClose: () => void;
    onConfirm: (picked: string[], seen: Record<string, string>) => void;
}) {
    const [picked, setPicked] = useState<string[]>(initial);
    const [seen, setSeen] = useState<Record<string, string>>({});
    const [search, setSearch] = useState('');
    const [term, setTerm] = useState('');
    const [sort, setSort] = useState<{ column: string; descending: boolean } | null>(null);
    const [show, setShow] = useState<Show>('all');
    const [page, setPage] = useState(1);
    const [perPage, setPerPage] = useState(PER_PAGE[0]);
    const [data, setData] = useState<Page | null>(null);
    const [loading, setLoading] = useState(false);
    const pickedSet = useMemo(() => new Set(picked), [picked]);

    // Search once typing pauses, from the first page
    useEffect(() => {
        const timer = setTimeout(() => {
            setTerm(search);
            setPage(1);
        }, 300);
        return () => clearTimeout(timer);
    }, [search]);

    // The filter by what's picked follows the picks only when it's changed or the page turns,
    // so a row unchecked under "Selected only" stays until then
    const pickedForQuery = show === 'all' ? [] : picked;

    useEffect(() => {
        let current = true;
        setLoading(true);
        void (async () => {
            const response = await fetchJson(url, {
                method: 'POST',
                body: JSON.stringify({
                    search: term,
                    sort: sort?.column ?? null,
                    descending: sort?.descending ?? false,
                    page,
                    per_page: perPage,
                    picked: pickedForQuery,
                    show,
                }),
            });
            const body = response.ok ? ((await response.json()) as Page) : { rows: [], total: 0 };
            if (current) {
                setData(body);
                setSeen((known) => ({ ...known, ...Object.fromEntries(body.rows.map((row) => [row.value, row.label])) }));
                setLoading(false);
            }
        })();
        return () => {
            current = false;
        };
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [url, term, sort, show, page, perPage]);

    const rows = data?.rows ?? [];
    const total = data?.total ?? 0;
    const lastPage = Math.max(1, Math.ceil(total / perPage));
    const pageValues = rows.map((row) => row.value);
    const allOnPage = pageValues.length > 0 && pageValues.every((item) => pickedSet.has(item));
    const someOnPage = pageValues.some((item) => pickedSet.has(item));

    const toggle = (item: string) =>
        setPicked((current) => (current.includes(item) ? current.filter((value) => value !== item) : [...current, item]));
    const togglePage = () =>
        setPicked((current) =>
            allOnPage
                ? current.filter((item) => !pageValues.includes(item))
                : [...current, ...pageValues.filter((item) => !current.includes(item))],
        );
    const sortBy = (column: string) => {
        setSort((current) =>
            current?.column !== column
                ? { column, descending: false }
                : current.descending
                  ? null
                  : { column, descending: true },
        );
        setPage(1);
    };

    return (
        <Dialog open onOpenChange={(next) => !next && onClose()}>
            <DialogContent className="flex max-h-[90svh] flex-col gap-4 sm:max-w-3xl">
                <DialogHeader>
                    <DialogTitle>{__(heading)}</DialogTitle>
                    <DialogDescription>
                        {__(':count selected', { count: picked.length.toLocaleString() })}
                    </DialogDescription>
                </DialogHeader>
                <div className="flex flex-wrap items-center gap-2">
                    <InputGroup className="min-w-48 flex-1">
                        <InputGroupAddon>
                            <Search />
                        </InputGroupAddon>
                        <InputGroupInput
                            value={search}
                            placeholder={__('Search')}
                            onChange={(event) => setSearch(event.target.value)}
                            autoFocus
                        />
                        {loading && (
                            <InputGroupAddon align="inline-end">
                                <Spinner />
                            </InputGroupAddon>
                        )}
                    </InputGroup>
                    <Select
                        value={show}
                        onValueChange={(next) => {
                            setShow(next as Show);
                            setPage(1);
                        }}
                    >
                        <SelectTrigger className="w-44">
                            <SelectValue />
                        </SelectTrigger>
                        <SelectContent>
                            <SelectItem value="all">{__('All')}</SelectItem>
                            <SelectItem value="only">{__('Selected only')}</SelectItem>
                            <SelectItem value="not">{__('Unselected only')}</SelectItem>
                        </SelectContent>
                    </Select>
                </div>
                <div className="flex min-h-0 flex-1 flex-col overflow-hidden rounded-md border bg-card">
                    {/* The table's own container scrolls, so the header can stick to it. */}
                    <Table containerClassName="min-h-0 flex-1 overflow-auto">
                        <TableHeader className="sticky top-0 z-10 bg-table-header shadow-[inset_0_-1px_0_var(--border)] [&_tr]:border-b-0">
                            <TableRow className="hover:bg-transparent">
                                <TableHead className="w-10">
                                    <Checkbox
                                        aria-label={__('Select all')}
                                        checked={allOnPage ? true : someOnPage ? 'indeterminate' : false}
                                        disabled={rows.length === 0}
                                        onCheckedChange={togglePage}
                                    />
                                </TableHead>
                                {columns.map((column) => (
                                    <TableHead key={column.name}>
                                        {column.sortable ? (
                                            <Button
                                                type="button"
                                                variant="ghost"
                                                size="sm"
                                                className="-ml-2 h-8"
                                                onClick={() => sortBy(column.name)}
                                            >
                                                {__(column.label)}
                                                {sort?.column !== column.name ? (
                                                    <ArrowUpDown className="opacity-50" />
                                                ) : sort.descending ? (
                                                    <ArrowDown />
                                                ) : (
                                                    <ArrowUp />
                                                )}
                                            </Button>
                                        ) : (
                                            __(column.label)
                                        )}
                                    </TableHead>
                                ))}
                            </TableRow>
                        </TableHeader>
                        <TableBody>
                            {rows.map((row, index) => (
                                <TableRow
                                    key={`${row.value}-${index}`}
                                    data-state={pickedSet.has(row.value) ? 'selected' : undefined}
                                    className="cursor-pointer"
                                    onClick={() => toggle(row.value)}
                                >
                                    <TableCell onClick={(event) => event.stopPropagation()}>
                                        <Checkbox
                                            aria-label={row.label}
                                            checked={pickedSet.has(row.value)}
                                            onCheckedChange={() => toggle(row.value)}
                                        />
                                    </TableCell>
                                    {columns.map((column) => (
                                        <TableCell key={column.name} className="whitespace-normal">
                                            {row.cells[column.name] ?? ''}
                                        </TableCell>
                                    ))}
                                </TableRow>
                            ))}
                            {!loading && rows.length === 0 && (
                                <TableRow className="hover:bg-transparent">
                                    <TableCell
                                        colSpan={columns.length + 1}
                                        className="py-8 text-center text-muted-foreground"
                                    >
                                        {__('No results found')}
                                    </TableCell>
                                </TableRow>
                            )}
                        </TableBody>
                    </Table>
                </div>
                <div className="flex flex-wrap items-center justify-between gap-2 text-sm text-muted-foreground">
                    <span>
                        {total > 0
                            ? __('Showing :from to :to of :total results', {
                                  from: ((page - 1) * perPage + 1).toLocaleString(),
                                  to: Math.min(page * perPage, total).toLocaleString(),
                                  total: total.toLocaleString(),
                              })
                            : null}
                    </span>
                    <div className="flex items-center gap-2">
                        <Select
                            value={String(perPage)}
                            onValueChange={(next) => {
                                setPerPage(Number(next));
                                setPage(1);
                            }}
                        >
                            <SelectTrigger size="sm" className="w-20" aria-label={__('Per page')}>
                                <SelectValue />
                            </SelectTrigger>
                            <SelectContent>
                                {PER_PAGE.map((size) => (
                                    <SelectItem key={size} value={String(size)}>
                                        {size}
                                    </SelectItem>
                                ))}
                            </SelectContent>
                        </Select>
                        <Button
                            type="button"
                            variant="outline"
                            size="icon-sm"
                            disabled={page <= 1}
                            onClick={() => setPage(page - 1)}
                            aria-label={__('Previous')}
                        >
                            <ChevronLeft />
                        </Button>
                        <span className="tabular-nums">{__('Page :page of :pages', { page, pages: lastPage })}</span>
                        <Button
                            type="button"
                            variant="outline"
                            size="icon-sm"
                            disabled={page >= lastPage}
                            onClick={() => setPage(page + 1)}
                            aria-label={__('Next')}
                        >
                            <ChevronRight />
                        </Button>
                    </div>
                </div>
                <DialogFooter>
                    <Button type="button" variant="outline" onClick={onClose}>
                        {__('Cancel')}
                    </Button>
                    <Button
                        type="button"
                        onClick={() =>
                            onConfirm(
                                picked,
                                Object.fromEntries(picked.map((item) => [item, seen[item] ?? labelOf(item)])),
                            )
                        }
                    >
                        {__('Confirm selection')}
                    </Button>
                </DialogFooter>
            </DialogContent>
        </Dialog>
    );
}
