import { Field, FieldError, FieldGroup, FieldLabel } from '@/components/ui/field';
import { Input } from '@/components/ui/input';
import { __ } from '@/lib/i18n';

/** A new password and its confirmation, for the profile and the forced change after sign-in. */
export function PasswordFields({ errors }: { errors: Record<string, string | undefined> }) {
    return (
        <FieldGroup>
            <Field data-invalid={!!errors.password}>
                <FieldLabel htmlFor="password">{__('New password')}</FieldLabel>
                <Input id="password" name="password" type="password" autoComplete="new-password" required />
                {errors.password && <FieldError>{errors.password}</FieldError>}
            </Field>
            <Field>
                <FieldLabel htmlFor="password_confirmation">{__('Confirm new password')}</FieldLabel>
                <Input
                    id="password_confirmation"
                    name="password_confirmation"
                    type="password"
                    autoComplete="new-password"
                    required
                />
            </Field>
        </FieldGroup>
    );
}
