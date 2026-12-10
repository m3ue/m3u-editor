import { router } from '@inertiajs/react';
import { ArrowDown, ArrowUp, ArrowUpDown, Check, ChevronLeft, ChevronRight, Search, X } from 'lucide-react';
import { type MouseEvent, useEffect, useMemo, useRef, useState } from 'react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import { Input } from '@/components/ui/input';
import { Table as TableRoot, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type Action, type Column, type Row, type Table } from '@/wayfinder/pages';

import { ActionButton, ActionDialog, runAction } from './action-button';

type TableState = { search?: string | null; sort?: string | null; direction?: string | null; page?: number | null };

/** Reload the table's prop with a changed query (search, order, page), keeping the rest. */
function visit(table: Table, changes: TableState) {
    const query: TableState = {
        search: table.search,
        sort: table.sort?.column,
        direction: table.sort?.direction,
        page: table.pagination.page > 1 ? table.pagination.page : null,
        ...changes,
    };
    const data = Object.fromEntries(
        Object.entries(query).filter(([, value]) => value !== null && value !== undefined && value !== ''),
    );
    router.get(window.location.pathname, data, {
        preserveState: true,
        preserveScroll: true,
        replace: true,
        only: ['table'],
    });
}

/** The row action a click on the row runs: the table's, else the row's edit, else its view. */
function recordAction(table: Table, row: Row): Action | undefined {
    const names = table.record_action ? [table.record_action] : ['edit', 'view'];
    return names
        .filter((name) => row.actions.includes(name))
        .map((name) => table.row_actions.find((action) => action.name === name))
        .find((action) => action !== undefined);
}

/** A table, as `resource::Table` describes it: search, sortable columns, row and bulk actions, and pages. */
export function DataTable({ table }: { table: Table }) {
    const [selected, setSelected] = useState<string[]>([]);
    const [opened, setOpened] = useState<{ action: Action; row: Row } | null>(null);
    const keys = useMemo(() => table.rows.map((row) => row.key), [table.rows]);
    const selectable = table.bulk_actions.length > 0;
    const hasRowActions = table.row_actions.length > 0;
    const span = table.columns.length + (selectable ? 1 : 0) + (hasRowActions ? 1 : 0);

    // Rows that left the page leave the selection
    useEffect(() => setSelected((current) => current.filter((key) => keys.includes(key))), [keys]);

    const allSelected = keys.length > 0 && keys.every((key) => selected.includes(key));
    const toggleAll = (checked: boolean) => setSelected(checked ? keys : []);
    const toggle = (key: string, checked: boolean) =>
        setSelected((current) => (checked ? [...current, key] : current.filter((entry) => entry !== key)));

    const clickRow = (event: MouseEvent<HTMLTableRowElement>, row: Row, action: Action) => {
        const target = event.target as HTMLElement;
        // Not a click on the row's own controls, nor one bubbling up from a dialog's portal
        if (!event.currentTarget.contains(target) || target.closest('button, a, input, label, [role="checkbox"]')) {
            return;
        }
        const url = action.url.replace('{key}', row.key);
        if (action.link) {
            window.open(url, '_blank', 'noopener');
        } else {
            runAction(action, url, () => setOpened({ action, row }));
        }
    };

    return (
        <div className="grid gap-3">
            <div className="flex flex-wrap items-center gap-2">
                {table.searchable && <SearchBox table={table} />}
                {selected.length > 0 && (
                    <div className="ml-auto flex items-center gap-2">
                        <span className="text-sm text-muted-foreground">
                            {__(':count selected', { count: selected.length })}
                        </span>
                        {table.bulk_actions.map((action) => (
                            <ActionButton
                                key={action.name}
                                action={action}
                                keys={selected}
                                onSuccess={() => setSelected([])}
                            />
                        ))}
                    </div>
                )}
            </div>
            <div className="overflow-hidden rounded-lg border">
                <TableRoot>
                    <TableHeader>
                        <TableRow>
                            {selectable && (
                                <TableHead className="w-10">
                                    <Checkbox
                                        checked={allSelected}
                                        onCheckedChange={(checked) => toggleAll(checked === true)}
                                        aria-label={__('Select all')}
                                    />
                                </TableHead>
                            )}
                            {table.columns.map((column) => (
                                <TableHead key={column.name}>
                                    <ColumnHeader table={table} column={column} />
                                </TableHead>
                            ))}
                            {hasRowActions && <TableHead className="w-0" />}
                        </TableRow>
                    </TableHeader>
                    <TableBody>
                        {table.rows.length === 0 && (
                            <TableRow>
                                <TableCell colSpan={span} className="h-24 text-center text-muted-foreground">
                                    {__(table.empty)}
                                </TableCell>
                            </TableRow>
                        )}
                        {table.rows.map((row) => {
                            const action = recordAction(table, row);

                            return (
                                <TableRow
                                    key={row.key}
                                    data-state={selected.includes(row.key) ? 'selected' : undefined}
                                    className={cn(action && 'cursor-pointer')}
                                    onClick={action && ((event) => clickRow(event, row, action))}
                                >
                                    {selectable && (
                                        <TableCell>
                                            <Checkbox
                                                checked={selected.includes(row.key)}
                                                onCheckedChange={(checked) => toggle(row.key, checked === true)}
                                                aria-label={__('Select row')}
                                            />
                                        </TableCell>
                                    )}
                                    {table.columns.map((column) => (
                                        <TableCell key={column.name}>
                                            <Cell column={column} value={row.cells[column.name]} />
                                        </TableCell>
                                    ))}
                                    {hasRowActions && (
                                        <TableCell>
                                            <RowActions table={table} row={row} />
                                        </TableCell>
                                    )}
                                </TableRow>
                            );
                        })}
                    </TableBody>
                </TableRoot>
            </div>
            <Pagination table={table} />
            {opened && (
                <ActionDialog
                    action={opened.action}
                    url={opened.action.url.replace('{key}', opened.row.key)}
                    values={opened.row.values}
                    onClose={() => setOpened(null)}
                    onSuccess={() => setOpened(null)}
                />
            )}
        </div>
    );
}

function SearchBox({ table }: { table: Table }) {
    const [search, setSearch] = useState(table.search ?? '');
    const first = useRef(true);

    useEffect(() => {
        if (first.current) {
            first.current = false;
            return;
        }
        const timer = setTimeout(() => visit(table, { search, page: null }), 300);
        return () => clearTimeout(timer);
        // Only typing searches; a new table prop doesn't
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [search]);

    return (
        <div className="relative w-full max-w-xs">
            <Search className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground" />
            <Input
                value={search}
                onChange={(event) => setSearch(event.target.value)}
                placeholder={__('Search')}
                aria-label={__('Search')}
                className="pl-8"
            />
        </div>
    );
}

/** A column's title, which cycles its order (ascending, descending, none) when it sorts. */
function ColumnHeader({ table, column }: { table: Table; column: Column }) {
    const label = __(column.label);
    if (!column.sortable) {
        return label;
    }
    const direction = table.sort?.column === column.name ? table.sort.direction : null;
    const next =
        direction === null
            ? { sort: column.name, direction: 'asc' }
            : direction === 'asc'
              ? { sort: column.name, direction: 'desc' }
              : { sort: null, direction: null };
    const Icon = direction === 'asc' ? ArrowUp : direction === 'desc' ? ArrowDown : ArrowUpDown;

    return (
        <Button variant="ghost" size="sm" className="-ml-2" onClick={() => visit(table, { ...next, page: null })}>
            {label}
            <Icon className={direction ? '' : 'text-muted-foreground'} />
        </Button>
    );
}

function Cell({ column, value }: { column: Column; value: Row['cells'][string] | undefined }) {
    if (value === null || value === undefined || value === '' || (Array.isArray(value) && value.length === 0)) {
        return <span className="text-muted-foreground">-</span>;
    }
    switch (column.kind) {
        case 'boolean':
            return value ? (
                <Check className="size-4 text-emerald-600" />
            ) : (
                <X className="size-4 text-muted-foreground" />
            );
        case 'badge':
            return Array.isArray(value) ? (
                <div className="flex flex-wrap gap-1">
                    {value.map((item) => (
                        <Badge key={String(item)} variant="secondary">
                            {__(String(item))}
                        </Badge>
                    ))}
                </div>
            ) : (
                <Badge variant="secondary">{String(value)}</Badge>
            );
        case 'code':
            return <span className="font-mono text-xs text-muted-foreground">{String(value)}</span>;
        default:
            return String(value);
    }
}

function RowActions({ table, row }: { table: Table; row: Row }) {
    return (
        <div className="flex justify-end gap-1">
            {table.row_actions
                .filter((action) => row.actions.includes(action.name))
                .map((action) => (
                    <ActionButton key={action.name} action={action} rowKey={row.key} values={row.values} />
                ))}
        </div>
    );
}

function Pagination({ table }: { table: Table }) {
    const { page, per_page, total, last_page } = table.pagination;
    if (total === 0) {
        return null;
    }
    const from = (page - 1) * per_page + 1;
    const to = Math.min(page * per_page, total);

    return (
        <div className="flex items-center justify-between gap-2 text-sm text-muted-foreground">
            <span>{__('Showing :from to :to of :total results', { from, to, total })}</span>
            {last_page > 1 && (
                <div className="flex items-center gap-1">
                    <Button
                        variant="outline"
                        size="icon-sm"
                        disabled={page <= 1}
                        onClick={() => visit(table, { page: page - 1 })}
                        aria-label={__('Previous')}
                    >
                        <ChevronLeft />
                    </Button>
                    <span className="px-2 tabular-nums">{__('Page :page of :pages', { page, pages: last_page })}</span>
                    <Button
                        variant="outline"
                        size="icon-sm"
                        disabled={page >= last_page}
                        onClick={() => visit(table, { page: page + 1 })}
                        aria-label={__('Next')}
                    >
                        <ChevronRight />
                    </Button>
                </div>
            )}
        </div>
    );
}
