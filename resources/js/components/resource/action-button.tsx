import { Link, router, useForm } from '@inertiajs/react';
import { EllipsisVertical } from 'lucide-react';
import { type ComponentProps, type FormEvent, Fragment, useState } from 'react';
import { toast } from 'sonner';

import { useIsMobile } from '@/hooks/use-mobile';

import { playFrom } from '@/components/player/store';
import { openRecordSheet } from '@/components/resource/record-sheet-store';
import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuLabel,
    DropdownMenuSeparator,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { FieldGroup } from '@/components/ui/field';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type Action } from '@/wayfinder/pages';

import { type RowSelection } from './selection';

import { GroupModal, sectionsOf } from './action-modal';
import { effectsOf, type FieldValue, FormField, initialValue, isVisible, payload } from './form-field';
import { icons } from './icons';

type Target = {
    /** A row action's row: its key fills the URL's `{key}`. Keys are URL-safe. */
    rowKey?: string;
    /** A bulk action's rows, posted as `keys`. */
    keys?: string[];
    /** Select all's rows instead, posted as `selection`. */
    selection?: RowSelection;
    /** Where the action goes, over its own URL (a row's `Row::url`). */
    url?: string;
    /** A row action's row's form values (`Row::value`), over its fields' defaults. */
    values?: Record<string, unknown>;
    /** Shown, but it can't run (`Row::disable`). */
    disabled?: boolean;
    /** After the action succeeds (a bulk action clears the selection). */
    onSuccess?: () => void;
    size?: ComponentProps<typeof Button>['size'];
};

/** An action's button: it opens the action's dialog when it confirms or has a form, else runs it. */
export function ActionButton({
    action,
    rowKey,
    keys,
    selection,
    url: target,
    values,
    disabled,
    onSuccess,
    size = 'sm',
}: { action: Action } & Target) {
    const [open, setOpen] = useState(false);
    const url = target ?? (rowKey === undefined ? action.url : action.url.replace('{key}', rowKey));
    const Icon = action.icon ? icons[action.icon] : null;
    const label = __(action.label);
    const content = (
        <>
            {Icon && <Icon />}
            {!action.icon_only && label}
        </>
    );
    const buttonProps = {
        variant: action.variant,
        size: action.icon_only ? (size === 'sm' ? 'icon-sm' : 'icon') : size,
        'aria-label': label,
    } as const;

    const run = () => runAction(action, url, () => setOpen(true), keys, onSuccess, selection);

    const button = disabled ? (
        <Button {...buttonProps} disabled>
            {content}
        </Button>
    ) : action.link && action.fields.length === 0 ? (
        <Button {...buttonProps} asChild>
            <a href={url} target="_blank" rel="noopener">
                {content}
            </a>
        </Button>
    ) : action.slide_over ? (
        // A link, so a modified or middle click still opens the page itself
        <Button {...buttonProps} asChild>
            <a
                href={url}
                onClick={(event) => {
                    if (!opensElsewhere(event)) {
                        event.preventDefault();
                        run();
                    }
                }}
            >
                {content}
            </a>
        </Button>
    ) : (
        <Button {...buttonProps} onClick={run}>
            {content}
        </Button>
    );

    return (
        <>
            {action.icon_only ? (
                <Tooltip>
                    <TooltipTrigger asChild>{button}</TooltipTrigger>
                    <TooltipContent>{label}</TooltipContent>
                </Tooltip>
            ) : (
                button
            )}
            {open && (
                <ActionDialog
                    action={action}
                    url={url}
                    rowKey={rowKey}
                    keys={keys}
                    selection={selection}
                    values={values}
                    onClose={() => setOpen(false)}
                    onSuccess={() => {
                        setOpen(false);
                        onSuccess?.();
                    }}
                />
            )}
        </>
    );
}

/** A click the browser should take somewhere else itself: a new tab or window, or a download. */
export function opensElsewhere(event: { metaKey: boolean; ctrlKey: boolean; shiftKey: boolean; altKey: boolean; button: number }): boolean {
    return event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || event.button !== 0;
}

/** Runs an action: a stream in the floating player, a page in a record sheet, its dialog when it confirms or has a form, else the request. */
export function runAction(action: Action, url: string, openDialog: () => void, keys?: string[], onSuccess?: () => void, selection?: RowSelection) {
    if (action.play) {
        playFrom(url);
    } else if (action.slide_over) {
        openRecordSheet(url);
    } else if (action.confirm || action.fields.length > 0) {
        openDialog();
    } else {
        router.visit(url, {
            method: action.method,
            data: keys ? { keys, ...(selection ? { selection } : {}) } : {},
            preserveScroll: true,
            onSuccess,
        });
    }
}

/** Room for the form: a confirmation stays narrow, a long form (or a checkbox grid) gets wide. */
function dialogWidth(action: Action): string | undefined {
    if (action.fields.some((field) => field.input.type === 'summary')) {
        return 'sm:max-w-xl';
    }
    if (action.fields.some((field) => field.input.type === 'tmdb_search' || field.input.type === 'stream_picker')) {
        return 'sm:max-w-3xl';
    }
    if (action.fields.some((field) => field.input.type === 'checkboxes') || action.fields.length > 4) {
        return 'sm:max-w-2xl';
    }
    return action.fields.length > 0 ? 'sm:max-w-lg' : undefined;
}

/** The action's confirmation and form. */
export function ActionDialog({
    action: given,
    url,
    rowKey,
    keys,
    selection,
    values,
    onClose,
    onSuccess,
}: {
    action: Action;
    url: string;
    /** A row action's row, whose key fills the `{key}` of a field's own route. */
    rowKey?: string;
    keys?: string[];
    /** Select all's rows instead, posted as `selection`. */
    selection?: RowSelection;
    values?: Record<string, unknown>;
    onClose: () => void;
    onSuccess: () => void;
}) {
    const action = rowKey === undefined ? given : withRowKey(given, rowKey);
    const initial: Record<string, FieldValue | string[]> = Object.fromEntries(
        action.fields.map((field) => [field.name, initialValue(field, values)]),
    );
    if (keys) {
        initial.keys = keys;
    }
    if (selection) {
        (initial as Record<string, unknown>).selection = selection;
    }
    const form = useForm(initial);
    const errors = form.errors as Record<string, string | undefined>;
    const uploads = action.fields.some((field) => field.input.type === 'file');

    const visible = action.fields.filter((field) => isVisible(field, form.data));

    const submit = (event: FormEvent) => {
        event.preventDefault();
        // A link with a form (an export's options) opens its URL with the values, in a new tab.
        if (action.link) {
            const query = new URLSearchParams();
            Object.entries(payload(action.fields, form.data)).forEach(([name, value]) =>
                (Array.isArray(value) ? value : [value]).forEach((item) =>
                    query.append(Array.isArray(value) ? `${name}[]` : name, String(item ?? '')),
                ),
            );
            window.open(`${url}${url.includes('?') ? '&' : '?'}${query}`, '_blank', 'noopener');
            onClose();
            return;
        }
        form.transform((data) => payload(action.fields, data));
        form.submit(action.method, url, {
            preserveScroll: true,
            forceFormData: uploads,
            onSuccess,
            onHttpException: (response) => {
                if (uploads && response.status === 413) {
                    toast.error(__('Upload failed'), {
                        description: __('The file exceeds the server upload limit.'),
                    });
                    return false;
                }
                toast.error(__('Request failed'), {
                    description: __('The server returned an unexpected error (:status). Please try again.', {
                        status: String(response.status),
                    }),
                });
                return false;
            },
            onNetworkError: () => {
                toast.error(uploads ? __('Upload failed') : __('Request failed'), {
                    description: uploads
                        ? __('The connection was reset while uploading. The file may exceed the server upload limit.')
                        : __('The server could not be reached. Please try again.'),
                });
                return false;
            },
        });
    };

    return (
        <Dialog open onOpenChange={(open) => !open && onClose()}>
            <DialogContent scrollBody className={cn('max-h-[calc(100svh-2rem)]', dialogWidth(action))}>
                <form onSubmit={submit} className="grid gap-6">
                    <DialogHeader>
                        <DialogTitle>{__(action.confirm?.title ?? action.label)}</DialogTitle>
                        {action.confirm?.description && <DialogDescription>{__(action.confirm.description)}</DialogDescription>}
                    </DialogHeader>
                    {visible.length > 0 && (
                        <FieldGroup>
                            {visible.map((field) => (
                                <FormField
                                    key={field.name}
                                    field={field}
                                    value={form.data[field.name] as FieldValue}
                                    error={errors[field.name]}
                                    context={form.data}
                                    onChange={(value, others) =>
                                        form.setData((data) => ({
                                            ...data,
                                            [field.name]: value,
                                            ...(effectsOf(field, value, data) as Record<string, FieldValue>),
                                            ...(others as Record<string, FieldValue>),
                                        }))
                                    }
                                />
                            ))}
                        </FieldGroup>
                    )}
                    {errors.keys && <p className="text-sm text-destructive">{errors.keys}</p>}
                    <DialogFooter>
                        <Button type="button" variant="outline" onClick={onClose}>
                            {__(action.view_only ? 'Close' : 'Cancel')}
                        </Button>
                        {!action.view_only && (
                            <Button type="submit" variant={action.variant === 'destructive' ? 'destructive' : 'default'} disabled={form.processing}>
                                {__(action.confirm?.submit_label ?? action.label)}
                            </Button>
                        )}
                    </DialogFooter>
                </form>
            </DialogContent>
        </Dialog>
    );
}

/** The action with its fields' routes (a stream picker's) for the row. */
function withRowKey(action: Action, rowKey: string): Action {
    if (!action.fields.some((field) => field.input.type === 'stream_picker')) {
        return action;
    }
    return {
        ...action,
        fields: action.fields.map((field) =>
            field.input.type === 'stream_picker' ? { ...field, input: { ...field.input, url: field.input.url.replace('{key}', rowKey) } } : field,
        ),
    };
}

/** A page's header actions, for `PageHeader`'s `actions`: buttons, or a menu on small screens. */
/** The header's standard actions, drawn as icon buttons in this order (with their usual icon). */
const STANDARD_ACTIONS: Record<string, { order: number; icon: NonNullable<Action['icon']> }> = {
    back: { order: 0, icon: 'arrow-left' },
    view: { order: 1, icon: 'eye' },
    edit: { order: 2, icon: 'pencil' },
    delete: { order: 3, icon: 'trash2' },
    detach: { order: 3, icon: 'trash2' },
    remove: { order: 3, icon: 'trash2' },
    create: { order: 4, icon: 'plus' },
};

/**
 * A page header's actions, kept compact: its menus, with every other action in its plain
 * three-dot menu (or a "More actions" menu when it has none), then the standard ones as icon buttons: Back first, then View, Edit and Delete, then
 * Create.
 */
export function HeaderActions({
    actions,
    values,
    onSuccess,
}: {
    actions: Action[];
    /** The actions' forms' starting values (a record's). */
    values?: Record<string, unknown>;
    /** After an action succeeds (a record sheet closes). */
    onSuccess?: () => void;
}) {
    const standard = actions
        .filter((action) => action.children.length === 0 && STANDARD_ACTIONS[action.name])
        .sort((a, b) => STANDARD_ACTIONS[a.name].order - STANDARD_ACTIONS[b.name].order)
        .map((action) => ({ ...action, icon: action.icon ?? STANDARD_ACTIONS[action.name].icon, icon_only: true }));
    const back = standard.filter((action) => action.name === 'back');
    // Play is the page's main thing to do, so it stays a labeled button of its own.
    const play = actions.filter((action) => action.play && action.children.length === 0).map((action) => ({ ...action, icon_only: false }));
    const loose = actions.filter((action) => action.children.length === 0 && !action.play && !STANDARD_ACTIONS[action.name]);
    // The other actions join the page's own plain three-dot menu when it has one, rather than a second
    const plain = actions.find((action) => action.children.length > 0 && !action.modal && (action.icon === null || action.icon === 'ellipsis'));
    const groups = actions
        .filter((action) => action.children.length > 0)
        .map((action) => (action === plain ? { ...action, children: [...loose, ...action.children] } : action));
    const others = plain ? [] : loose;
    const button = (action: Action) => (
        <ActionButton key={action.name} action={action} values={values} disabled={action.disabled} onSuccess={onSuccess} />
    );
    const isMobile = useIsMobile();

    // A phone keeps Back, Play and Create as buttons and puts the rest in one menu
    if (isMobile) {
        const create = standard.filter((action) => action.name === 'create');
        const rest = actions.filter((action) => action.name !== 'back' && !(action.play && action.children.length === 0) && action.name !== 'create');
        return (
            <div className="flex items-center gap-1">
                {back.map(button)}
                {play.map((action) => button({ ...action, icon_only: true }))}
                {rest.length > 0 && (
                    <ActionMenu
                        actions={[]}
                        sections={menuSections(
                            rest.map((action) =>
                                STANDARD_ACTIONS[action.name] ? { ...action, icon: action.icon ?? STANDARD_ACTIONS[action.name].icon } : action,
                            ),
                        )}
                        label={__('More actions')}
                        values={values}
                        onSuccess={onSuccess}
                    />
                )}
                {create.map(button)}
            </div>
        );
    }

    return (
        <div className="flex items-center gap-1">
            {back.map(button)}
            {play.map(button)}
            {groups.map((action) =>
                action.modal ? (
                    <GroupModal key={action.name} group={action} values={values} />
                ) : (
                    <ActionMenu
                        key={action.name}
                        actions={action.children}
                        label={action.label}
                        icon={action.icon}
                        values={values}
                        onSuccess={onSuccess}
                        disabled={action.children.filter((child) => child.disabled).map((child) => child.name)}
                    />
                ),
            )}
            {others.length > 0 && (
                <ActionMenu
                    actions={others}
                    label={__('More actions')}
                    values={values}
                    onSuccess={onSuccess}
                    disabled={others.filter((action) => action.disabled).map((action) => action.name)}
                />
            )}
            {standard.filter((action) => action.name !== 'back').map(button)}
        </div>
    );
}

/** A heading's actions in a menu of several. */
export type MenuSection = { label?: string; actions: Action[] };

const DESTRUCTIVE_STANDARD = ['delete', 'detach', 'remove'];

/**
 * A page's or row's actions as one menu, for a phone: the plain actions first, then each group
 * under its label (a modal group's under its own sections), and Delete (or Detach, Remove) last.
 */
export function menuSections(items: Action[], childrenOf: (group: Action) => Action[] = (group) => group.children): MenuSection[] {
    const plain = items.filter((action) => action.children.length === 0);
    const sections: MenuSection[] = [{ actions: plain.filter((action) => !DESTRUCTIVE_STANDARD.includes(action.name)) }];
    for (const group of items.filter((action) => action.children.length > 0)) {
        const children = childrenOf(group);
        if (group.modal) {
            sections.push(...sectionsOf(children).map((section) => ({ label: section.label, actions: section.actions })));
        } else {
            sections.push({ label: group.label, actions: children });
        }
    }
    sections.push({ actions: plain.filter((action) => DESTRUCTIVE_STANDARD.includes(action.name)) });
    return sections.filter((section) => section.actions.length > 0);
}

/** A menu of actions (an action group, or the header's actions on small screens). */
export function ActionMenu({
    actions,
    label,
    icon = 'ellipsis',
    rowKey,
    keys,
    onSuccess,
    labeled = false,
    urls = {},
    values,
    disabled = [],
    triggerClassName,
    sections,
}: {
    actions: Action[];
    /** The actions under headings instead (a phone's single menu of a page's or row's groups). */
    sections?: MenuSection[];
    label: string;
    icon?: Action['icon'];
    rowKey?: string;
    /** A bulk menu's rows, posted as `keys`. */
    keys?: string[];
    /** After an action succeeds (a bulk menu clears the selection). */
    onSuccess?: () => void;
    /** A button with its label (a bulk menu), not an icon. */
    labeled?: boolean;
    /** Where each action goes for the row, over its own URL. */
    urls?: Record<string, string>;
    values?: Record<string, unknown>;
    /** The actions shown but not usable. */
    disabled?: string[];
    triggerClassName?: string;
}) {
    const [dialog, setDialog] = useState<Action | null>(null);
    const Trigger = (icon && icons[icon]) || EllipsisVertical;
    const urlOf = (action: Action) => urls[action.name] ?? (rowKey === undefined ? action.url : action.url.replace('{key}', rowKey));

    const item = (action: Action) => {
        const Icon = action.icon ? icons[action.icon] : null;
        const url = urlOf(action);
        const content = (
            <>
                {Icon && <Icon />}
                {__(action.label)}
            </>
        );

        return action.link && action.fields.length === 0 ? (
            <DropdownMenuItem key={action.name} disabled={action.disabled || disabled.includes(action.name)} asChild>
                <a href={url} target="_blank" rel="noopener">
                    {content}
                </a>
            </DropdownMenuItem>
        ) : (
            <DropdownMenuItem
                key={action.name}
                disabled={action.disabled || disabled.includes(action.name)}
                variant={action.variant === 'destructive' ? 'destructive' : 'default'}
                onSelect={() => runAction(action, url, () => setDialog(action), keys, onSuccess)}
            >
                {content}
            </DropdownMenuItem>
        );
    };

    return (
        <>
            {/* Not modal, so a dialog opened from it doesn't inherit its pointer lock */}
            <DropdownMenu modal={false}>
                <Tooltip>
                    <TooltipTrigger asChild>
                        <DropdownMenuTrigger asChild>
                            {labeled ? (
                                <Button variant="outline" size="sm" className={triggerClassName}>
                                    {icon && <Trigger />}
                                    {label}
                                </Button>
                            ) : (
                                <Button variant="ghost" size="icon-sm" className={triggerClassName} aria-label={label}>
                                    <Trigger />
                                </Button>
                            )}
                        </DropdownMenuTrigger>
                    </TooltipTrigger>
                    <TooltipContent>{label}</TooltipContent>
                </Tooltip>
                <DropdownMenuContent align="end" className="min-w-44">
                    {(sections ?? [{ actions }]).map((section, index) => (
                        <Fragment key={section.label ?? index}>
                            {index > 0 && <DropdownMenuSeparator />}
                            {section.label && <DropdownMenuLabel className="text-xs text-muted-foreground">{__(section.label)}</DropdownMenuLabel>}
                            {section.actions.map(item)}
                        </Fragment>
                    ))}
                </DropdownMenuContent>
            </DropdownMenu>
            {dialog && (
                <ActionDialog
                    action={dialog}
                    url={urlOf(dialog)}
                    rowKey={rowKey}
                    keys={keys}
                    values={values}
                    onClose={() => setDialog(null)}
                    onSuccess={() => {
                        setDialog(null);
                        onSuccess?.();
                    }}
                />
            )}
        </>
    );
}

/**
 * A page header's icon button for a page that draws its own (a back link, a refresh), with its
 * label as the tooltip, as the header's actions are drawn.
 */
export function HeaderIconButton({
    label,
    href,
    download,
    variant = 'outline',
    children,
    ...props
}: { label: string; href?: string; download?: boolean } & ComponentProps<typeof Button>) {
    const button = href ? (
        <Button variant={variant} size="icon-sm" aria-label={label} asChild {...props}>
            {download ? <a href={href}>{children}</a> : <Link href={href}>{children}</Link>}
        </Button>
    ) : (
        <Button variant={variant} size="icon-sm" aria-label={label} {...props}>
            {children}
        </Button>
    );

    return (
        <Tooltip>
            <TooltipTrigger asChild>{button}</TooltipTrigger>
            <TooltipContent>{label}</TooltipContent>
        </Tooltip>
    );
}
