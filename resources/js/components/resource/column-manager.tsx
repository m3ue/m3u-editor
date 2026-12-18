import { usePage } from '@inertiajs/react';
import { Columns3, GripVertical, RotateCcw } from 'lucide-react';
import { type DragEvent, useMemo, useRef, useState } from 'react';

import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { fetchJson } from '@/lib/http';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type Column, type Table } from '@/wayfinder/pages';

/** A table's saved columns: every column's name in its order, and the toggleable ones switched. */
interface Preference {
    order: string[];
    shown: Record<string, boolean>;
}

/** The table's key: its page with record ids taken out (one choice for every record's page), and its name. */
function tableKey(name: string | undefined): string {
    const page = window.location.pathname.replace(/\/\d+(?=\/|$)/g, '/{id}');
    return `ui:${page}:${name ?? 'table'}`;
}

/**
 * The columns shown, in the user's order (Filament's column manager with `reorderableColumns()`):
 * kept per user and table in the database, so they follow the user to other browsers.
 */
export function useTableColumns(table: Table, name?: string) {
    const key = tableKey(name);
    const { table_preferences, user } = usePage().props;
    const saved = table_preferences[key] as unknown as Preference | undefined;
    const [preference, setPreference] = useState<Preference>(() => ({ order: saved?.order ?? [], shown: saved?.shown ?? {} }));
    const timer = useRef<ReturnType<typeof setTimeout> | null>(null);

    const ordered = useMemo(() => {
        const rank = new Map(preference.order.map((column, index) => [column, index]));
        // A column the saved order doesn't know (one added since) keeps its place after the known ones
        return [...table.columns].sort(
            (a, b) =>
                (rank.get(a.name) ?? table.columns.length + table.columns.indexOf(a)) -
                (rank.get(b.name) ?? table.columns.length + table.columns.indexOf(b)),
        );
    }, [preference.order, table.columns]);
    const isShown = (column: Column) => !column.toggleable || (preference.shown[column.name] ?? !column.hidden);
    const visible = ordered.filter(isShown);

    const save = (next: Preference) => {
        setPreference(next);
        if (timer.current) {
            clearTimeout(timer.current);
        }
        // A playlist viewer's guest has no account to keep them on, so theirs last the visit
        if (!user) {
            return;
        }
        timer.current = setTimeout(() => {
            void fetchJson('/table-preferences', { method: 'PUT', body: JSON.stringify({ key, ...next }) });
        }, 400);
    };

    return {
        visible,
        ordered,
        isShown,
        customized: preference.order.length > 0 || Object.keys(preference.shown).length > 0,
        setShown: (column: Column, shown: boolean) => save({ ...preference, shown: { ...preference.shown, [column.name]: shown } }),
        move: (from: number, to: number) => {
            const names = ordered.map((column) => column.name);
            const [moved] = names.splice(from, 1);
            names.splice(to, 0, moved);
            save({ ...preference, order: names });
        },
        reset: () => {
            if (timer.current) {
                clearTimeout(timer.current);
            }
            setPreference({ order: [], shown: {} });
            if (user) {
                void fetchJson('/table-preferences/reset', { method: 'POST', body: JSON.stringify({ key }) });
            }
        },
    };
}

/** The Columns menu: each column dragged into place, the toggleable ones switched, and Reset. */
export function ColumnManager({ columns }: { columns: ReturnType<typeof useTableColumns> }) {
    const [dragging, setDragging] = useState<number | null>(null);
    const [over, setOver] = useState<number | null>(null);

    const drop = (event: DragEvent, index: number) => {
        event.preventDefault();
        if (dragging !== null && dragging !== index) {
            columns.move(dragging, index);
        }
        setDragging(null);
        setOver(null);
    };

    return (
        <Popover>
            <PopoverTrigger asChild>
                <Button variant="outline" size="sm">
                    <Columns3 />
                    {__('Columns')}
                </Button>
            </PopoverTrigger>
            <PopoverContent align="end" className="w-64 p-2">
                <div className="flex items-center justify-between px-2 pb-1">
                    <span className="text-sm font-medium">{__('Columns')}</span>
                    <Button variant="ghost" size="xs" disabled={!columns.customized} onClick={columns.reset}>
                        <RotateCcw />
                        {__('Reset')}
                    </Button>
                </div>
                <ul className="max-h-80 overflow-y-auto">
                    {columns.ordered.map((column, index) => (
                        <li
                            key={column.name}
                            draggable
                            onDragStart={(event) => {
                                event.dataTransfer.effectAllowed = 'move';
                                event.dataTransfer.setData('text/plain', column.name);
                                setDragging(index);
                            }}
                            onDragOver={(event) => {
                                event.preventDefault();
                                setOver(index);
                            }}
                            onDragLeave={() => setOver((current) => (current === index ? null : current))}
                            onDrop={(event) => drop(event, index)}
                            onDragEnd={() => {
                                setDragging(null);
                                setOver(null);
                            }}
                            className={cn(
                                'flex cursor-grab items-center gap-2 rounded-md px-2 py-1.5 text-sm hover:bg-accent',
                                dragging === index && 'opacity-50',
                                over === index && dragging !== null && dragging !== index && 'bg-accent ring-1 ring-primary/40',
                            )}
                        >
                            <GripVertical className="size-4 shrink-0 text-muted-foreground" />
                            <Checkbox
                                checked={columns.isShown(column)}
                                disabled={!column.toggleable}
                                onCheckedChange={(checked) => columns.setShown(column, checked === true)}
                                aria-label={__(column.label)}
                            />
                            <span className="truncate">{__(column.label)}</span>
                        </li>
                    ))}
                </ul>
            </PopoverContent>
        </Popover>
    );
}
