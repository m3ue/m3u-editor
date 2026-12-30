use std::collections::HashSet;

use super::AuthConfig;
use crate::routing::HandlerId;
use crate::routing::table::RouteTable;

/// A page that authentication sends users to, which `#[laravel::auth::page(..)]` marks.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum __PageKind {
    /// Where [`Authenticate`](super::Authenticate) sends guests.
    Login,
    /// Where password reset emails link to, with the token in its path.
    ResetPassword,
    /// Where [`RedirectIfAuthenticated`](super::RedirectIfAuthenticated) sends logged-in users.
    Home,
    /// Where [`RequireVerifiedEmail`](super::RequireVerifiedEmail) sends users who haven't verified
    /// their email.
    VerificationNotice,
    /// Where verification emails link to, with the user's ID and a hash of their email in its path.
    VerifyEmail,
    ConfirmPassword,
    TwoFactorChallenge,
}

impl __PageKind {
    const fn attribute(self) -> &'static str {
        match self {
            Self::Login => "#[laravel::auth::page(login)]",
            Self::ResetPassword => "#[laravel::auth::page(reset_password)]",
            Self::Home => "#[laravel::auth::page(home)]",
            Self::VerificationNotice => "#[laravel::auth::page(verification_notice)]",
            Self::VerifyEmail => "#[laravel::auth::page(verify_email)]",
            Self::ConfirmPassword => "#[laravel::auth::page(confirm_password)]",
            Self::TwoFactorChallenge => "#[laravel::auth::page(two_factor_challenge)]",
        }
    }

    /// The parameters the page's route needs, for the links that open it, and an example route.
    const fn parameters(self) -> (&'static [&'static str], &'static str) {
        match self {
            Self::ResetPassword => (&["token"], "/reset-password/{token}"),
            Self::VerifyEmail => (&["id", "hash"], "/verify-email/{id}/{hash}"),
            Self::Login | Self::Home | Self::VerificationNotice | Self::ConfirmPassword | Self::TwoFactorChallenge => {
                (&[], "")
            }
        }
    }
}

/// A handler that `#[laravel::auth::page(..)]` marked, for discovery.
#[doc(hidden)]
#[derive(Debug)]
pub struct __Page {
    pub crate_name: &'static str,
    pub register: fn(&mut AuthConfig),
}

inventory::collect!(__Page);

/// A marked handler, and where it was marked, for startup errors.
#[derive(Debug, Clone, Copy)]
pub struct Page {
    pub handler: HandlerId,
    location: &'static str,
}

impl Page {
    /// Names the handler, its mark, and where it was marked, to start a startup error.
    fn describe(self, kind: __PageKind) -> String {
        format!(
            "`{}` is marked `{}` at {}",
            self.handler.name,
            kind.attribute(),
            self.location
        )
    }
}

/// The marked pages.
#[derive(Debug, Clone, Copy, Default)]
pub struct Pages {
    pub(crate) login: Option<Page>,
    pub reset_password: Option<Page>,
    pub(crate) home: Option<Page>,
    pub(crate) verification_notice: Option<Page>,
    pub verify_email: Option<Page>,
    pub(crate) confirm_password: Option<Page>,
    pub(crate) two_factor_challenge: Option<Page>,
}

impl Pages {
    fn slot(&mut self, kind: __PageKind) -> &mut Option<Page> {
        match kind {
            __PageKind::Login => &mut self.login,
            __PageKind::ResetPassword => &mut self.reset_password,
            __PageKind::Home => &mut self.home,
            __PageKind::VerificationNotice => &mut self.verification_notice,
            __PageKind::VerifyEmail => &mut self.verify_email,
            __PageKind::ConfirmPassword => &mut self.confirm_password,
            __PageKind::TwoFactorChallenge => &mut self.two_factor_challenge,
        }
    }

    fn marked(&self) -> impl Iterator<Item = (__PageKind, Page)> {
        [
            (__PageKind::Login, self.login),
            (__PageKind::ResetPassword, self.reset_password),
            (__PageKind::Home, self.home),
            (__PageKind::ConfirmPassword, self.confirm_password),
            (__PageKind::TwoFactorChallenge, self.two_factor_challenge),
            (__PageKind::VerificationNotice, self.verification_notice),
            (__PageKind::VerifyEmail, self.verify_email),
        ]
        .into_iter()
        .filter_map(|(kind, page)| Some((kind, page?)))
    }

    /// The problems with the marked pages' routes: a page that no route handles, and a page whose
    /// routes lack a parameter its links fill, such as the password reset page's `{token}`.
    pub fn check_routes(&self, routes: &RouteTable) -> Vec<String> {
        let mut problems = Vec::new();
        for (kind, page) in self.marked() {
            let uris: Vec<&str> = routes.uris_of(page.handler).collect();
            if uris.is_empty() {
                problems.push(format!("{}, but no route uses it", page.describe(kind)));
                continue;
            }

            let (parameters, example) = kind.parameters();
            if let Some(name) = parameters
                .iter()
                .find(|name| uris.iter().any(|uri| !uri.contains(&format!("{{{name}}}"))))
            {
                problems.push(format!(
                    "{}, so its route needs the `{{{name}}}` parameter, as in `{example}`",
                    page.describe(kind)
                ));
            }
        }

        problems
    }

    /// The problems with the verification pages, given whether the session guard's user type
    /// derives `MustVerifyEmail`: a verification page without the derive, or the derive without a
    /// page for its links to open.
    pub(crate) fn check_verification(&self, verifies_emails: bool) -> Vec<String> {
        if verifies_emails {
            return match self.verify_email {
                Some(_) => Vec::new(),
                None => vec![
                    "the session guard's user type derives `MustVerifyEmail`, so verification links need a page \
                     to open: mark the handler of a route such as `/verify-email/{id}/{hash}` \
                     `#[laravel::auth::page(verify_email)]`"
                        .to_owned(),
                ],
            };
        }

        [
            (__PageKind::VerificationNotice, self.verification_notice),
            (__PageKind::VerifyEmail, self.verify_email),
        ]
        .into_iter()
        .filter_map(|(kind, page)| {
            Some(format!(
                "{}, but the session guard's users don't verify their email: derive `MustVerifyEmail` for the \
                 user type",
                page?.describe(kind)
            ))
        })
        .collect()
    }
}

/// Collects the marked pages, from discovery.
#[derive(Debug, Default)]
pub(crate) struct Marks {
    pub(crate) pages: Pages,
    pub(crate) discovered: HashSet<String>,
    pub(crate) conflicts: Vec<String>,
}

impl Marks {
    pub(crate) fn mark(&mut self, kind: __PageKind, handler: HandlerId, location: &'static str) {
        match self.pages.slot(kind) {
            Some(page) if page.handler != handler => self.conflicts.push(format!(
                "`{}` at {} and `{}` at {} are both marked `{}`: mark one page of each kind",
                page.handler.name,
                page.location,
                handler.name,
                location,
                kind.attribute()
            )),
            Some(_) => {}
            slot @ None => *slot = Some(Page { handler, location }),
        }
    }
}
