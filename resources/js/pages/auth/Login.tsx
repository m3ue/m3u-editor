import { Form, Head } from '@inertiajs/react';
import { LogIn } from 'lucide-react';

import { type PageProps } from '@/wayfinder/pages';

import { AuthCard, submitOnEnter } from '@/components/auth-card';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import { Field, FieldError, FieldGroup, FieldLabel } from '@/components/ui/field';
import { Input } from '@/components/ui/input';
import { Separator } from '@/components/ui/separator';
import { __ } from '@/lib/i18n';

export default function Login({ action, oidc }: PageProps<'auth/Login'>) {
    const sso = oidc && (
        <div className="flex flex-col gap-4">
            {!oidc.hide_form && (
                <div className="flex items-center gap-3 text-sm text-muted-foreground">
                    <Separator className="flex-1" />
                    {__('or')}
                    <Separator className="flex-1" />
                </div>
            )}
            <Button asChild className="w-full">
                <a href="/auth/oidc/redirect">
                    <LogIn />
                    {oidc.label}
                </a>
            </Button>
        </div>
    );

    return (
        <AuthCard title={__('Sign in')}>
            <Head title={__('Sign in')} />
            {oidc?.error && <p className="mb-4 text-center text-sm text-destructive">{__(oidc.error)}</p>}
            {oidc?.hide_form ? (
                sso
            ) : (
                <Form action={action} method="post" resetOnError={['password']} onKeyDown={submitOnEnter}>
                    {({ errors, processing }) => (
                        <FieldGroup>
                            <Field data-invalid={!!errors.login}>
                                <FieldLabel htmlFor="login">{__('Login')}</FieldLabel>
                                <Input id="login" name="login" autoComplete="username" required autoFocus />
                                {errors.login && <FieldError>{errors.login}</FieldError>}
                            </Field>
                            <Field data-invalid={!!errors.password}>
                                <FieldLabel htmlFor="password">{__('Password')}</FieldLabel>
                                <Input id="password" name="password" type="password" autoComplete="current-password" required />
                                {errors.password && <FieldError>{errors.password}</FieldError>}
                            </Field>
                            <Field orientation="horizontal">
                                <Checkbox id="remember" name="remember" value="1" defaultChecked />
                                <FieldLabel htmlFor="remember" className="font-normal">
                                    {__('Remember me')}
                                </FieldLabel>
                            </Field>
                            <Button type="submit" disabled={processing} className="w-full">
                                {__('Sign in')}
                            </Button>
                        </FieldGroup>
                    )}
                </Form>
            )}
            {!oidc?.hide_form && sso && <div className="mt-4">{sso}</div>}
        </AuthCard>
    );
}
