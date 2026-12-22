import { router } from '@inertiajs/react';
import {
    ArrowDown,
    ArrowUp,
    ArrowUpDown,
    Check,
    ChevronLeft,
    ChevronRight,
    ExternalLink,
    GripVertical,
    Info,
    ListFilter,
    Search,
    X,
} from 'lucide-react';
import { type DragEvent, type MouseEvent, useEffect, useMemo, useRef, useState } from 'react';

import { DatePicker } from '@/components/date-picker';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import { Input } from '@/components/ui/input';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Switch } from '@/components/ui/switch';
import { Table as TableRoot, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table';
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { useIsMobile } from '@/hooks/use-mobile';
import { __ } from '@/lib/i18n';
import { placeholderUrl } from '@/lib/image-fallback';
import { cn } from '@/lib/utils';
import { type Action, type Column, type Row, type Table, type TableFilter, type Tone } from '@/wayfinder/pages';

import { ActionButton, ActionDialog, ActionMenu, HeaderActions, menuSections, opensElsewhere, runAction } from './action-button';
import { GroupModal } from './action-modal';
import { BulkActions } from './bulk-actions';
import { type RowSelection, tableQuery } from './selection';
import { ColumnManager, useTableColumns } from './column-manager';
import { icons } from './icons';

type TableState = {
    search?: string | null;
    sort?: string | null;
    direction?: string | null;
    page?: number | null;
    [filter: string]: string | number | null | undefined;
};

/**
 * A table among others on its page: its prop's name, which also prefixes its query values
 * (`{name}_page`), so each keeps its own search, order and page.
 */
type NamedTable = Table & { name?: string };

/** The prop the table is, which a reload asks for. */
function propName(table: Table): string {
    return (table as NamedTable).name ?? 'table';
}

/** Reload the table's prop with a changed query (search, order, page, filters), keeping the rest. */
function visit(table: Table, changes: TableState) {
    const name = (table as NamedTable).name;
    const query: TableState = {
        ...Object.fromEntries(table.filters.map((filter) => [filter.name, filter.value])),
        activeTab: table.active_tab,
        search: table.search,
        sort: table.sort?.column,
        direction: table.sort?.direction,
        page: table.pagination.page > 1 ? table.pagination.page : null,
        ...changes,
    };
    const kept = Object.entries(query).filter(([, value]) => value !== null && value !== undefined && value !== '');
    let data: Record<string, string | number | null | undefined> = Object.fromEntries(kept);
    if (name) {
        // The page's other values (its other tables' included) stay; this table's are replaced
        const prefix = `${name}_`;
        const others = [...new URLSearchParams(window.location.search).entries()].filter(([key]) => !key.startsWith(prefix));
        data = { ...Object.fromEntries(others), ...Object.fromEntries(kept.map(([key, value]) => [prefix + key, value])) };
    }
    router.get(window.location.pathname, data, {
        preserveState: true,
        preserveScroll: true,
        replace: true,
        only: [propName(table)],
    });
}

/** Where a row action goes for the row: the row's own URL for it, else the action's with the row's key. */
function actionUrl(action: Action, row: Row): string {
    return row.urls[action.name] ?? action.url.replace('{key}', row.key);
}

/** The action as this row draws it (`Row::action`), else the table's. */
function forRow(row: Row, action: Action): Action {
    return row.overrides[action.name] ?? action;
}

/** Whether the row offers the action (a group, when it offers any of its actions). */
function offers(row: Row, action: Action): boolean {
    return action.children.length > 0 ? action.children.some((child) => row.actions.includes(child.name)) : row.actions.includes(action.name);
}

/** Reloads the rows every `table.poll` seconds while the page is in view (Filament's `poll()`). */
function usePolling(table: Table, also: string[]) {
    const extra = also.join(',');
    useEffect(() => {
        if (!table.poll) {
            return;
        }
        const timer = setInterval(() => {
            if (document.visibilityState === 'visible') {
                router.reload({ only: [propName(table), ...also] });
            }
        }, table.poll * 1000);
        return () => clearInterval(timer);
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [table.poll, extra]);
}

/** The row action a click on the row runs: the table's, else the row's view page, else its edit. */
function recordAction(table: Table, row: Row): Action | undefined {
    const names = table.record_action ? [table.record_action] : ['view', 'edit'];
    // An action inside a menu counts too (the row names its menu's actions)
    const actions = table.row_actions.flatMap((action) => {
        const drawn = forRow(row, action);
        return [drawn, ...drawn.children.map((child) => forRow(row, child))];
    });
    return names
        .filter((name) => row.actions.includes(name))
        .map((name) => actions.find((action) => action.name === name))
        .find((action) => action !== undefined);
}

/** What a row dragged out of a table carries: its key. */
const ROW_TYPE = 'application/x-m3ue-row';
/** What a row dragged to a new place in its own table carries (not a drop on another table). */
const SORT_TYPE = 'application/x-m3ue-sort';

type DataTableProps = {
    table: Table;
    /** The table's prop, when the page has several tables; it prefixes the table's query values. */
    name?: string;
    /**
     * Where a drag reorder posts (Filament's `reorderable()`): a Sort button turns on the rows'
     * handles (but a row's that isn't `sortable`), going back to the table's own order first when a
     * column sorts it, and a drop posts the page's keys as `order`, in their new order.
     */
    reorder?: string;
    /** The rows can be dragged out to another table's `drop`, by their handles. */
    dragOut?: boolean;
    /** The rows take another table's dragged row: its key posted as `key` to this URL, with `{key}` the row's. */
    drop?: string;
    /**
     * Draws the table's own header actions in its toolbar: a record's related table (Filament's
     * relation manager header actions, such as Attach or Create). A list page puts its table's in
     * the page header instead.
     */
    headerActions?: boolean;
    /** Other page props the table's poll reloads with its rows (the stat cards above it). */
    pollAlso?: string[];
};

/** A table, as `resource::Table` describes it: search, sortable columns, row and bulk actions, and pages. */
export function DataTable({ table: given, name, reorder, dragOut = false, drop, headerActions = false, pollAlso = [] }: DataTableProps) {
    const table = useMemo<Table>(() => (name ? ({ ...given, name } as NamedTable) : given), [given, name]);
    const [selected, setSelected] = useState<string[]>([]);
    /** Select all (`Table::select_all`): every row of the table's query, less these unticked. */
    const [everything, setEverything] = useState<{ except: string[] } | null>(null);
    const [sorting, setSorting] = useState(false);
    const [order, setOrder] = useState<string[] | null>(null);
    const [dragging, setDragging] = useState<string | null>(null);
    const [target, setTarget] = useState<string | null>(null);
    const handles = (reorder !== undefined && sorting) || dragOut;
    const shownRows = useMemo(() => {
        if (!order) {
            return table.rows;
        }
        const byKey = new Map(table.rows.map((row) => [row.key, row]));
        return order.map((key) => byKey.get(key)).filter((row): row is Row => row !== undefined);
    }, [order, table.rows]);
    const [opened, setOpened] = useState<{ action: Action; row: Row } | null>(null);
    // Bumped by Clear, so the search box starts again empty
    const [searchKey, setSearchKey] = useState(0);
    const filtered = Boolean(table.search) || table.filters.some((filter) => filter.value);
    const keys = useMemo(() => table.rows.filter((row) => row.selectable).map((row) => row.key), [table.rows]);
    const columnManager = useTableColumns(table, name);
    const columns = columnManager.visible;
    // One column takes the table's spare width, so the others sit at their content's width rather
    // than spreading across the page: the record's name, else its first text column
    const grow = useMemo(
        () =>
            columns.find((column) => ['name', 'title', 'display_name', 'item_name'].includes(column.name)) ??
            columns.find((column) => (column.kind === 'text' || column.kind === 'link') && column.name !== 'id') ??
            null,
        [columns],
    );
    const selectable = table.bulk_actions.length > 0;
    const hasRowActions = table.row_actions.length > 0;
    const span = columns.length + (grow ? 0 : 1) + (selectable ? 1 : 0) + (hasRowActions ? 1 : 0) + (handles ? 1 : 0);

    const startDrag = (event: DragEvent, row: Row) => {
        if (reorder !== undefined && sorting) {
            event.dataTransfer.setData(SORT_TYPE, row.key);
            event.dataTransfer.effectAllowed = 'move';
            setDragging(row.key);
            setOrder(table.rows.map((each) => each.key));
        } else {
            event.dataTransfer.setData(ROW_TYPE, row.key);
            event.dataTransfer.setData('text/plain', row.key);
            event.dataTransfer.effectAllowed = 'move';
        }
    };
    const dragOver = (event: DragEvent, row: Row) => {
        if (dragging && order) {
            event.preventDefault();
            if (dragging !== row.key) {
                const next = order.filter((key) => key !== dragging);
                const at = next.indexOf(row.key) + (order.indexOf(dragging) < order.indexOf(row.key) ? 1 : 0);
                next.splice(at, 0, dragging);
                setOrder(next);
            }
        } else if (drop && event.dataTransfer.types.includes(ROW_TYPE)) {
            event.preventDefault();
            event.dataTransfer.dropEffect = 'move';
            setTarget(row.key);
        }
    };
    const endDrag = () => {
        const moved = order && order.some((key, index) => key !== table.rows[index]?.key);
        setDragging(null);
        if (reorder !== undefined && order && moved) {
            router.post(reorder, { order }, { preserveScroll: true, preserveState: true, onFinish: () => setOrder(null) });
        } else {
            setOrder(null);
        }
    };
    const dropOn = (event: DragEvent, row: Row) => {
        setTarget(null);
        const key = event.dataTransfer.getData(ROW_TYPE);
        if (drop && key) {
            event.preventDefault();
            router.post(drop.replace('{key}', row.key), { key }, { preserveScroll: true });
        }
    };
    usePolling(table, pollAlso);

    // The selection carries across pages, as Filament's did; another tab, search or filter is
    // another query, so it starts again
    const queryKey = JSON.stringify(tableQuery(table));
    useEffect(() => {
        setEverything(null);
        setSelected([]);
    }, [queryKey]);

    const isSelected = (key: string) => (everything ? !everything.except.includes(key) : selected.includes(key));
    const count = everything ? Math.max(0, table.pagination.total - everything.except.length) : selected.length;
    const allSelected = keys.length > 0 && keys.every(isSelected);
    const clearSelection = () => {
        setEverything(null);
        setSelected([]);
    };
    const toggleAll = (checked: boolean) => {
        if (everything) {
            setEverything({
                except: checked ? everything.except.filter((key) => !keys.includes(key)) : [...new Set([...everything.except, ...keys])],
            });
        } else {
            // The page's rows join or leave the selection; other pages' stay picked
            setSelected((current) => (checked ? [...new Set([...current, ...keys])] : current.filter((key) => !keys.includes(key))));
        }
    };
    const toggle = (key: string, checked: boolean) => {
        if (everything) {
            setEverything({ except: checked ? everything.except.filter((entry) => entry !== key) : [...everything.except, key] });
        } else {
            setSelected((current) => (checked ? [...current, key] : current.filter((entry) => entry !== key)));
        }
    };
    // Select all posts the page's keys too (the inputs require some), which the handler sets aside
    const selection: RowSelection | undefined =
        everything && table.select_all !== null ? { scope: table.select_all, query: tableQuery(table), except: everything.except } : undefined;
    const bulkKeys = everything ? keys : selected;

    const clickRow = (event: MouseEvent<HTMLTableRowElement>, row: Row, action: Action) => {
        const target = event.target as HTMLElement;
        // Not a click on the row's own controls, nor one bubbling up from a dialog's portal
        if (!event.currentTarget.contains(target) || target.closest('button, a, input, label, [role="checkbox"]')) {
            return;
        }
        const url = actionUrl(action, row);
        if (action.link || (action.slide_over && opensElsewhere(event))) {
            window.open(url, '_blank', 'noopener');
        } else {
            runAction(action, url, () => setOpened({ action, row }));
        }
    };

    return (
        <div className="grid min-w-0 gap-3">
            {table.tabs.length > 0 && <TableTabs table={table} />}
            <div className="flex flex-wrap items-center gap-2">
                {table.searchable && <SearchBox key={searchKey} table={table} />}
                {table.filters.length > 0 && <FilterMenu table={table} />}
                <div className="ml-auto flex flex-wrap items-center justify-end gap-2">
                    {reorder !== undefined && (
                        <Button
                            variant={sorting ? 'default' : 'outline'}
                            size="sm"
                            onClick={() => {
                                // Dragging rows a column sorts would mean nothing: back to the list's order
                                if (!sorting && table.sort) {
                                    visit(table, { sort: null, direction: null, page: null });
                                }
                                setSorting(!sorting);
                            }}
                        >
                            {sorting ? <Check /> : <ArrowUpDown />}
                            {sorting ? __('Done') : __('Sort')}
                        </Button>
                    )}
                    {count > 0 && (
                        <BulkActions actions={table.bulk_actions} keys={bulkKeys} selection={selection} count={count} onSuccess={clearSelection} />
                    )}
                    {table.columns.length > 1 && <ColumnManager columns={columnManager} />}
                    {headerActions && table.header_actions.length > 0 && <HeaderActions actions={table.header_actions} />}
                </div>
            </div>
            <div className="overflow-hidden rounded-lg border bg-card">
                {selectable && (count > 0 || everything) && (
                    <SelectionBar
                        count={count}
                        total={table.pagination.total}
                        everything={everything !== null}
                        canSelectAll={table.select_all !== null && count < table.pagination.total}
                        onSelectAll={() => {
                            setSelected([]);
                            setEverything({ except: [] });
                        }}
                        onDeselectAll={clearSelection}
                    />
                )}
                {filtered && (
                    <ActiveFilters
                        table={table}
                        onClear={() => {
                            visit(table, {
                                ...Object.fromEntries(table.filters.map((filter) => [filter.name, null])),
                                search: null,
                                page: null,
                            });
                            setSearchKey((key) => key + 1);
                        }}
                        onClearSearch={() => {
                            visit(table, { search: null, page: null });
                            setSearchKey((key) => key + 1);
                        }}
                    />
                )}
                {/* The table scrolls in its own box, so its header stays at the top and its
                    actions at the right while the rows scroll */}
                <TableRoot containerClassName="max-h-[calc(100svh-18rem)] overflow-auto">
                    <TableHeader className="sticky top-0 z-20 bg-table-header shadow-[inset_0_-1px_0_var(--border)] [&_tr]:border-b-0">
                        <TableRow className="hover:bg-transparent">
                            {handles && <TableHead className="w-8" />}
                            {selectable && (
                                <TableHead className="w-10">
                                    <Checkbox
                                        checked={allSelected}
                                        onCheckedChange={(checked) => toggleAll(checked === true)}
                                        aria-label={__('Select all')}
                                    />
                                </TableHead>
                            )}
                            {columns.map((column) => (
                                <TableHead key={column.name} className={column === grow ? 'w-full' : undefined}>
                                    <ColumnHeader table={table} column={column} />
                                </TableHead>
                            ))}
                            {!grow && <TableHead className="w-full p-0" aria-hidden />}
                            {hasRowActions && <TableHead className={cn('w-0', STICKY_ACTIONS, 'bg-table-header')} />}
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
                        {shownRows.map((row) => {
                            const action = sorting ? undefined : recordAction(table, row);

                            return (
                                <TableRow
                                    key={row.key}
                                    data-state={isSelected(row.key) ? 'selected' : undefined}
                                    className={cn(
                                        'group',
                                        action && 'cursor-pointer',
                                        dragging === row.key && 'opacity-50',
                                        target === row.key && 'bg-primary/10 outline-2 -outline-offset-2 outline-primary',
                                    )}
                                    onClick={action && ((event) => clickRow(event, row, action))}
                                    onDragOver={(event) => dragOver(event, row)}
                                    onDragLeave={() => setTarget((current) => (current === row.key ? null : current))}
                                    onDrop={(event) => dropOn(event, row)}
                                >
                                    {handles && (
                                        <TableCell className="w-8 pr-0">
                                            {(reorder !== undefined && sorting ? row.sortable : dragOut) && (
                                                <span
                                                    draggable
                                                    onDragStart={(event) => startDrag(event, row)}
                                                    onDragEnd={endDrag}
                                                    className="inline-flex cursor-grab text-muted-foreground active:cursor-grabbing"
                                                    aria-label={sorting ? __('Drag to reorder') : __('Drag to move')}
                                                >
                                                    <GripVertical className="size-4" />
                                                </span>
                                            )}
                                        </TableCell>
                                    )}
                                    {selectable && (
                                        <TableCell>
                                            {row.selectable && (
                                                <Checkbox
                                                    checked={isSelected(row.key)}
                                                    onCheckedChange={(checked) => toggle(row.key, checked === true)}
                                                    aria-label={__('Select row')}
                                                />
                                            )}
                                        </TableCell>
                                    )}
                                    {columns.map((column) => (
                                        <TableCell key={column.name}>
                                            <Cell column={column} row={row} />
                                            {row.descriptions[column.name] && (
                                                <div className="w-max max-w-sm text-xs whitespace-normal text-muted-foreground">
                                                    {row.descriptions[column.name]}
                                                </div>
                                            )}
                                        </TableCell>
                                    ))}
                                    {!grow && <TableCell className="p-0" aria-hidden />}
                                    {hasRowActions && (
                                        <TableCell
                                            className={cn(
                                                STICKY_ACTIONS,
                                                'z-10 bg-card group-hover:bg-[color-mix(in_oklab,var(--muted)_50%,var(--card))] group-data-[state=selected]:bg-muted',
                                            )}
                                        >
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
                    url={actionUrl(opened.action, opened.row)}
                    rowKey={opened.row.key}
                    values={opened.row.values}
                    onClose={() => setOpened(null)}
                    onSuccess={() => setOpened(null)}
                />
            )}
        </div>
    );
}

/** The actions column, kept at the right edge as the columns scroll, with a line on its left. */
const STICKY_ACTIONS = 'sticky right-0 shadow-[inset_1px_0_0_var(--border)]';

/** "All" in a filter's select, which Radix can't hold as an empty value. */
const ALL = '__all';

/** The table's tabs (Filament's list tabs), each with its row count; picking one starts from its first page. On
    small screens they're a select, as Filament's are. */
function TableTabs({ table }: { table: Table }) {
    const active = table.active_tab ?? table.tabs[0]?.name;
    const pick = (name: string) => visit(table, { activeTab: name, page: null });
    const count = (badge: number | null | undefined) => (badge !== null && badge !== undefined ? ` (${badge.toLocaleString()})` : '');
    // Many tabs (a playlist each) scroll sideways inside the rounded bar; the picked one is kept
    // in view, and a mouse wheel scrolls them too. The bar has no scrollbar, so an edge with more
    // tabs past it fades out under an arrow that scrolls that way.
    const scroller = useRef<HTMLDivElement>(null);
    const [overflow, setOverflow] = useState({ left: false, right: false });
    useEffect(() => {
        const list = scroller.current;
        const tab = list?.querySelector<HTMLElement>('[data-state="active"]');
        if (list && tab) {
            list.scrollLeft = tab.offsetLeft - (list.clientWidth - tab.offsetWidth) / 2;
        }
    }, [active]);
    useEffect(() => {
        const list = scroller.current;
        if (!list) {
            return;
        }
        const measure = () => {
            const left = list.scrollLeft > 1;
            const right = list.scrollLeft + list.clientWidth < list.scrollWidth - 1;
            setOverflow((was) => (was.left === left && was.right === right ? was : { left, right }));
        };
        const onWheel = (event: WheelEvent) => {
            if (list.scrollWidth > list.clientWidth && Math.abs(event.deltaY) > Math.abs(event.deltaX)) {
                event.preventDefault();
                list.scrollLeft += event.deltaY;
            }
        };
        const resize = new ResizeObserver(measure);
        resize.observe(list);
        if (list.firstElementChild) {
            resize.observe(list.firstElementChild);
        }
        measure();
        list.addEventListener('wheel', onWheel, { passive: false });
        list.addEventListener('scroll', measure, { passive: true });
        return () => {
            resize.disconnect();
            list.removeEventListener('wheel', onWheel);
            list.removeEventListener('scroll', measure);
        };
    }, []);
    const scrollBy = (direction: number) => {
        const list = scroller.current;
        list?.scrollBy({ left: direction * list.clientWidth * 0.8, behavior: 'smooth' });
    };
    const fade = '2.5rem';
    const mask = `linear-gradient(to right, ${overflow.left ? `transparent, black ${fade}` : 'black'}, ${
        overflow.right ? `black calc(100% - ${fade}), transparent` : 'black'
    })`;
    return (
        <>
            <Select value={active} onValueChange={pick}>
                <SelectTrigger className="w-full sm:hidden" aria-label={__('Tabs')}>
                    <SelectValue />
                </SelectTrigger>
                <SelectContent>
                    {table.tabs.map((tab) => (
                        <SelectItem key={tab.name} value={tab.name}>
                            {__(tab.label)}
                            {count(tab.badge)}
                        </SelectItem>
                    ))}
                </SelectContent>
            </Select>
            <Tabs value={active} onValueChange={pick} className="hidden min-w-0 sm:flex">
                <div className="relative flex w-fit max-w-full min-w-0 self-center rounded-lg bg-muted p-[3px] dark:bg-muted/50">
                    {overflow.left && (
                        <Button
                            variant="ghost"
                            size="icon-sm"
                            className="absolute top-[3px] left-[3px] z-10"
                            aria-label={__('Scroll left')}
                            onClick={() => scrollBy(-1)}
                        >
                            <ChevronLeft />
                        </Button>
                    )}
                    <div
                        ref={scroller}
                        className="relative min-w-0 overflow-x-auto scrollbar-none"
                        style={{ maskImage: mask, WebkitMaskImage: mask }}
                    >
                        <TabsList className="w-max justify-start rounded-none bg-transparent p-0 dark:bg-transparent">
                            {table.tabs.map((tab) => {
                                const Icon = tab.icon ? icons[tab.icon] : null;
                                return (
                                    <TabsTrigger key={tab.name} value={tab.name} className="h-8 flex-none">
                                        {Icon && <Icon />}
                                        {__(tab.label)}
                                        {tab.badge !== null && tab.badge !== undefined && (
                                            <Badge className="h-4 min-w-4 px-1 py-0 tabular-nums">{tab.badge.toLocaleString()}</Badge>
                                        )}
                                    </TabsTrigger>
                                );
                            })}
                        </TabsList>
                    </div>
                    {overflow.right && (
                        <Button
                            variant="ghost"
                            size="icon-sm"
                            className="absolute top-[3px] right-[3px] z-10"
                            aria-label={__('Scroll right')}
                            onClick={() => scrollBy(1)}
                        >
                            <ChevronRight />
                        </Button>
                    )}
                </div>
            </Tabs>
        </>
    );
}

/** A filter's picked value as its chip shows it: the option's label, or the date. */
function filterValueLabel(filter: TableFilter): string {
    if (filter.kind === 'date' && filter.value) {
        const [year, month, day] = filter.value.split('-').map(Number);
        return new Date(year, month - 1, day).toLocaleDateString(undefined, { dateStyle: 'medium' });
    }
    return __(filter.options.find((option) => option.value === filter.value)?.label ?? filter.value ?? '');
}

/** The search and filters on, as chips that each clear their own, and a button that clears them all. */
/**
 * What's selected, above the rows (Filament's selection indicator): the count, Select all to take
 * every row of the table's query rather than the page's (`Table::select_all`), and Deselect all.
 */
function SelectionBar({
    count,
    total,
    everything,
    canSelectAll,
    onSelectAll,
    onDeselectAll,
}: {
    count: number;
    total: number;
    everything: boolean;
    canSelectAll: boolean;
    onSelectAll: () => void;
    onDeselectAll: () => void;
}) {
    const summary =
        everything && count === total
            ? __('All :count selected', { count: total.toLocaleString() })
            : __(':count of :total selected', { count: count.toLocaleString(), total: total.toLocaleString() });

    return (
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1 border-b bg-primary/5 px-3 py-1.5 text-sm">
            <span className="font-medium tabular-nums">{summary}</span>
            {canSelectAll && !everything && (
                <Button variant="link" size="sm" className="h-auto p-0" onClick={onSelectAll}>
                    {__('Select all :count', { count: total.toLocaleString() })}
                </Button>
            )}
            <Button variant="link" size="sm" className="h-auto p-0 text-muted-foreground" onClick={onDeselectAll}>
                {__('Deselect all')}
            </Button>
        </div>
    );
}

function ActiveFilters({ table, onClear, onClearSearch }: { table: Table; onClear: () => void; onClearSearch: () => void }) {
    const chips = [
        ...(table.search ? [{ key: 'search', label: `${__('Search')}: ${table.search}`, clear: onClearSearch }] : []),
        ...table.filters
            .filter((filter) => filter.value)
            .map((filter) => ({
                key: filter.name,
                label: `${__(filter.label)}: ${filterValueLabel(filter)}`,
                clear: () => visit(table, { [filter.name]: null, page: null }),
            })),
    ];

    return (
        <div className="flex items-center gap-2 border-b bg-muted/40 px-3 py-1.5 text-sm">
            <span className="shrink-0 text-muted-foreground">{__('Active filters')}</span>
            <div className="flex min-w-0 flex-1 flex-wrap items-center gap-1.5">
                {chips.map((chip) => (
                    <Badge key={chip.key} variant="secondary" className="gap-1 pr-1">
                        <span className="max-w-60 truncate">{chip.label}</span>
                        <button
                            type="button"
                            onClick={chip.clear}
                            className="rounded-full p-0.5 hover:bg-foreground/10"
                            aria-label={__('Remove filter')}
                        >
                            <X className="size-3" />
                        </button>
                    </Badge>
                ))}
            </div>
            <Tooltip>
                <TooltipTrigger asChild>
                    <Button variant="ghost" size="icon-sm" onClick={onClear} aria-label={__('Clear all filters')}>
                        <X />
                    </Button>
                </TooltipTrigger>
                <TooltipContent>{__('Clear all filters')}</TooltipContent>
            </Tooltip>
        </div>
    );
}

/** The filters, in a popover beside the search, with how many are on. */
function FilterMenu({ table }: { table: Table }) {
    const active = table.filters.filter((filter) => filter.value).length;

    return (
        <Popover>
            <Tooltip>
                <TooltipTrigger asChild>
                    <PopoverTrigger asChild>
                        <Button variant="outline" size="sm" aria-label={__('Filters')}>
                            <ListFilter />
                            {active > 0 && <Badge className="h-5 min-w-5 px-1.5 tabular-nums">{active}</Badge>}
                        </Button>
                    </PopoverTrigger>
                </TooltipTrigger>
                <TooltipContent>{__('Filters')}</TooltipContent>
            </Tooltip>
            <PopoverContent align="start" className="grid w-72 gap-3">
                {table.filters.map((filter) => (
                    <div key={filter.name} className="grid gap-1.5">
                        <span className="text-sm font-medium">{__(filter.label)}</span>
                        {filter.kind === 'date' ? (
                            <DatePicker
                                value={filter.value ?? ''}
                                clearable
                                triggerClassName="w-full"
                                onChange={(value) => visit(table, { [filter.name]: value || null, page: null })}
                            />
                        ) : (
                            <FilterSelect table={table} filter={filter} />
                        )}
                    </div>
                ))}
            </PopoverContent>
        </Popover>
    );
}

function FilterSelect({ table, filter }: { table: Table; filter: TableFilter }) {
    return (
        <Select value={filter.value ?? ALL} onValueChange={(value) => visit(table, { [filter.name]: value === ALL ? null : value, page: null })}>
            <SelectTrigger size="sm" className="w-full" aria-label={__(filter.label)}>
                <SelectValue />
            </SelectTrigger>
            <SelectContent>
                <SelectItem value={ALL}>{__('All')}</SelectItem>
                {filter.options.map((option) => (
                    <SelectItem key={option.value} value={option.value}>
                        {__(option.label)}
                    </SelectItem>
                ))}
            </SelectContent>
        </Select>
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
    const title = __(column.label);
    const label = column.tooltip ? (
        <Tooltip>
            <TooltipTrigger asChild>
                <span className="inline-flex items-center gap-1">
                    {title}
                    <Info className="size-3.5 text-muted-foreground" />
                </span>
            </TooltipTrigger>
            <TooltipContent className="max-w-xs">{__(column.tooltip)}</TooltipContent>
        </Tooltip>
    ) : (
        title
    );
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

/** A badge's classes for its color. */
export const tones: Record<Tone, string> = {
    gray: '',
    primary: 'bg-primary/10 text-primary',
    info: 'bg-sky-500/10 text-sky-700 dark:text-sky-400',
    success: 'bg-emerald-500/10 text-emerald-700 dark:text-emerald-400',
    warning: 'bg-amber-500/10 text-amber-700 dark:text-amber-400',
    danger: 'bg-destructive/10 text-destructive dark:bg-destructive/20',
};

function ToneBadge({ column, value }: { column: Column; value: string }) {
    return (
        <Badge variant="secondary" className={tones[column.colors[value] ?? column.colors['*'] ?? 'gray']}>
            {__(value)}
        </Badge>
    );
}

/** A cell, with its row's tooltip for it when it has one. */
function Cell({ column, row }: { column: Column; row: Row }) {
    const tooltip = row.tooltips[column.name];
    if (!tooltip) {
        return <CellContent column={column} row={row} />;
    }

    return (
        <Tooltip>
            <TooltipTrigger asChild>
                <span className="inline-flex">
                    <CellContent column={column} row={row} />
                </span>
            </TooltipTrigger>
            <TooltipContent className="max-w-xs">{tooltip}</TooltipContent>
        </Tooltip>
    );
}

/** The icon cells' colors. */
const iconTones: Record<Tone, string> = {
    gray: 'text-muted-foreground',
    primary: 'text-primary',
    info: 'text-sky-600 dark:text-sky-400',
    success: 'text-emerald-600 dark:text-emerald-400',
    warning: 'text-amber-600 dark:text-amber-400',
    danger: 'text-destructive',
};

function CellContent({ column, row }: { column: Column; row: Row }) {
    const value = row.cells[column.name];
    if (column.kind === 'toggle') {
        return <ToggleCell column={column} row={row} />;
    }
    if (column.kind === 'text_input') {
        return <TextInputCell column={column} row={row} />;
    }
    if (column.kind === 'select') {
        return <SelectCell column={column} row={row} />;
    }
    if (column.kind === 'link' && value !== null && value !== undefined && value !== '') {
        return (
            <a
                href={row.urls[column.name]}
                target="_blank"
                rel="noreferrer"
                className="inline-flex items-center gap-1 text-primary hover:underline"
                onClick={(event) => event.stopPropagation()}
            >
                <ExternalLink className="size-3.5" />
                {String(value)}
            </a>
        );
    }
    const empty = value === null || value === undefined || value === '' || (Array.isArray(value) && value.length === 0);
    // An image without one shows the placeholder, as a broken one does, never an empty cell
    if (empty && column.kind === 'image') {
        return (
            <img
                src={placeholderUrl()}
                alt=""
                loading="lazy"
                style={{ height: column.image_height ?? 40 }}
                className="w-auto max-w-24 rounded object-contain"
            />
        );
    }
    if (empty) {
        return (
            <span className="text-muted-foreground">
                {column.kind === 'link' && row.placeholders[column.name] ? __(row.placeholders[column.name]) : '-'}
            </span>
        );
    }
    switch (column.kind) {
        case 'boolean':
            return value ? <Check className="size-4 text-emerald-600" /> : <X className="size-4 text-muted-foreground" />;
        case 'badge':
            return Array.isArray(value) ? (
                <div className="flex flex-wrap gap-1">
                    {value.map((item) => (
                        <ToneBadge key={String(item)} column={column} value={String(item)} />
                    ))}
                </div>
            ) : (
                <ToneBadge column={column} value={String(value)} />
            );
        case 'progress': {
            const percent = Math.max(0, Math.min(100, Number(value)));
            return (
                <div className="flex min-w-24 items-center gap-2">
                    <div className="h-1.5 flex-1 overflow-hidden rounded-full bg-muted">
                        <div className="h-full rounded-full bg-primary transition-all" style={{ width: `${percent}%` }} />
                    </div>
                    <span className="text-xs text-muted-foreground tabular-nums">{Math.round(percent)}%</span>
                </div>
            );
        }
        case 'code':
            return <span className="font-mono text-xs text-muted-foreground">{String(value)}</span>;
        case 'icon': {
            const state = column.icons[String(value)];
            if (!state) {
                return String(value);
            }
            const StateIcon = icons[state.icon];
            return <StateIcon className={cn('size-5', iconTones[state.tone])} aria-label={String(value)} />;
        }
        case 'image':
            return (
                <img
                    src={String(value)}
                    alt=""
                    loading="lazy"
                    style={{ height: column.image_height ?? 40 }}
                    className="w-auto max-w-24 rounded object-contain"
                />
            );
        default:
            return String(value);
    }
}

/** A switch that saves its column's value for the row as soon as it changes. */
function ToggleCell({ column, row }: { column: Column; row: Row }) {
    const checked = row.cells[column.name] === true;

    return (
        <Switch
            checked={checked}
            disabled={!column.url || row.disabled.includes(column.name)}
            aria-label={__(column.label)}
            onCheckedChange={(value) =>
                column.url && router.put(column.url.replace('{key}', row.key), { [column.name]: value }, { preserveScroll: true })
            }
        />
    );
}

/** A select that saves its column's value for the row as soon as it changes (its placeholder as null). */
function SelectCell({ column, row }: { column: Column; row: Row }) {
    const saved = row.cells[column.name];
    const value = saved === null || saved === undefined ? '' : String(saved);
    const none = '__none__';

    return (
        <Select
            value={value === '' ? none : value}
            disabled={!column.url || row.disabled.includes(column.name)}
            onValueChange={(picked) =>
                column.url &&
                router.put(column.url.replace('{key}', row.key), { [column.name]: picked === none ? null : picked }, { preserveScroll: true })
            }
        >
            <SelectTrigger size="sm" className="min-w-28" aria-label={__(column.label)}>
                <SelectValue />
            </SelectTrigger>
            <SelectContent>
                <SelectItem value={none}>
                    <span className="text-muted-foreground">{__('Select an option')}</span>
                </SelectItem>
                {column.options.map((option) => (
                    <SelectItem key={option.value} value={option.value}>
                        {__(option.label)}
                    </SelectItem>
                ))}
            </SelectContent>
        </Select>
    );
}

/** A text box that saves its column's value for the row on blur or Enter (an emptied one as null). */
function TextInputCell({ column, row }: { column: Column; row: Row }) {
    const saved = row.cells[column.name];
    const initial = saved === null || saved === undefined ? '' : String(saved);
    const [value, setValue] = useState(initial);
    const placeholder = row.placeholders[column.name];
    useEffect(() => setValue(initial), [initial]);
    const save = () => {
        if (!column.url || value === initial) {
            return;
        }
        router.put(
            column.url.replace('{key}', row.key),
            { [column.name]: value === '' ? null : value },
            { preserveScroll: true, onError: () => setValue(initial) },
        );
    };

    return (
        <Input
            value={value}
            placeholder={placeholder}
            title={placeholder}
            maxLength={255}
            aria-label={__(column.label)}
            className="h-8 min-w-40"
            disabled={!column.url || row.disabled.includes(column.name)}
            onClick={(event) => event.stopPropagation()}
            onChange={(event) => setValue(event.target.value)}
            onBlur={save}
            onKeyDown={(event) => {
                if (event.key === 'Enter') {
                    event.preventDefault();
                    event.currentTarget.blur();
                }
            }}
        />
    );
}

/** Where a row action sits: View, Edit and Delete (or another removal) always last, in that order. */
const LAST_ACTIONS: Record<string, number> = { view: 1, edit: 2, delete: 3, detach: 3, remove: 3 };

function byRowOrder(actions: Action[]): Action[] {
    return [...actions].sort((a, b) => (LAST_ACTIONS[a.name] ?? 0) - (LAST_ACTIONS[b.name] ?? 0));
}

/** A menu's actions this row offers, as it draws them. */
function offeredChildren(row: Row, group: Action): Action[] {
    return byRowOrder(group.children.filter((child) => row.actions.includes(child.name)).map((child) => forRow(row, child)));
}

/**
 * The row's actions as drawn: a menu of only one or two offered actions is drawn as their buttons
 * instead, and the buttons end with View, Edit and Delete; menus and other actions come first.
 */
function rowItems(table: Table, row: Row): Action[] {
    return byRowOrder(
        table.row_actions
            .filter((action) => offers(row, action))
            .flatMap((action) => {
                const drawn = forRow(row, action);
                if (drawn.children.length === 0 || drawn.modal) {
                    return [drawn];
                }
                const children = offeredChildren(row, drawn);
                return children.length <= 2
                    ? children.map((child) => ({ ...child, icon_only: child.icon !== null && child.icon !== undefined }))
                    : [drawn];
            }),
    );
}

function RowActions({ table, row }: { table: Table; row: Row }) {
    const isMobile = useIsMobile();

    // A phone gets one menu, so the row's columns keep the width
    if (isMobile) {
        const items = table.row_actions.filter((action) => offers(row, action)).map((action) => forRow(row, action));
        return (
            <div className="flex justify-end">
                <ActionMenu
                    actions={[]}
                    sections={menuSections(byRowOrder(items), (group) => offeredChildren(row, group))}
                    label={__('Actions')}
                    rowKey={row.key}
                    urls={row.urls}
                    values={row.values}
                    disabled={row.disabled}
                />
            </div>
        );
    }

    return (
        <div className="flex justify-end gap-1">
            {rowItems(table, row).map((action) =>
                action.children.length > 0 && action.modal ? (
                    <GroupModal
                        key={action.name}
                        group={action}
                        actions={offeredChildren(row, action)}
                        urlOf={(child) => actionUrl(child, row)}
                        values={row.values}
                        disabled={row.disabled}
                    />
                ) : action.children.length > 0 ? (
                    <ActionMenu
                        key={action.name}
                        actions={offeredChildren(row, action)}
                        label={__(action.label)}
                        icon={action.icon}
                        rowKey={row.key}
                        urls={row.urls}
                        values={row.values}
                        disabled={row.disabled}
                    />
                ) : (
                    <ActionButton
                        key={action.name}
                        action={action}
                        url={actionUrl(action, row)}
                        values={row.values}
                        disabled={row.disabled.includes(action.name)}
                    />
                ),
            )}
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
