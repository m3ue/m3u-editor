import { Form, Head, router } from '@inertiajs/react';
import { Copy, ShieldCheck, ShieldOff } from 'lucide-react';
import { useCallback, useEffect, useState } from 'react';
import { toast } from 'sonner';

import { type PageProps } from '@/wayfinder/pages';

import { useConfirmedPassword } from '@/components/confirm-password-dialog';
import { PasswordFields } from '@/components/password-fields';
import {
    AlertDialog,
    AlertDialogAction,
    AlertDialogCancel,
    AlertDialogContent,
    AlertDialogDescription,
    AlertDialogFooter,
    AlertDialogHeader,
    AlertDialogTitle,
} from '@/components/ui/alert-dialog';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardFooter, CardHeader, CardTitle } from '@/components/ui/card';
import { Field, FieldDescription, FieldError, FieldGroup, FieldLabel } from '@/components/ui/field';
import { Input } from '@/components/ui/input';
import { PageHeader } from '@/layouts/app-layout';
import { fetchJson } from '@/lib/http';
import { __ } from '@/lib/i18n';

/** The signed-in user's profile: their name and email, their password, and two-factor authentication. */
export default function Edit({ name, email, manages_password, two_factor }: PageProps<'profile/Edit'>) {
    return (
        <>
            <Head title={__('Profile')} />
            <PageHeader title={__('Profile')} />
            <div className="grid max-w-3xl gap-6 p-4">
                <ProfileInformation name={name} email={email} />
                {manages_password && <UpdatePassword />}
                {two_factor && <TwoFactorAuthentication enabled={two_factor.enabled} pending={two_factor.pending} />}
            </div>
        </>
    );
}

function ProfileInformation({ name, email }: { name: string; email: string }) {
    return (
        <Card>
            <Form action="/user/profile-information" method="put" options={{ preserveScroll: true }}>
                {({ errors, processing }) => (
                    <>
                        <CardHeader>
                            <CardTitle>{__('Profile information')}</CardTitle>
                            <CardDescription>{__('Update your profile information')}</CardDescription>
                        </CardHeader>
                        <CardContent>
                            <FieldGroup>
                                <Field data-invalid={!!errors.name}>
                                    <FieldLabel htmlFor="name">{__('Name')}</FieldLabel>
                                    <Input id="name" name="name" defaultValue={name} autoComplete="name" required />
                                    {errors.name && <FieldError>{errors.name}</FieldError>}
                                </Field>
                                <Field data-invalid={!!errors.email}>
                                    <FieldLabel htmlFor="email">{__('Email address')}</FieldLabel>
                                    <Input
                                        id="email"
                                        name="email"
                                        type="email"
                                        defaultValue={email}
                                        autoComplete="email"
                                        required
                                    />
                                    {errors.email && <FieldError>{errors.email}</FieldError>}
                                </Field>
                            </FieldGroup>
                        </CardContent>
                        <CardFooter className="mt-6">
                            <Button type="submit" disabled={processing}>
                                {__('Save')}
                            </Button>
                        </CardFooter>
                    </>
                )}
            </Form>
        </Card>
    );
}

function UpdatePassword() {
    return (
        <Card>
            <Form
                action="/user/password"
                method="put"
                options={{ preserveScroll: true }}
                resetOnSuccess
                resetOnError
            >
                {({ errors, processing }) => (
                    <>
                        <CardHeader>
                            <CardTitle>{__('Password')}</CardTitle>
                            <CardDescription>{__('Choose a new password of at least 8 characters.')}</CardDescription>
                        </CardHeader>
                        <CardContent>
                            <PasswordFields errors={errors} />
                        </CardContent>
                        <CardFooter className="mt-6">
                            <Button type="submit" disabled={processing}>
                                {__('Update password')}
                            </Button>
                        </CardFooter>
                    </>
                )}
            </Form>
        </Card>
    );
}

type Setup = { svg: string; secretKey: string };

/** Fortify's two-factor setup: enable, scan and confirm, then recovery codes; or turn it off. */
function TwoFactorAuthentication({ enabled, pending }: { enabled: boolean; pending: boolean }) {
    const { confirming, dialog } = useConfirmedPassword();
    const [setup, setSetup] = useState<Setup | null>(null);
    const [codes, setCodes] = useState<string[] | null>(null);
    const [code, setCode] = useState('');
    const [codeError, setCodeError] = useState<string | null>(null);
    const [processing, setProcessing] = useState(false);
    const [disabling, setDisabling] = useState(false);

    const loadSetup = useCallback(async () => {
        const [qr, secret] = await Promise.all([
            fetchJson('/user/two-factor-qr-code'),
            fetchJson('/user/two-factor-secret-key'),
        ]);
        if (qr.ok && secret.ok) {
            const { svg } = (await qr.json()) as { svg: string };
            const { secretKey } = (await secret.json()) as { secretKey: string };
            setSetup({ svg, secretKey });
        }
    }, []);

    const loadCodes = useCallback(async () => {
        const response = await fetchJson('/user/two-factor-recovery-codes');
        if (response.ok) {
            setCodes((await response.json()) as string[]);
        }
    }, []);

    // A setup left unconfirmed shows its QR code again (the password confirmation may have lapsed)
    useEffect(() => {
        if (pending && !setup) {
            void confirming(() => void loadSetup());
        }
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [pending]);

    const visit = (method: 'post' | 'delete', url: string, data: Record<string, string>, onSuccess?: () => void) => {
        setProcessing(true);
        router.visit(url, {
            method,
            data,
            preserveScroll: true,
            onSuccess,
            onError: (errors) => {
                const bag = (errors as Record<string, unknown>).confirmTwoFactorAuthentication as
                    | Record<string, string>
                    | undefined;
                setCodeError(errors.code ?? bag?.code ?? null);
            },
            onFinish: () => setProcessing(false),
        });
    };

    const enable = () =>
        confirming(() => visit('post', '/user/two-factor-authentication', {}, () => void loadSetup()));
    const confirm = () =>
        confirming(() =>
            visit('post', '/user/confirmed-two-factor-authentication', { code }, () => {
                setSetup(null);
                setCode('');
                setCodeError(null);
                void loadCodes();
            }),
        );
    const disable = () =>
        confirming(() =>
            visit('delete', '/user/two-factor-authentication', {}, () => {
                setSetup(null);
                setCodes(null);
            }),
        );
    const showCodes = () => confirming(() => void loadCodes());
    const regenerate = () =>
        confirming(() => visit('post', '/user/two-factor-recovery-codes', {}, () => void loadCodes()));

    return (
        <Card>
            <CardHeader>
                <CardTitle className="flex items-center gap-2">
                    {__('Two-factor authentication')}
                    {enabled ? (
                        <Badge variant="secondary">
                            <ShieldCheck />
                            {__('On')}
                        </Badge>
                    ) : (
                        <Badge variant="outline">
                            <ShieldOff />
                            {__('Off')}
                        </Badge>
                    )}
                </CardTitle>
                <CardDescription>
                    {__('Ask for a code from an authenticator app when signing in, as well as the password.')}
                </CardDescription>
            </CardHeader>
            <CardContent className="grid gap-4">
                {pending && setup && (
                    <div className="grid gap-4">
                        <p className="text-sm">
                            {__(
                                'Scan this QR code with your authenticator app, or enter the setup key, then enter the code it shows.',
                            )}
                        </p>
                        <div
                            className="w-fit rounded-md bg-white p-2"
                            // The server's own SVG of the setup URL
                            dangerouslySetInnerHTML={{ __html: setup.svg }}
                        />
                        <div className="flex items-center gap-2 text-sm">
                            <span className="text-muted-foreground">{__('Setup key')}</span>
                            <code className="rounded bg-muted px-2 py-1 font-mono">{setup.secretKey}</code>
                            <Button
                                size="icon-sm"
                                variant="ghost"
                                aria-label={__('Copy')}
                                onClick={() => {
                                    void navigator.clipboard.writeText(setup.secretKey);
                                    toast.success(__('Copied'));
                                }}
                            >
                                <Copy />
                            </Button>
                        </div>
                        <Field data-invalid={!!codeError} className="max-w-xs">
                            <FieldLabel htmlFor="two-factor-code">{__('Code')}</FieldLabel>
                            <Input
                                id="two-factor-code"
                                inputMode="numeric"
                                autoComplete="one-time-code"
                                maxLength={6}
                                value={code}
                                onChange={(event) => setCode(event.target.value)}
                                onKeyDown={(event) => {
                                    if (event.key === 'Enter') {
                                        event.preventDefault();
                                        confirm();
                                    }
                                }}
                            />
                            {codeError && <FieldError>{codeError}</FieldError>}
                        </Field>
                    </div>
                )}
                {codes && (
                    <div className="grid gap-2">
                        <FieldDescription>
                            {__(
                                'Store these recovery codes somewhere safe. Each one signs you in once if you lose your authenticator app.',
                            )}
                        </FieldDescription>
                        <div className="grid grid-cols-2 gap-1 rounded-md bg-muted p-3 font-mono text-sm">
                            {codes.map((recoveryCode) => (
                                <span key={recoveryCode}>{recoveryCode}</span>
                            ))}
                        </div>
                    </div>
                )}
            </CardContent>
            <CardFooter className="mt-6 flex flex-wrap gap-2">
                {!enabled && !pending && (
                    <Button onClick={enable} disabled={processing}>
                        {__('Enable')}
                    </Button>
                )}
                {pending && (
                    <>
                        <Button onClick={confirm} disabled={processing || !setup}>
                            {__('Confirm')}
                        </Button>
                        <Button variant="outline" onClick={disable} disabled={processing}>
                            {__('Cancel')}
                        </Button>
                    </>
                )}
                {enabled && (
                    <>
                        {codes ? (
                            <Button variant="outline" onClick={regenerate} disabled={processing}>
                                {__('Regenerate recovery codes')}
                            </Button>
                        ) : (
                            <Button variant="outline" onClick={showCodes} disabled={processing}>
                                {__('Show recovery codes')}
                            </Button>
                        )}
                        <Button variant="destructive" onClick={() => setDisabling(true)} disabled={processing}>
                            {__('Disable')}
                        </Button>
                    </>
                )}
            </CardFooter>
            <AlertDialog open={disabling} onOpenChange={setDisabling}>
                <AlertDialogContent>
                    <AlertDialogHeader>
                        <AlertDialogTitle>{__('Turn off two-factor authentication?')}</AlertDialogTitle>
                        <AlertDialogDescription>
                            {__('Signing in will ask only for your password, and your recovery codes stop working.')}
                        </AlertDialogDescription>
                    </AlertDialogHeader>
                    <AlertDialogFooter>
                        <AlertDialogCancel>{__('Cancel')}</AlertDialogCancel>
                        <AlertDialogAction variant="destructive" onClick={disable}>
                            {__('Disable')}
                        </AlertDialogAction>
                    </AlertDialogFooter>
                </AlertDialogContent>
            </AlertDialog>
            {dialog}
        </Card>
    );
}
