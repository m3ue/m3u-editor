import { Form, Head } from '@inertiajs/react';

import { type PageProps } from '@/wayfinder/pages';

import { AuthCard, submitOnEnter } from '@/components/auth-card';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import { Field, FieldError, FieldGroup, FieldLabel } from '@/components/ui/field';
import { Input } from '@/components/ui/input';
import { __ } from '@/lib/i18n';

export default function Login({ action }: PageProps<'auth/Login'>) {
    return (
        <AuthCard title={__('Sign in')}>
            <Head title={__('Sign in')} />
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
                            <Input
                                id="password"
                                name="password"
                                type="password"
                                autoComplete="current-password"
                                required
                            />
                            {errors.password && <FieldError>{errors.password}</FieldError>}
                        </Field>
                        <Field orientation="horizontal">
                            <Checkbox id="remember" name="remember" value="1" />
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
        </AuthCard>
    );
}
