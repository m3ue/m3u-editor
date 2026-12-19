import { ArrowDown, ArrowUp, ChevronDown, GripVertical, Plus, Trash2 } from 'lucide-react';
import { useState } from 'react';

import { Button } from '@/components/ui/button';
import { Card, CardAction, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import { Spinner } from '@/components/ui/spinner';
import { Switch } from '@/components/ui/switch';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type FieldAction, type Field as FieldDefinition } from '@/wayfinder/pages';

import { effectsOf, type FieldValue, FormField, isVisible, optionsFor } from './form-field';
import { icons } from './icons';

/** A repeater's record: its fields' values (and its `id` once saved). */
export type RepeaterItem = Record<string, string | number | boolean | string[] | null>;

const gridColumns: Record<number, string> = {
    1: 'grid-cols-1',
    2: 'grid-cols-1 md:grid-cols-2',
    3: 'grid-cols-1 md:grid-cols-3',
    4: 'grid-cols-1 md:grid-cols-4',
};

function span(field: FieldDefinition): string | undefined {
    if (field.column_span === 'full') {
        return 'col-span-full';
    }
    if (field.column_span === 'one') {
        return undefined;
    }
    return { 2: 'md:col-span-2', 3: 'md:col-span-3', 4: 'md:col-span-4' }[field.column_span.columns];
}

/** A card field's value as its input edits it (a number as text). */
function editable(value: unknown): FieldValue {
    if (value === undefined) {
        return null;
    }
    return typeof value === 'number' ? String(value) : (value as FieldValue);
}

/** A card field's value as its title shows it: a select's by its option's label. */
function shown(field: FieldDefinition | undefined, value: unknown, scope: Record<string, unknown>): string | null {
    const values = Array.isArray(value) ? value : [value];
    const labels = values
        .filter((item) => (typeof item === 'string' && item.trim() !== '') || typeof item === 'number')
        .map((item) => {
            const options =
                field && (field.input.type === 'select' || field.input.type === 'multi_select') ? optionsFor(field, field.input.options, scope) : [];
            const option = options.find((choice) => choice.value === String(item));
            return option ? __(option.label) : String(item);
        });
    return labels.length > 0 ? labels.join(', ') : null;
}

/**
 * A list of records (Filament's repeater): each a collapsible card of fields, titled by its
 * first filled `item_label` field (or all of them, joined), with an optional action, a remove
 * button, and, when `reorderable`, a handle to drag it by and arrows to move it.
 * The cards' fields may follow the form's fields (`context`) as well as their own card's.
 * `headerFields` (toggles) are drawn as switches beside the title, and a card with nothing
 * else to show is a single line that doesn't expand.
 */
export function RepeaterInput({
    id,
    name,
    value,
    fields,
    columns,
    addLabel,
    itemLabel,
    newItemLabel,
    itemDefaults,
    itemAction,
    reorderable,
    itemLabelJoined,
    disabledBy,
    fixed,
    addable,
    keptWhen,
    headerFields = [],
    collapsedByDefault = false,
    context,
    errors,
    running,
    onAction,
    onChange,
}: {
    id: string;
    /** The repeater's field, which its cards' fields and errors are named under. */
    name: string;
    value: RepeaterItem[];
    fields: FieldDefinition[];
    columns: number;
    addLabel: string;
    itemLabel: string[];
    newItemLabel: string;
    itemDefaults: Record<string, unknown>;
    itemAction: FieldAction | null;
    reorderable: boolean;
    itemLabelJoined: boolean;
    disabledBy: string | null;
    /** Cards can't be added or removed (Filament's `addable(false)` and `deletable(false)`). */
    fixed: boolean;
    /** Whether the add button shows now (its `addable_when` conditions hold). */
    addable: boolean;
    /** A card whose own values hold every one of these can't be removed. */
    keptWhen: FieldDefinition['visible_when'];
    /** Toggles drawn as switches in each card's header rather than its body. */
    headerFields?: string[];
    /** Whether cards start collapsed. */
    collapsedByDefault?: boolean;
    context: Record<string, unknown>;
    /** The form's errors, by path (`profiles.2.username`). */
    errors: Record<string, string | undefined>;
    running?: string | null;
    onAction?: (action: FieldAction, value?: unknown, index?: number) => void;
    onChange: (value: RepeaterItem[]) => void;
}) {
    const [collapsed, setCollapsed] = useState<Record<number, boolean>>({});
    const set = (index: number, field: FieldDefinition, next: FieldValue, others: Record<string, unknown> = {}) =>
        onChange(
            value.map((item, at) =>
                at === index
                    ? {
                          ...item,
                          [field.name]: next as RepeaterItem[string],
                          ...(effectsOf(field, next, item) as RepeaterItem),
                          ...(others as RepeaterItem),
                      }
                    : item,
            ),
        );
    const move = (from: number, to: number) => {
        if (from === to) {
            return;
        }
        const next = [...value];
        const [moved] = next.splice(from, 1);
        next.splice(to, 0, moved);
        onChange(next);
        setCollapsed({});
    };
    // Only a card whose handle is held drags, so its fields' text can still be selected
    const [armed, setArmed] = useState<number | null>(null);
    const [dragging, setDragging] = useState<number | null>(null);
    const [over, setOver] = useState<number | null>(null);
    const endDrag = () => {
        setArmed(null);
        setDragging(null);
        setOver(null);
    };
    const remove = (index: number) => {
        onChange(value.filter((_, at) => at !== index));
        setCollapsed({});
    };
    const title = (item: RepeaterItem) => {
        const parts = itemLabel
            .map((name) =>
                shown(
                    fields.find((field) => field.name === name),
                    item[name],
                    { ...context, ...item },
                ),
            )
            .filter((part): part is string => part !== null);
        const named = itemLabelJoined ? parts.join(' - ') : parts[0];
        if (!named) {
            return __(newItemLabel);
        }
        return disabledBy && item[disabledBy] === false ? `${named} (${__('disabled')})` : named;
    };

    return (
        <div id={id} className="grid gap-3">
            {value.map((item, index) => {
                const scope = { ...context, ...item };
                const header = fields.filter((field) => headerFields.includes(field.name) && isVisible(field, scope));
                const body = fields.filter((field) => field.input.type !== 'hidden' && !headerFields.includes(field.name) && isVisible(field, scope));
                const expandable = body.length > 0;
                const open = expandable && (collapsed[index] === undefined ? !collapsedByDefault : !collapsed[index]);
                const ActionIcon = itemAction?.icon ? icons[itemAction.icon] : null;
                const showAction = itemAction && onAction && isVisible(itemAction, context);
                return (
                    <Collapsible key={index} open={open} onOpenChange={(next) => expandable && setCollapsed({ ...collapsed, [index]: !next })}>
                        <Card
                            className={cn(
                                'gap-0 py-0',
                                dragging === index && 'opacity-50',
                                over === index && dragging !== index && 'ring-2 ring-primary',
                            )}
                            draggable={reorderable && armed === index}
                            onDragStart={(event) => {
                                event.dataTransfer.effectAllowed = 'move';
                                event.dataTransfer.setData('text/plain', String(index));
                                setDragging(index);
                            }}
                            onDragOver={(event) => {
                                if (dragging === null) {
                                    return;
                                }
                                event.preventDefault();
                                event.dataTransfer.dropEffect = 'move';
                                setOver(index);
                            }}
                            onDrop={(event) => {
                                event.preventDefault();
                                if (dragging !== null) {
                                    move(dragging, index);
                                }
                                endDrag();
                            }}
                            onDragEnd={endDrag}
                        >
                            {/* On a phone its switches wrap to a row of their own, so the title keeps its room */}
                            <CardHeader className={cn('flex flex-wrap items-center gap-x-2 gap-y-1', expandable ? 'py-3' : 'py-2')}>
                                {reorderable && (
                                    <Button
                                        type="button"
                                        variant="ghost"
                                        size="icon-sm"
                                        className="cursor-grab active:cursor-grabbing"
                                        aria-label={__('Drag to reorder')}
                                        onPointerDown={() => setArmed(index)}
                                        onPointerUp={() => dragging === null && setArmed(null)}
                                    >
                                        <GripVertical />
                                    </Button>
                                )}
                                {expandable && (
                                    <CollapsibleTrigger asChild>
                                        <Button type="button" variant="ghost" size="icon-sm" aria-label={open ? __('Collapse') : __('Expand')}>
                                            <ChevronDown className={cn('transition-transform', !open && '-rotate-90')} />
                                        </Button>
                                    </CollapsibleTrigger>
                                )}
                                <CardTitle className="min-w-0 flex-1 truncate text-sm">{title(item)}</CardTitle>
                                {header.length > 0 && (
                                    <div className="flex items-center gap-x-5 gap-y-2 max-md:order-last max-md:basis-full max-md:flex-wrap max-md:pt-1 md:mr-2">
                                        {header.map((field) => (
                                            <label
                                                key={field.name}
                                                className="flex cursor-pointer items-center gap-2 text-sm whitespace-nowrap text-muted-foreground"
                                            >
                                                <Switch
                                                    size="sm"
                                                    checked={item[field.name] === true}
                                                    onCheckedChange={(checked) => set(index, field, checked)}
                                                />
                                                {__(field.label)}
                                            </label>
                                        ))}
                                    </div>
                                )}
                                <CardAction className="flex items-center gap-1 self-center">
                                    {showAction && (
                                        <Button
                                            type="button"
                                            variant="outline"
                                            size="sm"
                                            title={__(itemAction.tooltip ?? itemAction.label)}
                                            disabled={running === `${itemAction.name}:${index}`}
                                            onClick={() => onAction(itemAction, item, index)}
                                        >
                                            {running === `${itemAction.name}:${index}` ? <Spinner /> : ActionIcon && <ActionIcon />}
                                            {__(itemAction.label)}
                                        </Button>
                                    )}
                                    {reorderable && (
                                        <>
                                            <Button
                                                type="button"
                                                variant="ghost"
                                                size="icon-sm"
                                                aria-label={__('Move up')}
                                                disabled={index === 0}
                                                onClick={() => move(index, index - 1)}
                                            >
                                                <ArrowUp />
                                            </Button>
                                            <Button
                                                type="button"
                                                variant="ghost"
                                                size="icon-sm"
                                                aria-label={__('Move down')}
                                                disabled={index === value.length - 1}
                                                onClick={() => move(index, index + 1)}
                                            >
                                                <ArrowDown />
                                            </Button>
                                        </>
                                    )}
                                    {!fixed && !(keptWhen.length > 0 && isVisible({ visible_when: keptWhen }, item)) && (
                                        <Button type="button" variant="ghost" size="icon-sm" aria-label={__('Remove')} onClick={() => remove(index)}>
                                            <Trash2 />
                                        </Button>
                                    )}
                                </CardAction>
                            </CardHeader>
                            <CollapsibleContent>
                                <CardContent className="pb-4">
                                    <div className={cn('grid items-start gap-4', gridColumns[columns])}>
                                        {body.map((field) => (
                                            <div key={field.name} className={span(field)}>
                                                <FormField
                                                    field={{ ...field, name: `${name}.${index}.${field.name}` }}
                                                    value={editable(item[field.name])}
                                                    error={errors[`${name}.${index}.${field.name}`]}
                                                    errors={errors}
                                                    context={scope}
                                                    onChange={(next, others) => set(index, field, next, others)}
                                                />
                                            </div>
                                        ))}
                                    </div>
                                </CardContent>
                            </CollapsibleContent>
                        </Card>
                    </Collapsible>
                );
            })}
            {!fixed && addable && (
                <div>
                    <Button
                        type="button"
                        variant="outline"
                        size="sm"
                        onClick={() => {
                            // A new card opens, even where cards start collapsed
                            setCollapsed({ ...collapsed, [value.length]: false });
                            onChange([...value, { ...(itemDefaults as RepeaterItem) }]);
                        }}
                    >
                        <Plus />
                        {__(addLabel)}
                    </Button>
                </div>
            )}
        </div>
    );
}
