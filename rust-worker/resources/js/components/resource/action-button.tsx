import { router, useForm } from '@inertiajs/react';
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
import { FieldGroup } from '@/components/ui/field';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { __ } from '@/lib/i18n';
import { type Action } from '@/wayfinder/pages';

import { type FieldValue, FormField, initialValue } from './form-field';
import { icons } from './icons';

type Target = {
    /** A row action's row: its key fills the URL's `{key}`. Keys are URL-safe. */
    rowKey?: string;
    /** A bulk action's rows, posted as `keys`. */
    keys?: string[];
    /** After the action succeeds (a bulk action clears the selection). */
    onSuccess?: () => void;
    size?: ComponentProps<typeof Button>['size'];
};

/** An action's button: it opens the action's dialog when it confirms or has a form, else runs it. */
export function ActionButton({ action, rowKey, keys, onSuccess, size = 'sm' }: { action: Action } & Target) {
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

    const run = () => {
        if (action.confirm || action.fields.length > 0) {
            setOpen(true);
        } else {
            router.visit(url, { method: action.method, data: keys ? { keys } : {}, preserveScroll: true, onSuccess });
        }
    };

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

/** The action's confirmation and form. */
function ActionDialog({
    action,
    url,
    keys,
    onClose,
    onSuccess,
}: {
    action: Action;
    url: string;
    keys?: string[];
    onClose: () => void;
    onSuccess: () => void;
}) {
    const initial: Record<string, FieldValue | string[]> = Object.fromEntries(
        action.fields.map((field) => [field.name, initialValue(field)]),
    );
    if (keys) {
        initial.keys = keys;
    }
    const form = useForm(initial);
    const errors = form.errors as Record<string, string | undefined>;
    const uploads = action.fields.some((field) => field.input.type === 'file');

    const submit = (event: FormEvent) => {
        event.preventDefault();
        form.submit(action.method, url, { preserveScroll: true, forceFormData: uploads, onSuccess });
    };

    return (
        <Dialog open onOpenChange={(open) => !open && onClose()}>
            <DialogContent>
                <form onSubmit={submit} className="grid gap-6">
                    <DialogHeader>
                        <DialogTitle>{__(action.confirm?.title ?? action.label)}</DialogTitle>
                        {action.confirm?.description && (
                            <DialogDescription>{__(action.confirm.description)}</DialogDescription>
                        )}
                    </DialogHeader>
                    {action.fields.length > 0 && (
                        <FieldGroup>
                            {action.fields.map((field) => (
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

/** A page's header actions, for `PageHeader`'s `actions`. */
export function HeaderActions({ actions }: { actions: Action[] }) {
    return (
        <>
            {actions.map((action) => (
                <ActionButton key={action.name} action={action} />
            ))}
        </>
    );
}
