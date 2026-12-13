import { type FormEvent, useState } from 'react';

import { Button } from '@/components/ui/button';
import {
    Dialog,
    DialogContent,
    DialogDescription,
    DialogFooter,
    DialogHeader,
    DialogTitle,
} from '@/components/ui/dialog';
import { Field, FieldError, FieldLabel } from '@/components/ui/field';
import { Input } from '@/components/ui/input';
import { Spinner } from '@/components/ui/spinner';
import { fetchJson } from '@/lib/http';
import { __ } from '@/lib/i18n';

/**
 * Runs a change that needs the password confirmed (Fortify's `password.confirm`): at once when it
 * was confirmed lately, else after asking for it in a dialog.
 */
export function useConfirmedPassword() {
    const [pending, setPending] = useState<(() => void) | null>(null);

    async function confirming(action: () => void) {
        const response = await fetchJson('/user/confirmed-password-status');
        const status = response.ok ? ((await response.json()) as { confirmed: boolean }) : { confirmed: false };
        if (status.confirmed) {
            action();
        } else {
            setPending(() => action);
        }
    }

    const dialog = (
        <ConfirmPasswordDialog
            open={pending !== null}
            onCancel={() => setPending(null)}
            onConfirmed={() => {
                const action = pending;
                setPending(null);
                action?.();
            }}
        />
    );

    return { confirming, dialog };
}

function ConfirmPasswordDialog({
    open,
    onCancel,
    onConfirmed,
}: {
    open: boolean;
    onCancel: () => void;
    onConfirmed: () => void;
}) {
    const [password, setPassword] = useState('');
    const [error, setError] = useState<string | null>(null);
    const [processing, setProcessing] = useState(false);

    async function submit(event: FormEvent) {
        event.preventDefault();
        setProcessing(true);
        const response = await fetchJson('/user/confirm-password', {
            method: 'POST',
            body: JSON.stringify({ password }),
        });
        setProcessing(false);
        if (response.ok) {
            setPassword('');
            setError(null);
            onConfirmed();
            return;
        }
        const body = (await response.json().catch(() => ({}))) as { errors?: { password?: string[] } };
        setError(body.errors?.password?.[0] ?? __('The provided password was incorrect.'));
    }

    return (
        <Dialog
            open={open}
            onOpenChange={(next) => {
                if (!next) {
                    setPassword('');
                    setError(null);
                    onCancel();
                }
            }}
        >
            <DialogContent scrollBody className="max-h-[calc(100svh-2rem)] sm:max-w-md">
                <form onSubmit={submit} className="grid gap-4">
                    <DialogHeader>
                        <DialogTitle>{__('Confirm password')}</DialogTitle>
                        <DialogDescription>{__('Please confirm your password to continue.')}</DialogDescription>
                    </DialogHeader>
                    <Field data-invalid={!!error}>
                        <FieldLabel htmlFor="confirm-password">{__('Password')}</FieldLabel>
                        <Input
                            id="confirm-password"
                            type="password"
                            autoComplete="current-password"
                            value={password}
                            onChange={(event) => setPassword(event.target.value)}
                            required
                            autoFocus
                        />
                        {error && <FieldError>{error}</FieldError>}
                    </Field>
                    <DialogFooter>
                        <Button type="submit" disabled={processing}>
                            {processing && <Spinner />}
                            {__('Confirm')}
                        </Button>
                    </DialogFooter>
                </form>
            </DialogContent>
        </Dialog>
    );
}
