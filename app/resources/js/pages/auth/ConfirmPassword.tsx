import { Form, Head } from '@inertiajs/react';

import { AuthCard, submitOnEnter } from '@/components/auth-card';
import { Button } from '@/components/ui/button';
import { Field, FieldError, FieldGroup, FieldLabel } from '@/components/ui/field';
import { Input } from '@/components/ui/input';
import { __ } from '@/lib/i18n';

/** The password again, before a change that needs it (two-factor authentication's setup). */
export default function ConfirmPassword() {
    return (
        <AuthCard title={__('Confirm password')} description={__('Please confirm your password to continue.')}>
            <Head title={__('Confirm password')} />
            <Form action="/user/confirm-password" method="post" resetOnError onKeyDown={submitOnEnter}>
                {({ errors, processing }) => (
                    <FieldGroup>
                        <Field data-invalid={!!errors.password}>
                            <FieldLabel htmlFor="password">{__('Password')}</FieldLabel>
                            <Input
                                id="password"
                                name="password"
                                type="password"
                                autoComplete="current-password"
                                required
                                autoFocus
                            />
                            {errors.password && <FieldError>{errors.password}</FieldError>}
                        </Field>
                        <Button type="submit" disabled={processing} className="w-full">
                            {__('Confirm')}
                        </Button>
                    </FieldGroup>
                )}
            </Form>
        </AuthCard>
    );
}
