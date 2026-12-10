import { router, useForm } from '@inertiajs/react';
import { EllipsisVertical } from 'lucide-react';
import { type ComponentProps, type FormEvent, useState } from 'react';

import { Button } from '@/components/ui/button';
import {
    Dialog,
    DialogContent,
    DialogDescription,
    DialogFooter,
    DialogHeader,
    DialogTitle,
} from '@/components/ui/dialog';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { FieldGroup } from '@/components/ui/field';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type Action } from '@/wayfinder/pages';

import { type FieldValue, FormField, initialValue, isVisible } from './form-field';
import { icons } from './icons';

type Target = {
    /** A row action's row: its key fills the URL's `{key}`. Keys are URL-safe. */
    rowKey?: string;
    /** A bulk action's rows, posted as `keys`. */
    keys?: string[];
    /** A row action's row's form values (`Row::value`), over its fields' defaults. */
    values?: Record<string, unknown>;
    /** After the action succeeds (a bulk action clears the selection). */
    onSuccess?: () => void;
    size?: ComponentProps<typeof Button>['size'];
};

/** An action's button: it opens the action's dialog when it confirms or has a form, else runs it. */
export function ActionButton({ action, rowKey, keys, values, onSuccess, size = 'sm' }: { action: Action } & Target) {
    const [open, setOpen] = useState(false);
    const url = rowKey === undefined ? action.url : action.url.replace('{key}', rowKey);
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

    const run = () => runAction(action, url, () => setOpen(true), keys, onSuccess);

    const button = action.link ? (
        <Button {...buttonProps} asChild>
            <a href={url} target="_blank" rel="noopener">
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
                    keys={keys}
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

/** Runs an action: its dialog when it confirms or has a form, else the request. */
export function runAction(
    action: Action,
    url: string,
    openDialog: () => void,
    keys?: string[],
    onSuccess?: () => void,
) {
    if (action.confirm || action.fields.length > 0) {
        openDialog();
    } else {
        router.visit(url, { method: action.method, data: keys ? { keys } : {}, preserveScroll: true, onSuccess });
    }
}

/** Room for the form: a confirmation stays narrow, a long form (or a checkbox grid) gets wide. */
function dialogWidth(action: Action): string | undefined {
    if (action.fields.some((field) => field.input.type === 'checkboxes') || action.fields.length > 4) {
        return 'sm:max-w-2xl';
    }
    return action.fields.length > 0 ? 'sm:max-w-lg' : undefined;
}

/** The action's confirmation and form. */
export function ActionDialog({
    action,
    url,
    keys,
    values,
    onClose,
    onSuccess,
}: {
    action: Action;
    url: string;
    keys?: string[];
    values?: Record<string, unknown>;
    onClose: () => void;
    onSuccess: () => void;
}) {
    const initial: Record<string, FieldValue | string[]> = Object.fromEntries(
        action.fields.map((field) => [field.name, initialValue(field, values)]),
    );
    if (keys) {
        initial.keys = keys;
    }
    const form = useForm(initial);
    const errors = form.errors as Record<string, string | undefined>;
    const uploads = action.fields.some((field) => field.input.type === 'file');

    const visible = action.fields.filter((field) => isVisible(field, form.data));

    const submit = (event: FormEvent) => {
        event.preventDefault();
        // Hidden fields aren't sent, as Filament leaves hidden fields out of its data
        const hidden = action.fields.filter((field) => !isVisible(field, form.data)).map((field) => field.name);
        form.transform((data) => Object.fromEntries(Object.entries(data).filter(([name]) => !hidden.includes(name))));
        form.submit(action.method, url, { preserveScroll: true, forceFormData: uploads, onSuccess });
    };

    return (
        <Dialog open onOpenChange={(open) => !open && onClose()}>
            <DialogContent
                className={cn('max-h-[calc(100svh-2rem)] overflow-x-hidden overflow-y-auto', dialogWidth(action))}
            >
                <form onSubmit={submit} className="grid gap-6">
                    <DialogHeader>
                        <DialogTitle>{__(action.confirm?.title ?? action.label)}</DialogTitle>
                        {action.confirm?.description && (
                            <DialogDescription>{__(action.confirm.description)}</DialogDescription>
                        )}
                    </DialogHeader>
                    {visible.length > 0 && (
                        <FieldGroup>
                            {visible.map((field) => (
                                <FormField
                                    key={field.name}
                                    field={field}
                                    value={form.data[field.name] as FieldValue}
                                    error={errors[field.name]}
                                    onChange={(value) => form.setData(field.name, value)}
                                />
                            ))}
                        </FieldGroup>
                    )}
                    {errors.keys && <p className="text-sm text-destructive">{errors.keys}</p>}
                    <DialogFooter>
                        <Button type="button" variant="outline" onClick={onClose}>
                            {__('Cancel')}
                        </Button>
                        <Button
                            type="submit"
                            variant={action.variant === 'destructive' ? 'destructive' : 'default'}
                            disabled={form.processing}
                        >
                            {__(action.confirm?.submit_label ?? action.label)}
                        </Button>
                    </DialogFooter>
                </form>
            </DialogContent>
        </Dialog>
    );
}

/** A page's header actions, for `PageHeader`'s `actions`: buttons, or a menu on small screens. */
export function HeaderActions({ actions }: { actions: Action[] }) {
    const [dialog, setDialog] = useState<Action | null>(null);

    return (
        <>
            <div className="hidden items-center gap-2 md:flex">
                {actions.map((action) => (
                    <ActionButton key={action.name} action={action} />
                ))}
            </div>
            {/* Not modal, so a dialog opened from it doesn't inherit its pointer lock */}
            <DropdownMenu modal={false}>
                <DropdownMenuTrigger asChild>
                    <Button variant="ghost" size="icon-sm" className="md:hidden" aria-label={__('Actions')}>
                        <EllipsisVertical />
                    </Button>
                </DropdownMenuTrigger>
                <DropdownMenuContent align="end" className="min-w-44">
                    {actions.map((action) => {
                        const Icon = action.icon ? icons[action.icon] : null;
                        const content = (
                            <>
                                {Icon && <Icon />}
                                {__(action.label)}
                            </>
                        );

                        return action.link ? (
                            <DropdownMenuItem key={action.name} asChild>
                                <a href={action.url} target="_blank" rel="noopener">
                                    {content}
                                </a>
                            </DropdownMenuItem>
                        ) : (
                            <DropdownMenuItem
                                key={action.name}
                                variant={action.variant === 'destructive' ? 'destructive' : 'default'}
                                onSelect={() => runAction(action, action.url, () => setDialog(action))}
                            >
                                {content}
                            </DropdownMenuItem>
                        );
                    })}
                </DropdownMenuContent>
            </DropdownMenu>
            {dialog && (
                <ActionDialog
                    action={dialog}
                    url={dialog.url}
                    onClose={() => setDialog(null)}
                    onSuccess={() => setDialog(null)}
                />
            )}
        </>
    );
}
