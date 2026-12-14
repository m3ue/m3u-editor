import { Head, router } from '@inertiajs/react';
import { ArrowDown, ArrowUp, Eye, EyeOff, GripVertical } from 'lucide-react';
import { type ReactNode, useEffect, useMemo, useState } from 'react';

import { arrangedNavigation, type NavItem, type NavSection, sectionKey } from '@/components/navigation';
import { HeaderActions } from '@/components/resource/action-button';
import { SettingsNav } from '@/components/settings-nav';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card } from '@/components/ui/card';
import { Switch } from '@/components/ui/switch';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type NavLayout, type PageProps } from '@/wayfinder/pages';

type Entry = { item: NavItem; hidden: boolean };
type Group = { key: string; section: NavSection; hidden: boolean; entries: Entry[] };

/** The sections (but the fixed top one) and their entries, in the layout's order. */
function groupsOf(layout: NavLayout | null): Group[] {
    return arrangedNavigation(layout, true)
        .slice(1)
        .map((section) => {
            const key = sectionKey(section);
            const hidden = layout?.items[key]?.hidden ?? [];
            return {
                key,
                section,
                hidden: layout?.groups.hidden.includes(key) ?? false,
                entries: section.items.map((item) => ({ item, hidden: hidden.includes(item.href) })),
            };
        });
}

/** The layout the page saves (`NavLayout`). */
function layoutOf(groups: Group[]): NavLayout {
    return {
        groups: { order: groups.map((group) => group.key), hidden: groups.filter((group) => group.hidden).map((group) => group.key) },
        items: Object.fromEntries(
            groups.map((group) => [
                group.key,
                {
                    order: group.entries.map((entry) => entry.item.href),
                    hidden: group.entries.filter((entry) => entry.hidden).map((entry) => entry.item.href),
                },
            ]),
        ),
    };
}

function moved<T>(list: T[], from: number, to: number): T[] {
    if (from === to || to < 0 || to >= list.length) {
        return list;
    }
    const next = [...list];
    const [entry] = next.splice(from, 1);
    next.splice(to, 0, entry);
    return next;
}

/**
 * A list whose rows drag into a new order by their handle (and move with the arrow buttons, for
 * the keyboard). `scope` keeps a drag inside its own list.
 */
function SortableList<T>({
    rows,
    rowKey,
    scope,
    onMove,
    className,
    children,
}: {
    rows: T[];
    rowKey: (row: T) => string;
    scope: string;
    onMove: (from: number, to: number) => void;
    className?: string;
    children: (row: T, index: number, controls: ReactNode) => ReactNode;
}) {
    const [dragging, setDragging] = useState<number | null>(null);
    const [over, setOver] = useState<number | null>(null);
    const [armed, setArmed] = useState<number | null>(null);
    const end = () => {
        setDragging(null);
        setOver(null);
        setArmed(null);
    };

    return (
        <ol className={className}>
            {rows.map((row, index) => (
                <li
                    key={rowKey(row)}
                    draggable={armed === index}
                    onDragStart={(event) => {
                        event.stopPropagation();
                        event.dataTransfer.effectAllowed = 'move';
                        event.dataTransfer.setData('text/plain', `${scope}:${index}`);
                        setDragging(index);
                    }}
                    onDragOver={(event) => {
                        if (dragging === null) {
                            return;
                        }
                        event.preventDefault();
                        event.stopPropagation();
                        setOver(index);
                    }}
                    onDrop={(event) => {
                        if (dragging === null) {
                            return;
                        }
                        event.preventDefault();
                        event.stopPropagation();
                        onMove(dragging, index);
                        end();
                    }}
                    onDragEnd={end}
                    className={cn(
                        'rounded-lg transition-shadow',
                        dragging === index && 'opacity-50',
                        over === index && dragging !== index && 'ring-2 ring-primary',
                    )}
                >
                    {children(
                        row,
                        index,
                        <Button
                            type="button"
                            variant="ghost"
                            size="icon-sm"
                            className="cursor-grab text-muted-foreground active:cursor-grabbing"
                            aria-label={__('Drag to reorder')}
                            onPointerDown={() => setArmed(index)}
                            onPointerUp={() => dragging === null && setArmed(null)}
                        >
                            <GripVertical />
                        </Button>,
                    )}
                </li>
            ))}
        </ol>
    );
}

function MoveButtons({ index, count, onMove }: { index: number; count: number; onMove: (from: number, to: number) => void }) {
    return (
        <div className="flex items-center">
            <Button
                type="button"
                variant="ghost"
                size="icon-sm"
                disabled={index === 0}
                aria-label={__('Move up')}
                onClick={() => onMove(index, index - 1)}
            >
                <ArrowUp />
            </Button>
            <Button
                type="button"
                variant="ghost"
                size="icon-sm"
                disabled={index === count - 1}
                aria-label={__('Move down')}
                onClick={() => onMove(index, index + 1)}
            >
                <ArrowDown />
            </Button>
        </div>
    );
}

/** The page's columns: the Settings pages, the editor and (on wide screens) the preview. */
const COLUMNS = 'grid gap-4 lg:grid-cols-[12rem_minmax(0,1fr)] lg:gap-x-6 xl:grid-cols-[12rem_minmax(0,1fr)_16rem]';

/**
 * What the sidebar will show, as the page stands, drawn as the sidebar is. It scrolls on its own,
 * ending above the save bar.
 */
function Preview({ groups }: { groups: Group[] }) {
    const top = arrangedNavigation(null)[0];
    return (
        <div className="sticky top-18 grid max-h-[calc(100svh-11rem)] grid-rows-[auto_minmax(0,1fr)] gap-2">
            <p className="flex items-center gap-1.5 px-1 text-xs font-medium text-muted-foreground">
                <Eye className="size-3.5" />
                {__('Sidebar preview')}
            </p>
            <div className="overflow-y-auto rounded-xl border bg-sidebar p-2 text-sidebar-foreground">
                <ul className="grid gap-0.5">
                    {top.items.map((item) => (
                        <PreviewItem key={item.href} item={item} />
                    ))}
                </ul>
                {groups
                    .filter((group) => !group.hidden && group.entries.some((entry) => !entry.hidden))
                    .map((group) => (
                        <div key={group.key} className="mt-2">
                            <p className="flex h-8 items-center px-2 text-xs font-medium text-sidebar-foreground/70">
                                {__(group.section.title ?? '')}
                            </p>
                            <ul className="grid gap-0.5">
                                {group.entries
                                    .filter((entry) => !entry.hidden)
                                    .map((entry) => (
                                        <PreviewItem key={entry.item.href} item={entry.item} />
                                    ))}
                            </ul>
                        </div>
                    ))}
            </div>
        </div>
    );
}

function PreviewItem({ item }: { item: NavItem }) {
    return (
        <li className="flex h-8 items-center gap-2 rounded-md px-2 text-sm">
            <item.icon className="size-4 shrink-0" />
            <span className="truncate">{__(item.title)}</span>
        </li>
    );
}

/**
 * Settings > Navigation (`ManageNavigationSettings`): the sidebar's sections and entries, dragged
 * into order and switched on or off, for everyone. Hidden pages stay reachable from search.
 */
export default function Navigation({ title, page, layout, header_actions, hidden_pages }: PageProps<'settings/Navigation'>) {
    const saved = useMemo(() => groupsOf(layout), [layout]);
    const [groups, setGroups] = useState(saved);
    const [saving, setSaving] = useState(false);
    useEffect(() => setGroups(saved), [saved]);

    const dirty = JSON.stringify(layoutOf(groups)) !== JSON.stringify(layoutOf(saved));
    const changeGroup = (key: string, change: (group: Group) => Group) =>
        setGroups((current) => current.map((group) => (group.key === key ? change(group) : group)));
    const moveGroup = (from: number, to: number) => setGroups((current) => moved(current, from, to));

    const save = () =>
        router.put('/settings/navigation', layoutOf(groups), {
            preserveScroll: true,
            onStart: () => setSaving(true),
            onFinish: () => setSaving(false),
        });

    return (
        <>
            <Head title={__(title)} />
            <PageHeader title={__(title)} actions={<HeaderActions actions={header_actions} />} />
            {/* The save bar spans the content, in the page's own color, the preview ending above it */}
            <form
                data-save-shortcut
                onSubmit={(event) => {
                    event.preventDefault();
                    save();
                }}
            >
                <div className={cn(COLUMNS, 'p-4')}>
                    <SettingsNav current={page} hidden={hidden_pages} />
                    <div className="grid min-w-0 content-start gap-4">
                        <p className="text-sm text-muted-foreground">
                            {__(
                                "Drag the sidebar's sections and pages into the order you want, and switch off those nobody here uses. This applies to everyone. Hidden pages stay reachable from search.",
                            )}
                        </p>
                        <SortableList rows={groups} rowKey={(group) => group.key} scope="sections" onMove={moveGroup} className="grid gap-3">
                            {(group, index, handle) => {
                                const SectionIcon = group.section.icon;
                                const shown = group.entries.filter((entry) => !entry.hidden).length;
                                return (
                                    <Card className={cn('gap-0 py-0', group.hidden && 'bg-muted/40')}>
                                        <div className="flex items-center gap-2 p-3">
                                            {handle}
                                            {SectionIcon && (
                                                <span className="flex size-8 shrink-0 items-center justify-center rounded-md bg-muted">
                                                    <SectionIcon className="size-4" />
                                                </span>
                                            )}
                                            <div className="grid min-w-0 flex-1">
                                                <span className="font-medium">{__(group.section.title ?? '')}</span>
                                                <span className="text-xs text-muted-foreground">
                                                    {group.hidden
                                                        ? __('Hidden from the sidebar')
                                                        : __(':shown of :total pages shown', {
                                                              shown: String(shown),
                                                              total: String(group.entries.length),
                                                          })}
                                                </span>
                                            </div>
                                            <MoveButtons index={index} count={groups.length} onMove={moveGroup} />
                                            <Switch
                                                checked={!group.hidden}
                                                aria-label={__('Show :name', { name: __(group.section.title ?? '') })}
                                                onCheckedChange={(checked) => changeGroup(group.key, (current) => ({ ...current, hidden: !checked }))}
                                            />
                                        </div>
                                        {!group.hidden && (
                                            <SortableList
                                                rows={group.entries}
                                                rowKey={(entry) => entry.item.href}
                                                scope={group.key}
                                                onMove={(from, to) =>
                                                    changeGroup(group.key, (current) => ({ ...current, entries: moved(current.entries, from, to) }))
                                                }
                                                className="grid gap-1 border-t p-2"
                                            >
                                                {(entry, at, entryHandle) => (
                                                    <div
                                                        className={cn(
                                                            'flex items-center gap-2 rounded-lg px-1 py-1 hover:bg-accent/50',
                                                            entry.hidden && 'text-muted-foreground',
                                                        )}
                                                    >
                                                        {entryHandle}
                                                        <entry.item.icon className="size-4 shrink-0" />
                                                        <div className="grid min-w-0 flex-1">
                                                            <span className={cn('truncate text-sm', entry.hidden && 'line-through')}>
                                                                {__(entry.item.title)}
                                                            </span>
                                                            {entry.item.tabs && (
                                                                <span className="truncate text-xs text-muted-foreground">
                                                                    {entry.item.tabs.map((tab) => __(tab.title)).join(', ')}
                                                                </span>
                                                            )}
                                                        </div>
                                                        {entry.item.adminOnly && <Badge variant="secondary">{__('Admins')}</Badge>}
                                                        {entry.hidden && <EyeOff className="size-4 shrink-0" aria-hidden />}
                                                        <MoveButtons
                                                            index={at}
                                                            count={group.entries.length}
                                                            onMove={(from, to) =>
                                                                changeGroup(group.key, (current) => ({
                                                                    ...current,
                                                                    entries: moved(current.entries, from, to),
                                                                }))
                                                            }
                                                        />
                                                        <Switch
                                                            checked={!entry.hidden}
                                                            aria-label={__('Show :name', { name: __(entry.item.title) })}
                                                            onCheckedChange={(checked) =>
                                                                changeGroup(group.key, (current) => ({
                                                                    ...current,
                                                                    entries: current.entries.map((other) =>
                                                                        other.item.href === entry.item.href ? { ...other, hidden: !checked } : other,
                                                                    ),
                                                                }))
                                                            }
                                                        />
                                                    </div>
                                                )}
                                            </SortableList>
                                        )}
                                    </Card>
                                );
                            }}
                        </SortableList>
                    </div>
                    <aside className="hidden xl:block">
                        <Preview groups={groups} />
                    </aside>
                </div>
                <div className="sticky bottom-0 z-10 border-t bg-background">
                    <div className={cn(COLUMNS, 'px-4 py-3')}>
                        <div className="flex items-center justify-end gap-2 lg:col-start-2">
                            {dirty && <span className="mr-auto text-sm text-muted-foreground">{__('You have unsaved changes.')}</span>}
                            <Button type="button" variant="outline" disabled={!dirty || saving} onClick={() => setGroups(saved)}>
                                {__('Discard')}
                            </Button>
                            <Button type="submit" disabled={!dirty || saving}>
                                {__('Save changes')}
                            </Button>
                        </div>
                    </div>
                </div>
            </form>
        </>
    );
}
