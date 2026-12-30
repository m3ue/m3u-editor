//! `laravel::validation`, which the `laravel-rust` package documents.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::hash::{BuildHasher, Hash};
use std::sync::LazyLock;

use axum::body::Body;
use axum::extract::FromRequest;

use indexmap::{IndexMap, IndexSet};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::http::Request;
use crate::http::input::InputKind;
pub use crate::http::input::{InputNumber, InputObject, InputValue};

pub(crate) mod invalid_input;
#[doc(inline)]
pub use crate::__invalid as invalid;
pub use invalid_input::InvalidInput;

mod validation_error;
pub use validation_error::ValidationError;

mod addresses;
#[doc(hidden)]
pub use addresses::valid_email;
mod collections;
pub(crate) mod decoded;
mod passwords;
pub use laravel_core::validation::Sometimes;
pub use passwords::PasswordRule;
mod dates;
mod files;
#[doc(hidden)]
pub mod messages;
mod numeric;
pub use numeric::Number;
mod presence;
mod query;
pub use query::{Lenient, Query, QueryInput};
mod request;
mod responses;
mod rules;
mod text;
#[doc(hidden)]
pub mod typed;
use messages::Presentation;
pub use messages::{Message, MessageInternals};
/// The [regex](https://docs.rs/regex) crate that [`Rule::regex`] uses. Use it to compile a pattern
/// yourself and pass it to `Rule::from`, or to name the error type that `Rule::regex` returns.
pub use regex;
#[doc(hidden)]
pub use rules::{DatabaseRule, RuleInternals};
pub use rules::{IntoRuleChoice, Rule, RuleValue};

mod rule_error;
pub use rule_error::RuleError;

use decoded::{ConfirmOps, Decoded, DecodedRef, ProjectContext, ValidationMode};
use typed::{DecodeError, DecodeFailure};

static EMPTY_OBJECT: LazyLock<InputObject> = LazyLock::new(InputObject::new);
static DEFAULT_PRESENTATION: Presentation = Presentation {
    label: None,
    invalid: None,
};

/// Structural shape of a [`Validate`] type, used for standalone [`Rules::validate`], field labels,
/// and early password redaction before [`ValidatesRequest::authorize`] runs.
#[doc(hidden)]
#[derive(Debug)]
pub enum Schema {
    /// A struct with named fields and their validation rules.
    Object(Rules),
    /// A list or set whose items match the inner schema.
    List(Box<Self>),
    /// A map whose entry values match the inner schema.
    Map(Box<Self>),
    /// A nullable wrapper (`Option<T>`) around an inner schema.
    Nullable(Box<Self>),
    /// Item-level rules followed by an inner schema (such as `each(required)` on `Vec<LineItem>`).
    And(Vec<Rule>, Box<Self>),
    /// Leaf value rules (such as from `each(rule, ...)` or `Rules::each_value`).
    Values(Vec<Rule>),
    /// A [`Password`](crate::hash::Password) leaf, scrubbed from old input and limited to 72 bytes.
    Password,
}

impl Schema {
    /// Wraps `inner` in [`Schema::Nullable`], collapsing redundant nested `Nullable` layers.
    #[must_use]
    pub fn nullable(inner: Self) -> Self {
        match inner {
            Self::Nullable(_) => inner,
            other => Self::Nullable(Box::new(other)),
        }
    }
}

#[doc(hidden)]
pub mod __private {
    //! Derive support for `#[derive(Validate)]` and `#[laravel::query]`: recursive `Validate`
    //! child discovery, live decoded-value projection, typed `confirmed` checking, and compile-time
    //! field path navigation.

    use std::marker::PhantomData;

    use super::{InputObject, InputValue, Rules, Schema, Validate};

    /// The serde crate that `#[laravel::input]` derives `Deserialize` from.
    pub use serde;

    pub use super::decoded::{
        Decoded, DecodedStructBuilder, Project, ProjectContext, TextTransform, TransformText, project_confirm,
        project_confirm_transformed, project_enum, project_json,
    };

    /// A `contains(..)` argument, as a [`RuleValue`](super::RuleValue).
    pub fn value(value: impl Into<super::RuleValue>) -> super::RuleValue {
        value.into()
    }

    /// Looks up a field's raw submitted value by its primary name or any serde alias.
    pub fn submitted_field_raw<'a>(object: Option<&'a InputObject>, names: &[&str]) -> Option<&'a InputValue> {
        let object = object?;
        names.iter().find_map(|name| object.get(*name))
    }

    #[derive(Debug)]
    pub struct Children<T: ?Sized>(PhantomData<fn() -> T>);

    impl<T: ?Sized> Children<T> {
        pub const NEW: Self = Self(PhantomData);
    }

    pub trait ValidatedChildren {
        fn schema(&self, rules: Rules, name: &'static str) -> Rules;
        fn each_schema(&self, rules: Rules, name: &'static str) -> Rules;
        fn element_schema(&self) -> Option<Schema>;
    }

    impl<T: Validate + ?Sized> ValidatedChildren for Children<T> {
        fn schema(&self, rules: Rules, name: &'static str) -> Rules {
            rules.nested::<T>(name)
        }

        fn each_schema(&self, rules: Rules, name: &'static str) -> Rules {
            rules.each::<T>(name)
        }

        fn element_schema(&self) -> Option<Schema> {
            Some(T::__schema())
        }
    }

    pub trait UnvalidatedChildren {
        fn schema(&self, rules: Rules, name: &'static str) -> Rules;
        fn each_schema(&self, rules: Rules, name: &'static str) -> Rules;
        fn element_schema(&self) -> Option<Schema> {
            None
        }
    }

    impl<T: ?Sized> UnvalidatedChildren for &Children<T> {
        fn schema(&self, rules: Rules, _: &'static str) -> Rules {
            rules
        }

        fn each_schema(&self, rules: Rules, _: &'static str) -> Rules {
            rules
        }
    }

    /// Collects serde-resolved input segments while walking a struct's typed field navigator.
    #[derive(Debug, Default)]
    pub struct FieldPath(Vec<&'static str>);

    impl FieldPath {
        pub const fn new() -> Self {
            Self(Vec::new())
        }

        pub fn push(&mut self, segment: &'static str) {
            self.0.push(segment);
        }

        pub fn finish(self) -> String {
            self.0.join(".")
        }
    }

    /// Typed cursor for a field of type `T`. `T` only needs [`ValidateFields`] when a rule steps
    /// into one of `T`'s own fields via [`next`](Self::next).
    #[derive(Debug)]
    pub struct FieldNav<T>(PhantomData<fn() -> T>);

    impl<T> FieldNav<T> {
        pub const NEW: Self = Self(PhantomData);

        pub fn next(self) -> T::Fields
        where
            T: ValidateFields,
        {
            T::fields()
        }
    }

    #[diagnostic::on_unimplemented(
        message = "cannot reference a nested field inside `{Self}`",
        label = "`{Self}` doesn't derive `Validate`",
        note = "mark `{Self}` with `#[laravel::input]` or `#[derive(Validate)]` to reference its fields in validation rules"
    )]
    pub trait ValidateFields {
        type Fields;

        fn fields() -> Self::Fields;
    }

    impl<T: ValidateFields> ValidateFields for Option<T> {
        type Fields = T::Fields;

        fn fields() -> Self::Fields {
            T::fields()
        }
    }

    impl<T: ValidateFields + ?Sized> ValidateFields for Box<T> {
        type Fields = T::Fields;

        fn fields() -> Self::Fields {
            T::fields()
        }
    }

    impl<T: ValidateFields> ValidateFields for super::Sometimes<T> {
        type Fields = T::Fields;

        fn fields() -> Self::Fields {
            T::fields()
        }
    }
}

/// The rules an input type declares, validated against the decoded value.
///
/// Derive this trait, or implement it by hand for rules or field paths that the derive can't
/// express. To validate a request with the type, also implement [`ValidatesRequest`].
#[diagnostic::on_unimplemented(
    message = "`{Self}` doesn't declare validation rules",
    label = "`{Self}` doesn't implement `Validate`",
    note = "derive it with `#[derive(Deserialize, Validate)]`; scalar fields and lists use rules such as `#[validate(required)]` or `#[validate(each(required))]` instead of a bare `#[validate]`"
)]
pub trait Validate: decoded::Project {
    /// Returns the input's rules, in declaration order. A parent type applies these rules to its
    /// nested fields, list fields, and map fields of this type.
    fn declared_rules() -> Rules;

    /// Returns the name of the form the input's errors belong to: `default`, unless the derive names
    /// another with `#[validate(form = "login")]`. Errors without a form name that a handler returns
    /// after validating the input, such as with [`invalid!`], belong to this form too.
    #[must_use]
    fn form() -> &'static str {
        "default"
    }

    /// Validates this value against its declared rules without an HTTP request.
    ///
    /// Rules check the struct's fields directly, including nested `Validate` structs, collections,
    /// custom rules, and database rules such as `unique` and `exists`. `Option::None` counts as
    /// missing, so `required` rejects it while non-implicit rules skip it; `Sometimes::Missing`
    /// skips all of its rules, including `required`.
    ///
    /// # Errors
    ///
    /// Returns [`ValidationError::Invalid`] with the field errors when rules fail, or
    /// [`ValidationError::Failed`] when a rule cannot run (such as a failed database query or a
    /// request-only rule like `current_password`).
    ///
    /// ```no_run
    /// use laravel::validation::{Validate, ValidationError};
    ///
    /// #[derive(Validate)]
    /// struct ImportedPost {
    ///     #[validate(required, max_length(255))]
    ///     title: String,
    ///     #[validate(required)]
    ///     body: String,
    /// }
    ///
    /// async fn check(post: &ImportedPost) -> Result<(), ValidationError> {
    ///     post.validate().await
    /// }
    /// ```
    fn validate(&self) -> impl Future<Output = Result<(), ValidationError>> + Send
    where
        Self: Sync,
    {
        validate_root(self)
    }

    /// The recursive validation schema of this type, used for standalone `Rules::validate`, labels,
    /// and early password path discovery.
    #[doc(hidden)]
    fn __schema() -> Schema {
        Schema::Object(Self::declared_rules())
    }

    /// Projects the root request or query struct against the root [`InputObject`].
    #[doc(hidden)]
    fn __project_root<'a>(&'a self, input: &'a InputObject, ctx: &ProjectContext) -> Decoded<'a> {
        let _ = (input, ctx);
        Decoded::Missing
    }
}

async fn validate_root<T: Validate + Sync + ?Sized>(value: &T) -> Result<(), ValidationError> {
    let mut visited = HashSet::new();
    let ctx = ProjectContext::new(T::__schema().has_confirmed_inner(&mut visited));
    let raw = value.project(None, &ctx).to_input_value();
    let tree = value.project(Some(&raw), &ctx);
    let empty_failures = HashMap::new();
    let mut validation = Validation::default();

    match (&tree, raw.kind()) {
        (Decoded::Struct(decoded_struct), InputKind::Object(input)) => {
            let rules = (decoded_struct.rules)();
            validation = rules
                .validate_decoded(&tree, input, &empty_failures, None, ValidationMode::Request, None)
                .await
                .map_err(ValidationError::Failed)?;
        }
        (Decoded::List(_) | Decoded::Set(_) | Decoded::Map(_), _) => {
            let empty_rules = Rules::new();
            let vctx = ValidateContext {
                input: &EMPTY_OBJECT,
                failed_paths: &empty_failures,
                request: None,
                mode: ValidationMode::Request,
            };
            let owner = Owner {
                object: &EMPTY_OBJECT,
                rules: &empty_rules,
                decoded: None,
                scope: ParentScope::default(),
            };
            validate_decoded_children(
                &tree,
                Some(&raw),
                &mut WalkPath::default(),
                owner,
                ChildConfig::nested(&DEFAULT_PRESENTATION),
                &vctx,
                &mut validation,
            )
            .await
            .map_err(ValidationError::Failed)?;
        }
        _ => {}
    }

    if validation.errors.is_empty() {
        Ok(())
    } else {
        Err(ValidationError::Invalid(validation.errors.for_form(T::form())))
    }
}

impl<T: Validate + ?Sized> Validate for Box<T> {
    fn declared_rules() -> Rules {
        T::declared_rules()
    }

    fn form() -> &'static str {
        T::form()
    }

    fn __schema() -> Schema {
        T::__schema()
    }

    fn __project_root<'a>(&'a self, input: &'a InputObject, ctx: &ProjectContext) -> Decoded<'a> {
        (**self).__project_root(input, ctx)
    }
}

impl<T: Validate> Validate for Option<T> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::nullable(T::__schema())
    }
}

impl<T: Validate> Validate for Sometimes<T> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        T::__schema()
    }
}

impl<T: Validate> Validate for Vec<T> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::List(Box::new(T::__schema()))
    }
}

impl<T: Validate + DeserializeOwned + Eq + Hash, S: BuildHasher> Validate for HashSet<T, S> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::List(Box::new(T::__schema()))
    }
}

impl<T: Validate + DeserializeOwned + Ord> Validate for BTreeSet<T> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::List(Box::new(T::__schema()))
    }
}

impl<T: Validate + DeserializeOwned + Eq + Hash, S: BuildHasher> Validate for IndexSet<T, S> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::List(Box::new(T::__schema()))
    }
}

impl<K: decoded::Project + DeserializeOwned + Eq + Hash, V: Validate, S: BuildHasher> Validate for HashMap<K, V, S> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::Map(Box::new(V::__schema()))
    }
}

impl<K: decoded::Project + DeserializeOwned + Ord, V: Validate> Validate for BTreeMap<K, V> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::Map(Box::new(V::__schema()))
    }
}

impl<K: decoded::Project + DeserializeOwned + Eq + Hash, V: Validate, S: BuildHasher> Validate for IndexMap<K, V, S> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::Map(Box::new(V::__schema()))
    }
}

impl Validate for crate::hash::Password {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::Password
    }
}

/// A type that request input decodes into: text, a number, a `bool`, a `Decimal`, a date or time,
/// a `Uuid` or `Ulid`, an IP address, a `Password`, an `UploadedFile`, a `serde_json::Value`, a
/// struct that derives [`Validate`], an enum or struct that derives `Enum` or `Newtype`, or an
/// `Option`, `Sometimes`, `Box`, `Vec`, set, or map of those.
///
/// [`Request::parse`], [`Request::json`], and the [`Json`](crate::http::Json) extractor require
/// it. Every type above implements it, so you never implement it yourself.
///
/// ```no_run
/// #[derive(serde::Deserialize, laravel::validation::Validate)]
/// struct Item {
///     sku: String,
/// }
///
/// async fn import(request: laravel::http::Request) -> laravel::Result<String> {
///     let items: Vec<Item> = request.json()?;
///     Ok(format!("{} items", items.len()))
/// }
/// ```
///
/// A type outside that set, such as a tuple, doesn't compile:
///
/// ```compile_fail
/// async fn store(request: laravel::http::Request) -> laravel::Result<()> {
///     let (name, age): (String, u32) = request.json()?;
///     Ok(())
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "Laravel can't read `{Self}` from request input",
    label = "`{Self}` isn't an input type",
    note = "for a struct, derive `Deserialize` and `Validate`, or use `#[laravel::input]`; for a fieldless enum, derive `Enum`; for a one-field struct such as `struct Email(String)`, derive `Newtype`",
    note = "request input can't decode into tuples, enums with data, or types such as `Cell`, `Cow`, or `PathBuf`"
)]
pub trait FromInput: DeserializeOwned + decoded::Project {}

impl<T: DeserializeOwned + decoded::Project> FromInput for T {}

/// An input type that a request may submit: who may submit it, and the rules to validate it with.
///
/// [`Valid`], [`ValidRequest`], and [`Request::validate`] require this trait. The derive implements
/// it from one of these attributes on the type:
///
/// - `#[validate(anyone)]` lets any request submit the input.
/// - `#[validate(authenticated)]` lets any logged-in user submit the input. A guest gets the same
///   response that [`Authenticate`](crate::auth::Authenticate) gives: a redirect to the login page,
///   or a `401`.
/// - `#[validate(authorize(PostPolicy::update, route("post")))]` calls a
///   [policy](crate::auth::policy) method with the records that the route parameters name. Use
///   `route` instead of `route("post")` to infer the parameter from the policy argument's type.
///   For `#[model]` types, Laravel uses the struct's name in snake case.
///
/// Add `rules = Self::rules` to any of these attributes to call an inherent method with the
/// signature of [`rules`](Self::rules), as in `#[validate(authenticated, rules = Self::rules)]`.
///
/// [`authorize`](Self::authorize) runs first, and when it returns `false`, the request fails with a
/// `403`. Then the request decodes into `Self`, and [`rules`](Self::rules) receives `&self` and the
/// declared rules and returns the rules to validate with.
///
/// ```no_run
/// use laravel::http::Request;
/// use laravel::validation::{Rules, Validate, ValidatesRequest};
///
/// #[derive(serde::Deserialize, Validate)]
/// struct UpdateTeam {
///     #[validate(required, max_length(255))]
///     name: String,
/// }
///
/// impl ValidatesRequest for UpdateTeam {
///     async fn authorize(request: &Request) -> laravel::Result<bool> {
///         Ok(request.bearer_token().is_some())
///     }
///
///     async fn rules(&self, request: &Request, rules: Rules) -> laravel::Result<Rules> {
///         let reserved = request.route("team").unwrap_or_default().to_owned();
///
///         Ok(rules.field("name", [laravel::validation::Rule::not_one_of([reserved])]))
///     }
/// }
/// ```
///
/// A handler can't validate a type that doesn't implement this trait, so no input type skips
/// `authorize` by accident:
///
/// ```compile_fail
/// use laravel::validation::{Valid, Validate};
///
/// #[derive(serde::Deserialize, Validate)]
/// struct Contact {
///     #[validate(required)]
///     message: String,
/// }
///
/// async fn store(Valid(contact): Valid<Contact>) -> String {
///     contact.message
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` doesn't say who may submit it",
    label = "`{Self}` doesn't implement `ValidatesRequest`",
    note = "implement `ValidatesRequest` for `{Self}` with `async fn authorize(request: &Request) -> laravel::Result<bool>`, or add `#[validate(authorize(PostPolicy::update))]` to check a policy, or `#[validate(authenticated)]` to let any logged-in user submit it, or `#[validate(anyone)]` to let anyone submit it"
)]
pub trait ValidatesRequest: Validate {
    /// Returns whether the request may submit this input. It runs before decoding and validation.
    ///
    /// # Errors
    ///
    /// Returns an error when the check can't run, such as when the user can't be loaded.
    fn authorize(request: &Request) -> impl Future<Output = crate::Result<bool>> + Send;

    /// Returns the rules to validate the decoded input with. By default, returns the declared rules.
    ///
    /// If a field fails to decode, `self` holds a stand-in value for it. When Precognition checks
    /// selected fields, Laravel still applies the returned rules to those fields. For full validation
    /// with a decoding error, Laravel uses only the declared rules and checks the returned rules
    /// for `Password` fields to keep out of the old input.
    ///
    /// # Errors
    ///
    /// Returns an error when the rules can't be built, such as when a database lookup fails.
    fn rules(&self, request: &Request, rules: Rules) -> impl Future<Output = crate::Result<Rules>> + Send {
        let _ = (self, request);
        std::future::ready(Ok(rules))
    }
}

/// A submitted field passed to a validation rule.
///
/// A field inside a list uses its submitted keys in its path, such as `users.2.name`. `input` holds
/// the whole input, so a rule can compare the field with other fields.
#[derive(Clone, Copy)]
pub struct Field<'a> {
    /// The field's dotted path, such as `address.city`.
    pub name: &'a str,
    /// The submitted value, or `None` when the input doesn't have the field.
    pub value: Option<&'a InputValue>,
    /// The complete input, including fields outside the current list or map entry.
    pub input: &'a InputObject,
    /// The live decoded value for this field, or `Decoded::Raw` / `Decoded::Missing` in untyped mode.
    pub(super) decoded: &'a Decoded<'a>,
    /// The enclosing decoded struct for sibling lookups, when available.
    decoded_object: Option<&'a Decoded<'a>>,
    /// The object declaring this rule (same as `input` at the root), so sibling lookups never
    /// split ancestor map keys on `.`.
    object: &'a InputObject,
    /// This field's key in `object` (for `confirmed`: `{key}_confirmation`), if any.
    key: Option<&'a str>,
    /// The dotted path of `object`, empty at the root.
    scope: &'a str,
    /// Path segments of `object`, so confirmation redaction never splits map keys containing `.`.
    parent_segments: &'a [String],
    rules: &'a Rules,
    /// The rules being checked on this field itself.
    own_rules: &'a [Rule],
    presentation: &'a Presentation,
    pub(super) request: Option<&'a Request>,
    message_override: Option<&'a str>,
    /// Whether the rule being checked is one the field's type implies, as for a `Uuid` field.
    from_type: bool,
    mode: ValidationMode,
    is_option: bool,
    pub(super) confirm: Option<&'a dyn ConfirmOps>,
    failed_paths: &'a HashMap<String, DecodeFailure>,
}

impl std::fmt::Debug for Field<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Field")
            .field("name", &self.name)
            .field("value", &self.value)
            .field("input", &self.input)
            .finish_non_exhaustive()
    }
}

impl<'a> Field<'a> {
    /// Returns the field's label. A field without a label returns its path in words, so
    /// `lastName` and `last_name` both return `last name`. A path with a list index keeps its
    /// spelling, such as `members.0.firstName`. The label is [translated](crate::lang) into the
    /// current language.
    #[must_use]
    pub fn label(&self) -> String {
        messages::label(self.name, self.presentation.label.as_deref())
    }

    /// Returns another field's label. `name` resolves relative to the object that declares this
    /// rule, and a serde alias returns the label of the field it belongs to. Like
    /// [`label`](Self::label), a field without a label returns its full path in words.
    pub fn other_label(&self, name: &str) -> String {
        messages::label(&self.qualify(name), self.rules.label_for(name).as_deref())
    }

    /// Returns an error that rejects this field with a message template.
    ///
    /// The message is [translated](crate::lang) into the current language, then fills in
    /// `:attribute`, `:index`, and `:position`. To fill in other placeholders, pass a [`Message`].
    /// Unknown placeholders stay as written. When the rule has a custom message attached with
    /// [`Rule::message`], that template replaces this one.
    ///
    /// ```
    /// use laravel::validation::{Field, RuleError, ValidationRule};
    ///
    /// struct Slug;
    ///
    /// impl ValidationRule for Slug {
    ///     async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
    ///         Err(field.reject("The :attribute field must be a slug."))
    ///     }
    /// }
    /// ```
    pub fn reject(&self, message: impl Into<Message>) -> RuleError {
        RuleError::invalid(
            message
                .into()
                .render(self.name, self.presentation, self.message_override),
        )
    }

    fn message(&self, message: &Message) -> String {
        if self.from_type {
            message
                .clone()
                .implied_by_type()
                .render(self.name, self.presentation, self.message_override)
        } else {
            message.render(self.name, self.presentation, self.message_override)
        }
    }

    /// Returns another field's submitted value, or `None` when it's missing.
    ///
    /// `name` resolves relative to the object that declares this rule, so inside a list or map
    /// entry it stays within that entry without splitting ancestor keys on `.`. Use dots to reach
    /// nested fields. Validation follows declared objects one field at a time, honoring serde
    /// aliases without letting a literal dotted key replace a nested field.
    pub fn get(&self, name: &str) -> Option<&'a InputValue> {
        self.rules.submitted_at(self.object, name)
    }

    pub(super) fn confirmation(&self) -> Option<&'a InputValue> {
        self.key.and_then(|key| self.get(&format!("{key}_confirmation")))
    }

    pub(super) fn confirmation_segments(&self) -> Option<Vec<String>> {
        let key = self.key?;
        let mut segments = self.parent_segments.to_vec();
        segments.push(format!("{key}_confirmation"));
        Some(segments)
    }

    pub(super) fn is_present(&self) -> bool {
        match self.mode {
            ValidationMode::Request => self.value.is_some(),
            ValidationMode::Query => {
                self.value.is_some() || (!self.decoded.is_missing() && !(self.is_option && self.decoded.is_null()))
            }
        }
    }

    pub(super) fn is_filled(&self) -> bool {
        if !self.is_present() {
            return false;
        }
        if let Some(raw) = self.value
            && matches!(self.decoded, Decoded::Struct(_))
        {
            return presence::raw_filled(Some(raw));
        }
        self.decoded.is_filled()
    }

    fn other_failed(&self, mut name: &str) -> bool {
        if self.failed_paths.is_empty() {
            return false;
        }

        // A failed object decodes to placeholders, but only the parent carries the error...
        loop {
            if self.failed_paths.contains_key(&self.qualify(name)) {
                return true;
            }
            if let Some((submitted, _)) = self.rules.resolve_submitted(self.object, name)
                && self.failed_paths.contains_key(&self.qualify(&submitted))
            {
                return true;
            }
            let Some((parent, _)) = name.rsplit_once('.') else {
                return false;
            };
            name = parent;
        }
    }

    /// Whether the value at `path` inside the list item named `item` failed to decode, or an object
    /// that holds it did.
    pub(super) fn failed_within(&self, item: &str, path: &str) -> bool {
        if self.failed_paths.is_empty() {
            return false;
        }

        let name = child_path(item, path);
        name.match_indices('.')
            .map(|(end, _)| end)
            .chain([name.len()])
            .filter(|&end| end >= item.len())
            .any(|end| self.failed_paths.contains_key(&name[..end]))
    }

    /// The declared label of the field at the full path `name`, inside the object that declares this rule.
    pub(super) fn label_of(&self, name: &str) -> Option<String> {
        let relative = name.strip_prefix(self.scope)?;
        self.rules.label_for(relative.strip_prefix('.').unwrap_or(relative))
    }

    pub(super) fn date_formats(&self) -> &'a [String] {
        self.own_rules.iter().find_map(Rule::date_formats).unwrap_or_default()
    }

    pub(super) fn other_date_formats(&self, name: &str) -> Option<Vec<String>> {
        self.rules.date_formats_for(name)
    }

    pub(super) fn other_decoded(&self, name: &str) -> DecodedRef<'a> {
        if !self.other_failed(name)
            && let Some(decoded_obj) = self.decoded_object
            && let Some((decoded, _, _)) = decoded_obj.get_path(name, self.rules)
        {
            return DecodedRef::Borrowed(decoded);
        }
        match self.get(name) {
            Some(raw) => DecodedRef::Owned(Decoded::Raw(raw)),
            None => DecodedRef::Owned(Decoded::Missing),
        }
    }

    pub(super) fn other_is_present(&self, name: &str) -> bool {
        if self.get(name).is_some() {
            return true;
        }
        if self.mode == ValidationMode::Query
            && !self.other_failed(name)
            && let Some(decoded_obj) = self.decoded_object
            && let Some((decoded, _, is_option)) = decoded_obj.get_path(name, self.rules)
        {
            return !decoded.is_missing() && !(is_option && decoded.is_null());
        }
        false
    }

    /// Whether the other field was submitted or decoded to a value, such as an unchecked checkbox's
    /// `#[serde(default)]` `false`, which a browser leaves out of the form.
    pub(super) fn other_has_value(&self, name: &str) -> bool {
        self.other_is_present(name)
            || (!self.other_failed(name)
                && self
                    .decoded_object
                    .and_then(|decoded_obj| decoded_obj.get_path(name, self.rules))
                    .is_some_and(|(decoded, _, _)| !decoded.is_missing() && !decoded.is_null()))
    }

    pub(super) fn other_is_filled(&self, name: &str) -> bool {
        if !self.other_is_present(name) {
            return false;
        }
        let decoded = self.other_decoded(name);
        if let Some(raw) = self.get(name)
            && matches!(&*decoded, Decoded::Struct(_))
        {
            return presence::raw_filled(Some(raw));
        }
        decoded.is_filled()
    }

    fn qualify(&self, name: &str) -> String {
        child_path(self.scope, name)
    }

    pub(super) fn request(&self, rule: &str) -> crate::Result<&'a Request> {
        self.request.ok_or_else(|| {
            crate::error::fail(format!(
                "the `{rule}` rule needs the request: validate with `Valid` or `request.validate()`"
            ))
        })
    }
}

/// Framework-only [`Field`] operations, unexported by `laravel`.
pub trait FieldInternals<'a> {
    /// Returns the request being validated, for rules that read the logged-in user or the route.
    ///
    /// # Errors
    ///
    /// Returns an error when validation is running without an HTTP request.
    fn request(&self, rule: &str) -> crate::Result<&'a Request>;

    /// Converts a decoded scalar value back to an [`InputValue`] for database rule binding when a
    /// query field came from a serde default.
    fn decoded_input_value(&self) -> Option<InputValue>;
}

impl<'a> FieldInternals<'a> for Field<'a> {
    fn request(&self, rule: &str) -> crate::Result<&'a Request> {
        Self::request(self, rule)
    }

    fn decoded_input_value(&self) -> Option<InputValue> {
        match self.decoded {
            Decoded::Missing | Decoded::Null => None,
            Decoded::Bool(b) => Some(InputValue::bool(*b)),
            Decoded::Int(n) => Some(InputValue::from_owned_string(n.to_string())),
            Decoded::UInt(n) => Some(InputValue::from_owned_string(n.to_string())),
            Decoded::F32(n) => Some(InputValue::from_owned_string(n.to_string())),
            Decoded::F64(n) => Some(InputValue::from_owned_string(n.to_string())),
            Decoded::Decimal(d) => Some(InputValue::from_owned_string(d.to_string())),
            Decoded::String(s) => Some(InputValue::string(s)),
            Decoded::Uuid(u) => Some(InputValue::from_owned_string(u.to_string())),
            Decoded::Ulid(u) => Some(InputValue::from_owned_string(u.to_string())),
            Decoded::Ip(ip) => Some(InputValue::from_owned_string(ip.to_string())),
            Decoded::Timestamp(t) => Some(InputValue::from_owned_string(t.to_string())),
            Decoded::Date(d) => Some(InputValue::from_owned_string(d.to_string())),
            Decoded::DateTime(dt) => Some(InputValue::from_owned_string(dt.to_string())),
            Decoded::Time(t) => Some(InputValue::from_owned_string(t.to_string())),
            Decoded::ZonedDateTime(z) => Some(InputValue::from_owned_string(z.to_string())),
            Decoded::SignedDuration(d) => Some(InputValue::from_owned_string(d.to_string())),
            Decoded::Json(v) => Some(InputValue::from((**v).clone())),
            Decoded::Raw(raw) => Some((*raw).clone()),
            _ => None,
        }
    }
}

/// A custom validation rule, written by an application or package.
///
/// A rule doesn't run on missing values, blank strings, or null on a nullable field, unless it's
/// [`implicit`](Self::implicit). An implicit rule runs on those values too, but it doesn't make
/// the field required or stop the field's later rules.
///
/// Validation awaits a field's rules one at a time, in declared order, inside the request's
/// application context, so a rule may resolve services with [`resolve`](crate::resolve).
/// [`Rule::custom`] takes a `'static` rule, so the rule owns its configuration.
///
/// ```
/// use laravel::validation::{Field, RuleError, ValidationRule};
///
/// struct Slug;
///
/// impl ValidationRule for Slug {
///     async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
///         match field.value.and_then(|value| value.as_str()) {
///             Some(value) if value.chars().all(|c| c.is_ascii_lowercase() || c == '-') => Ok(()),
///             _ => Err(field.reject("The :attribute field must be a slug.")),
///         }
///     }
/// }
///
/// #[derive(serde::Deserialize, laravel::validation::Validate)]
/// struct Article {
///     #[validate(required, Slug)]
///     slug: String,
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a validation rule",
    label = "`{Self}` doesn't implement `ValidationRule`",
    note = "custom rules implement `laravel::validation::ValidationRule`"
)]
pub trait ValidationRule: Send + Sync {
    /// Checks the submitted field.
    ///
    /// # Errors
    ///
    /// Return [`Field::reject`] to reject the field with a message template, or
    /// [`RuleError::invalid`] to reject it with literal text. Any other error, propagated with `?`,
    /// stops validation and reaches the error handler.
    fn validate(&self, field: &Field<'_>) -> impl Future<Output = Result<(), RuleError>> + Send;

    /// Returns whether the rule also runs on missing values, blank strings, and null on nullable
    /// fields. The default implementation returns `false`.
    fn implicit(&self) -> bool {
        false
    }
}

#[derive(Clone, Debug)]
enum Children {
    /// Recursive schema of a `Validate` type (`Address`, `Vec<Line>`, `BTreeMap<String, Vec<Line>>`, etc.).
    Schema(fn() -> Schema),
    /// One-level list or map of typed `Validate` items, from [`Rules::each`].
    EachTyped(fn() -> Schema),
}

#[derive(Clone, Debug, Default)]
struct Definition {
    rules: Vec<Rule>,
    nullable: bool,
    sometimes: bool,
    aliases: Vec<String>,
    children: Option<Children>,
    each_rules: Option<Vec<Rule>>,
    list: bool,
    keyed: bool,
    nullable_items: bool,
    presentation: Presentation,
    item_presentation: Presentation,
}

impl Definition {
    fn names<'a>(&'a self, declared: &'a str) -> impl Iterator<Item = &'a str> {
        std::iter::once(declared).chain(self.aliases.iter().map(String::as_str))
    }

    /// The first of the declared name and its aliases that `object` directly contains, with its value.
    fn submitted_direct<'a, 'v>(
        &'a self,
        declared: &'a str,
        object: &'v InputObject,
    ) -> Option<(&'a str, &'v InputValue)> {
        self.names(declared)
            .find_map(|name| object.get(name).map(|value| (name, value)))
    }

    fn has_item_settings(&self) -> bool {
        self.nullable_items || self.item_presentation.label.is_some() || self.item_presentation.invalid.is_some()
    }

    fn resolved_schema(&self) -> Option<Schema> {
        let wrap_collection = |inner: Schema| {
            let inner = if self.nullable_items {
                Schema::nullable(inner)
            } else {
                inner
            };
            if self.keyed {
                Schema::Map(Box::new(inner))
            } else {
                Schema::List(Box::new(inner))
            }
        };

        let schema = match (&self.children, &self.each_rules) {
            (None, None) => return None,
            (None, Some(rules)) => wrap_collection(Schema::Values(rules.clone())),
            (Some(Children::EachTyped(schema)), None) => wrap_collection(schema()),
            (Some(Children::EachTyped(schema)), Some(rules)) => {
                wrap_collection(attach_to_item(schema(), rules.clone()))
            }
            (Some(Children::Schema(schema)), None) => schema(),
            (Some(Children::Schema(schema)), Some(rules)) => attach_item_rules(schema(), rules.clone()),
        };

        Some(schema)
    }

    fn is_collection_schema(&self) -> bool {
        self.each_rules.is_some()
            || match &self.children {
                None => false,
                Some(Children::EachTyped(_)) => true,
                Some(Children::Schema(schema)) => schema().is_collection(),
            }
    }
}

/// The rules a field's nested schema declares, for [`Rules::declared`]: its fields under
/// `path.`, its items under `path.*`.
fn collect_schema(schema: &Schema, path: &str, fields: &mut Vec<(String, Vec<Rule>)>) {
    match schema {
        Schema::Object(rules) => rules.collect_declared(&format!("{path}."), fields),
        Schema::List(inner) | Schema::Map(inner) => {
            let item = format!("{path}.*");
            collect_schema(inner, &item, fields);
        }
        Schema::Nullable(inner) => collect_schema(inner, path, fields),
        Schema::And(rules, inner) => {
            fields.push((path.to_owned(), rules.clone()));
            collect_schema(inner, path, fields);
        }
        Schema::Values(rules) => fields.push((path.to_owned(), rules.clone())),
        Schema::Password => {}
    }
}

fn peel_nullable(mut schema: &Schema) -> &Schema {
    while let Schema::Nullable(inner) = schema {
        schema = inner;
    }
    schema
}

fn attach_item_rules(schema: Schema, rules: Vec<Rule>) -> Schema {
    match schema {
        Schema::Nullable(inner) => Schema::nullable(attach_item_rules(*inner, rules)),
        Schema::List(inner) => Schema::List(Box::new(attach_to_item(*inner, rules))),
        Schema::Map(inner) => Schema::Map(Box::new(attach_to_item(*inner, rules))),
        other => attach_to_item(other, rules),
    }
}

fn attach_to_item(schema: Schema, rules: Vec<Rule>) -> Schema {
    if rules.is_empty() {
        return schema;
    }
    match schema {
        Schema::Nullable(inner) => Schema::nullable(attach_to_item(*inner, rules)),
        Schema::And(mut existing, inner) => {
            existing.extend(rules);
            Schema::And(existing, inner)
        }
        Schema::Values(mut existing) => {
            existing.extend(rules);
            Schema::Values(existing)
        }
        inner => Schema::And(rules, Box::new(inner)),
    }
}

/// A set of rules keyed by input field, with dotted paths for nested fields and list items.
///
/// ```
/// # async fn example() -> laravel::Result<()> {
/// use laravel::validation::{Rule, Rules};
/// use serde_json::json;
///
/// let rules = Rules::new().field("name", [Rule::required(), Rule::string(), Rule::max_length(100)]);
/// let input = serde_json::from_value(json!({ "name": "Taylor" }))?;
///
/// assert!(rules.validate(&input).await.is_ok());
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Default)]
pub struct Rules(IndexMap<String, Definition>);

/// The rules for one field, in a form that [`Rules::field`] and [`Rules::each_value`] accept.
///
/// Pass an array, `Vec`, or iterator of [`Rule`]s, or a tuple that mixes `Rule`s with rule objects
/// such as `Unique` and `Exists`. The `M` parameter tells the two forms apart. Rust infers it, so
/// you never name it.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a list of validation rules",
    label = "expected an array, `Vec`, or tuple of rules",
    note = "write the rules as `[Rule::required(), Rule::email()]`, or as a tuple to mix rule types: `(Rule::required(), Rule::unique(..))`"
)]
pub trait IntoRules<M> {
    /// The rules, in order.
    fn into_rules(self) -> impl Iterator<Item = Rule>;
}

mod rule_list {
    #[derive(Debug)]
    pub enum List {}
    #[derive(Debug)]
    pub enum Tuple {}
}

impl<I: IntoIterator<Item = R>, R: Into<Rule>> IntoRules<(rule_list::List, R)> for I {
    fn into_rules(self) -> impl Iterator<Item = Rule> {
        self.into_iter().map(Into::into)
    }
}

macro_rules! tuple_rules {
    ($($rule:ident),+) => {
        impl<$($rule: Into<Rule>),+> IntoRules<(rule_list::Tuple, $($rule),+)> for ($($rule,)+) {
            fn into_rules(self) -> impl Iterator<Item = Rule> {
                #[expect(non_snake_case, reason = "the bindings reuse the type parameters' names")]
                let ($($rule,)+) = self;
                [$($rule.into()),+].into_iter()
            }
        }
    };
}

tuple_rules!(A, B);
tuple_rules!(A, B, C);
tuple_rules!(A, B, C, D);
tuple_rules!(A, B, C, D, E);
tuple_rules!(A, B, C, D, E, F);
tuple_rules!(A, B, C, D, E, F, G);
tuple_rules!(A, B, C, D, E, F, G, H);
tuple_rules!(A, B, C, D, E, F, G, H, I);
tuple_rules!(A, B, C, D, E, F, G, H, I, J);
tuple_rules!(A, B, C, D, E, F, G, H, I, J, K);
tuple_rules!(A, B, C, D, E, F, G, H, I, J, K, L);

impl Rules {
    /// Returns an empty set of rules.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns every declared field's own rules, in declaration order, by path: a nested
    /// struct's fields as `address.city`, and a list's or map's items as `lines.*` (and their
    /// fields as `lines.*.sku`). A form reads it to show what the server will check, such as
    /// which fields are required, without declaring the rules a second time.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    ///
    /// let rules = Rules::new().field("email", [Rule::required(), Rule::email()]);
    /// let declared = rules.declared();
    ///
    /// assert_eq!(declared[0].0, "email");
    /// assert_eq!(declared[0].1[0].name(), "required");
    /// ```
    #[must_use]
    pub fn declared(&self) -> Vec<(String, Vec<Rule>)> {
        let mut fields = Vec::new();
        self.collect_declared("", &mut fields);
        fields
    }

    fn collect_declared(&self, prefix: &str, fields: &mut Vec<(String, Vec<Rule>)>) {
        for (name, definition) in &self.0 {
            let path = format!("{prefix}{name}");
            fields.push((path.clone(), definition.rules.clone()));
            if let Some(schema) = definition.resolved_schema() {
                collect_schema(&schema, &path, fields);
            }
        }
    }

    /// Adds rules for a field, after any rules the field already has. Pass an array or `Vec` of
    /// [`Rule`]s, or a tuple to mix them with rule objects such as `Unique`, as in
    /// `(Rule::required(), Rule::unique_in::<String>("users", "email"))`.
    #[must_use]
    pub fn field<M>(mut self, name: impl Into<String>, rules: impl IntoRules<M>) -> Self {
        self.0.entry(name.into()).or_default().rules.extend(rules.into_rules());
        self
    }

    /// Sets the field's label, which messages show for `:attribute`. The errors stay keyed by the
    /// field's path.
    ///
    /// ```
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::validation::{Rule, Rules, ValidationError};
    /// use serde_json::json;
    ///
    /// let rules = Rules::new()
    ///     .field("email", [Rule::required().message("Please enter your :attribute.")])
    ///     .label("email", "email address");
    ///
    /// let input = serde_json::from_value(json!({}))?;
    ///
    /// let Err(ValidationError::Invalid(errors)) = rules.validate(&input).await else {
    ///     unreachable!();
    /// };
    ///
    /// assert_eq!(errors.errors()["email"], ["Please enter your email address."]);
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn label(mut self, name: impl Into<String>, label: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().presentation.label = Some(label.into());
        self
    }

    /// Replaces the message shown when a value doesn't fit the field's type, such as text for an
    /// integer field or a malformed UUID. Failures of rules declared on the field keep their own
    /// messages.
    #[must_use]
    pub fn invalid(mut self, name: impl Into<String>, message: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().presentation.invalid = Some(message.into());
        self
    }

    /// Sets the label that messages show for each entry of a list or map field. The field itself
    /// keeps its own [`label`](Self::label).
    ///
    /// ```
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::validation::{Rule, Rules, ValidationError};
    /// use serde_json::json;
    ///
    /// let rules = Rules::new()
    ///     .each_value("tags", [Rule::required().message("Tag #:position cannot be blank.")])
    ///     .item_label("tags", "tag");
    ///
    /// let input = serde_json::from_value(json!({ "tags": [""] }))?;
    ///
    /// let Err(ValidationError::Invalid(errors)) = rules.validate(&input).await else {
    ///     unreachable!();
    /// };
    ///
    /// assert_eq!(errors.errors()["tags.0"], ["Tag #1 cannot be blank."]);
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn item_label(mut self, name: impl Into<String>, label: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().item_presentation.label = Some(label.into());
        self
    }

    /// Replaces the message shown when an entry of a list or map doesn't fit its item type.
    #[must_use]
    pub fn item_invalid(mut self, name: impl Into<String>, message: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().item_presentation.invalid = Some(message.into());
        self
    }

    /// Allows null for a field. When the field is null, its non-implicit rules don't run.
    #[must_use]
    pub fn nullable(mut self, name: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().nullable = true;
        self
    }

    /// Checks a field only when the input has it. When the field is missing, none of its rules run,
    /// including `required`. The derive calls this for a [`Sometimes`] field.
    #[must_use]
    pub fn sometimes(mut self, name: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().sometimes = true;
        self
    }

    /// Checks a field even when the input leaves it out, undoing [`sometimes`](Self::sometimes):
    /// for a [`Sometimes`] field that a rules hook makes required (`required_without`, ...) while
    /// the field must be there, so its implicit rules run on a missing value too.
    #[must_use]
    pub fn checked_when_missing(mut self, name: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().sometimes = false;
        self
    }

    /// Accepts another input name for a field, like serde's `alias`. When the input has both
    /// names, the primary name's value is used.
    #[must_use]
    pub fn alias(mut self, name: impl Into<String>, alias: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().aliases.push(alias.into());
        self
    }

    /// Validates a submitted object with the rules of its type, `T`. The rules are built when
    /// validation first needs them. This replaces the field's [`each`](Self::each) or
    /// [`each_value`](Self::each_value) rules.
    ///
    /// The nested rules don't check whether the object is present. Decoding or a `required` rule
    /// on the field reports a missing object. When a nullable object is null, its fields' rules
    /// don't run.
    ///
    /// ```
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::validation::{Rules, Validate, ValidationError};
    /// use serde_json::json;
    ///
    /// #[derive(Validate)]
    /// struct Address {
    ///     #[validate(required)]
    ///     city: String,
    /// }
    ///
    /// let rules = Rules::new().nested::<Address>("address");
    /// let input = serde_json::from_value(json!({ "address": {} }))?;
    ///
    /// let Err(ValidationError::Invalid(errors)) = rules.validate(&input).await else {
    ///     unreachable!();
    /// };
    ///
    /// assert!(errors.errors().contains_key("address.city"));
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn nested<T: Validate + ?Sized>(mut self, name: impl Into<String>) -> Self {
        let definition = self.0.entry(name.into()).or_default();
        definition.children = Some(Children::Schema(T::__schema));
        definition.each_rules = None;
        self
    }

    /// Validates every object in a list with the rules of the item type, `T`. This replaces the
    /// field's [`nested`](Self::nested) schema and runs alongside any [`each_value`](Self::each_value)
    /// rules on the field.
    ///
    /// The item rules are built when validation first needs them, so an input type may contain a
    /// list of itself.
    ///
    /// ```
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::validation::{Rules, Validate, ValidationError};
    /// use serde_json::json;
    ///
    /// #[derive(Validate)]
    /// struct LineItem {
    ///     #[validate(required, max_length(20))]
    ///     sku: String,
    /// }
    ///
    /// let rules = Rules::new().each::<LineItem>("items");
    /// let input = serde_json::from_value(json!({ "items": [{ "sku": "" }] }))?;
    ///
    /// let Err(ValidationError::Invalid(errors)) = rules.validate(&input).await else {
    ///     unreachable!();
    /// };
    ///
    /// assert!(errors.errors().contains_key("items.0.sku"));
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn each<T: Validate + ?Sized>(mut self, name: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().children = Some(Children::EachTyped(T::__schema));
        self
    }

    /// Applies rules to every value in a list, in declaration order. On a typed list or map, these
    /// rules run before each entry's own [`Validate`] schema; on a non-collection [`nested`](Self::nested)
    /// field, this replaces the nested schema.
    ///
    /// ```
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::validation::{Rule, Rules, ValidationError};
    /// use serde_json::json;
    ///
    /// let rules = Rules::new().each_value("tags", [Rule::required(), Rule::string(), Rule::max_length(20)]);
    /// let input = serde_json::from_value(json!({ "tags": ["rust", ""] }))?;
    ///
    /// let Err(ValidationError::Invalid(errors)) = rules.validate(&input).await else {
    ///     unreachable!();
    /// };
    ///
    /// assert!(errors.errors().contains_key("tags.1"));
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn each_value<M>(mut self, name: impl Into<String>, rules: impl IntoRules<M>) -> Self {
        let definition = self.0.entry(name.into()).or_default();
        if let Some(Children::Schema(schema)) = &definition.children
            && !schema().is_collection()
        {
            definition.children = None;
        }
        definition
            .each_rules
            .get_or_insert_with(Vec::new)
            .extend(rules.into_rules());
        self
    }

    /// Treats the field as a map, so its [`each`](Self::each) and [`each_value`](Self::each_value)
    /// rules check the value under every key, such as `labels.home`, not only list indexes.
    #[must_use]
    pub fn keyed(mut self, name: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().keyed = true;
        self
    }

    /// Allows null entries in a list field. For a null entry, the entry's non-implicit rules don't
    /// run.
    #[must_use]
    pub fn nullable_items(mut self, name: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().nullable_items = true;
        self
    }

    /// Marks the field as an indexed list so positional lookups (`items.0`) match `typed::deserialize_seq`.
    #[doc(hidden)]
    #[must_use]
    pub fn __list(mut self, name: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().list = true;
        self
    }

    /// Validates input without a request, collecting the errors of every field and list entry.
    ///
    /// Non-implicit rules don't run on missing fields or blank strings. They run on a submitted
    /// null unless the field is [`nullable`](Self::nullable). When a built-in presence rule such as
    /// `required` fails, the field's remaining rules don't run. With [`Rule::bail`], any failed
    /// rule stops the field's remaining rules, including the rules of its children.
    ///
    /// # Errors
    ///
    /// Returns [`ValidationError::Invalid`] when fields fail. Returns [`ValidationError::Failed`]
    /// when a custom rule's check can't run, which stops validation. It also returns `Failed` when
    /// a field has list entry settings, such as [`item_label`](Self::item_label) or
    /// [`nullable_items`](Self::nullable_items), without [`each`](Self::each) or
    /// [`each_value`](Self::each_value).
    ///
    /// Without a request, the errors don't carry old input for a form redirect, as the errors from
    /// [`Request::validate`] do. Rules that read the request, such as `current_password`, return a
    /// [`ValidationError::Failed`] with a `500`.
    pub async fn validate(&self, input: &Map<String, Value>) -> Result<(), ValidationError> {
        let input = crate::http::input::from_json_map(input.clone());
        let empty_failures = HashMap::new();
        let validation = self
            .validate_decoded(
                &Decoded::Missing,
                &input,
                &empty_failures,
                None,
                ValidationMode::Request,
                None,
            )
            .await
            .map_err(ValidationError::Failed)?;
        if validation.errors.is_empty() {
            Ok(())
        } else {
            Err(ValidationError::Invalid(validation.errors))
        }
    }

    pub(crate) async fn validate_decoded(
        &self,
        decoded: &Decoded<'_>,
        input: &InputObject,
        failed_paths: &HashMap<String, DecodeFailure>,
        request: Option<&Request>,
        mode: ValidationMode,
        only: Option<ValidateOnly>,
    ) -> crate::Result<Validation> {
        let mut validation = Validation::new(only, failed_paths, request);
        let ctx = ValidateContext {
            input,
            failed_paths,
            request,
            mode,
        };
        let root_struct = matches!(decoded, Decoded::Struct(_)).then_some(decoded);
        let mut walk = WalkPath::default();
        self.validate_decoded_object(root_struct, input, &mut walk, &ctx, &mut validation)
            .await?;
        Ok(validation)
    }

    pub(crate) fn has_confirmed(&self) -> bool {
        let mut visited = HashSet::new();
        self.has_confirmed_inner(&mut visited)
    }

    fn has_confirmed_inner(&self, visited: &mut HashSet<usize>) -> bool {
        for definition in self.0.values() {
            if definition.rules.iter().any(Rule::is_confirmed)
                || definition
                    .each_rules
                    .as_ref()
                    .is_some_and(|rules| rules.iter().any(Rule::is_confirmed))
            {
                return true;
            }
            if let Some(Children::Schema(f) | Children::EachTyped(f)) = &definition.children
                && visited.insert(*f as usize)
                && f().has_confirmed_inner(visited)
            {
                return true;
            }
        }
        false
    }

    fn validate_decoded_object<'a>(
        &'a self,
        decoded_object: Option<&'a Decoded<'a>>,
        object: &'a InputObject,
        walk: &'a mut WalkPath,
        ctx: &'a ValidateContext<'a>,
        validation: &'a mut Validation,
    ) -> std::pin::Pin<Box<dyn Future<Output = crate::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let parent = walk.snapshot();
            // A dotted limit can follow its nested schema. Resolve it before descending, but report...
            // the error in the usual rule order and Precognition scope...
            let previous_limits = validation.oversized.len();
            for (name, definition) in &self.0 {
                if !name.contains('.') && validation.only.is_none() {
                    continue;
                }
                let Some(limit) = definition.rules.iter().filter_map(Rule::item_limit).min() else {
                    continue;
                };
                let (name, value) = self.submitted_for(name, definition, object);
                if value
                    .and_then(collections::raw_item_count)
                    .is_some_and(|count| count > limit)
                {
                    validation.oversized.push(child_path(walk.dotted(), &name));
                }
            }

            for (declared_name, definition) in &self.0 {
                if validation.errors.is_full() {
                    break;
                }
                if definition.has_item_settings() && !definition.is_collection_schema() {
                    return Err(crate::error::fail(format!(
                        "the `{declared_name}` field has list entry settings but no `each` or `each_value` rules"
                    )));
                }

                let (name, raw_value) = self.submitted_for(declared_name, definition, object);
                let name = name.as_ref();
                let declared_path = (name != declared_name).then(|| child_path(walk.scope(parent), declared_name));
                let owner = Owner {
                    object,
                    rules: self,
                    decoded: decoded_object,
                    scope: parent,
                };
                let prev_len = walk.push(name);
                let prev_ancestor_failed = validation.ancestor_failed;
                let step = async {
                    if declared_name.contains('.')
                        && !validation.ancestor_failed
                        && validation.has_failed_ancestor(walk.dotted())
                    {
                        validation.ancestor_failed = true;
                    }
                    if let Some(declared_path) = &declared_path {
                        validation.remember_submitted_path(declared_path, walk.dotted());
                    }
                    validation.remember_presentation(walk.dotted(), &definition.presentation);

                    let (decoded_ref, is_option, confirm) =
                        lookup_decoded_field(decoded_object, declared_name, self, raw_value);

                    let decode_failure = if ctx.failed_paths.is_empty() {
                        None
                    } else {
                        ctx.failed_paths
                            .get(walk.dotted())
                            .or_else(|| declared_path.as_deref().and_then(|path| ctx.failed_paths.get(path)))
                            .copied()
                    };

                    if let Some(failure) = decode_failure {
                        let (decoded_for_err, filter) = decode_failure_check(failure, raw_value);
                        let field = Field {
                            key: Some(name),
                            is_option,
                            ..ctx.field(walk, owner, &definition.presentation, raw_value, &decoded_for_err)
                        };
                        if matches!(failure, DecodeFailure::MissingOrNull)
                            && definition.sometimes
                            && !field.is_present()
                        {
                            return Ok(());
                        }
                        validate_matching_rules(&definition.rules, definition.nullable, &field, validation, filter)
                            .await?;
                        return Ok(());
                    }

                    let transformed_value = transformed_text(&decoded_ref, raw_value);
                    let value = transformed_value.as_ref().or(raw_value);
                    let field = Field {
                        key: Some(name),
                        is_option,
                        confirm,
                        ..ctx.field(walk, owner, &definition.presentation, value, &decoded_ref)
                    };
                    if definition.sometimes && !field.is_present() {
                        return Ok(());
                    }
                    if !validate_rules(&definition.rules, definition.nullable, &field, validation).await?
                        || !field.is_present()
                        || (decoded_ref.is_null() && definition.nullable)
                    {
                        return Ok(());
                    }

                    // A dotted rule already checked the child value its parent field owns, so only its item rules...
                    // run here, and the child's own schema isn't walked a second time...
                    let dotted_child = declared_name.contains('.')
                        && matches!(
                            &*decoded_ref,
                            Decoded::Struct(_) | Decoded::List(_) | Decoded::Set(_) | Decoded::Map(_)
                        );
                    if dotted_child && definition.each_rules.is_none() {
                        return Ok(());
                    }
                    let schema = if dotted_child {
                        None
                    } else {
                        definition.resolved_schema()
                    };

                    let config = ChildConfig {
                        presentation: &definition.presentation,
                        item_presentation: &definition.item_presentation,
                        each_rules: definition.each_rules.as_deref(),
                        nullable_items: definition.nullable_items,
                        fallback_schema: schema.as_ref(),
                    };

                    validation.ancestor_failed = validation.ancestor_failed || validation.failed(walk.dotted());

                    validate_decoded_children(&decoded_ref, raw_value, walk, owner, config, ctx, validation).await
                }
                .await;
                validation.ancestor_failed = prev_ancestor_failed;
                walk.pop(prev_len);
                step?;
            }
            validation.oversized.truncate(previous_limits);
            Ok(())
        })
    }

    /// The submitted segment paths of the input's [`Password`](crate::hash::Password) fields, at
    /// any depth, whether or not their rules pass.
    pub(crate) fn password_paths(&self, input: &InputObject) -> Vec<Vec<String>> {
        let mut paths = Vec::new();
        let mut segments = Vec::new();
        self.collect_password_paths(input, &mut segments, &mut paths);
        paths
    }

    fn collect_password_paths(&self, object: &InputObject, segments: &mut Vec<String>, paths: &mut Vec<Vec<String>>) {
        for (declared_name, definition) in &self.0 {
            let schema = definition.resolved_schema();
            let has_password_rule = definition.rules.iter().any(Rule::is_password);
            if has_password_rule || schema.as_ref().is_some_and(Schema::is_password) {
                for name in definition.names(declared_name) {
                    if name.contains('.') {
                        for (resolved, _) in self.resolve_all_submitted(object, name, true) {
                            let mut path = segments.clone();
                            path.extend(resolved);
                            paths.push(path);
                        }
                    } else {
                        let confirmation = format!("{name}_confirmation");
                        if object.contains_key(name) || object.contains_key(&confirmation) {
                            let mut path = segments.clone();
                            path.push(name.to_owned());
                            paths.push(path);
                        }
                    }
                }
            }
            let Some(schema) = schema else {
                continue;
            };
            if matches!(peel_nullable(&schema), Schema::Password) && has_password_rule {
                continue;
            }

            // Recurse into every submitted name and alias so duplicate/aliased keys never leak passwords...
            let check_confirmation = !schema.is_password() && schema.contains_password();
            for candidate in definition.names(declared_name) {
                let confirmation = check_confirmation.then(|| format!("{candidate}_confirmation"));
                for name in std::iter::once(candidate).chain(confirmation.as_deref()) {
                    let submitted: Vec<(Vec<String>, &InputValue)> = if name.contains('.') {
                        self.resolve_all_submitted(object, name, false)
                            .into_iter()
                            .filter_map(|(resolved, value)| Some((resolved, value?)))
                            .collect()
                    } else {
                        object
                            .get(name)
                            .map(|value| (vec![name.to_owned()], value))
                            .into_iter()
                            .collect()
                    };
                    for (resolved, value) in submitted {
                        let saved = segments.len();
                        segments.extend(resolved);
                        schema.collect_password_paths(value, segments, paths);
                        segments.truncate(saved);
                    }
                }
            }
        }
    }

    fn contains_password_inner(&self, visited: &mut HashSet<usize>) -> bool {
        for definition in self.0.values() {
            if definition.rules.iter().any(Rule::is_password)
                || definition
                    .each_rules
                    .as_ref()
                    .is_some_and(|rules| rules.iter().any(Rule::is_password))
            {
                return true;
            }
            if let Some(Children::Schema(f) | Children::EachTyped(f)) = &definition.children
                && visited.insert(*f as usize)
                && definition
                    .resolved_schema()
                    .is_some_and(|schema| schema.contains_password_inner(visited))
            {
                return true;
            }
        }
        false
    }

    fn submitted_for<'a, 'v>(
        &self,
        declared_name: &'a str,
        definition: &'a Definition,
        object: &'v InputObject,
    ) -> (Cow<'a, str>, Option<&'v InputValue>) {
        if declared_name.contains('.') {
            definition
                .names(declared_name)
                .find_map(|candidate| self.resolve_submitted(object, candidate))
                .map_or((Cow::Borrowed(declared_name), None), |(name, value)| {
                    (Cow::Owned(name), Some(value))
                })
        } else {
            definition
                .submitted_direct(declared_name, object)
                .map_or((Cow::Borrowed(declared_name), None), |(name, value)| {
                    (Cow::Borrowed(name), Some(value))
                })
        }
    }

    /// Every name of the field that `name` names, by its declared name or an alias.
    pub(super) fn names<'a>(&'a self, name: &'a str) -> Vec<&'a str> {
        self.definition(name).map_or_else(
            || vec![name],
            |(declared, definition)| definition.names(declared).collect(),
        )
    }

    pub(super) fn primary_name<'a>(&'a self, name: &'a str) -> &'a str {
        self.definition(name).map_or(name, |(declared, _)| declared.as_str())
    }

    fn definition(&self, name: &str) -> Option<(&String, &Definition)> {
        self.0.get_key_value(name).or_else(|| {
            self.0
                .iter()
                .find(|(_, definition)| definition.aliases.iter().any(|alias| alias == name))
        })
    }

    fn submitted_at<'a>(&self, object: &'a InputObject, path: &str) -> Option<&'a InputValue> {
        self.resolve_submitted(object, path).map(|(_, value)| value)
    }

    /// Resolves `path` through declared objects, lists, and maps one segment at a time, honoring
    /// serde aliases and never letting a literal dotted key shadow a nested field.
    fn resolve_submitted<'a>(&self, object: &'a InputObject, path: &str) -> Option<(String, &'a InputValue)> {
        if let Some((head, tail)) = path.split_once('.') {
            return match self.definition(head) {
                Some((declared, definition)) => {
                    let (head_name, value) = definition.submitted_direct(declared, object)?;
                    let (tail_path, value) = match definition.resolved_schema() {
                        Some(schema) => schema.resolve_submitted(value, tail)?,
                        None if definition.list => {
                            let (index, rest) = split_segment(tail);
                            let (submitted_key, item) = list_item(value, index)?;
                            match rest {
                                None => (submitted_key, item),
                                Some(rest) => (
                                    format!("{submitted_key}.{rest}"),
                                    crate::http::input::descend_input(item, rest.split('.'))?,
                                ),
                            }
                        }
                        None => (
                            tail.to_owned(),
                            crate::http::input::descend_input(value, tail.split('.'))?,
                        ),
                    };
                    Some((format!("{head_name}.{tail_path}"), value))
                }
                None => {
                    let value = object.get(head)?;
                    let value = crate::http::input::descend_input(value, tail.split('.'))?;
                    Some((path.to_owned(), value))
                }
            };
        }

        match self.definition(path) {
            Some((declared, definition)) => definition
                .submitted_direct(declared, object)
                .map(|(name, value)| (name.to_owned(), value)),
            None => object.get(path).map(|value| (path.to_owned(), value)),
        }
    }

    /// Resolves every submitted path matching `path`, exploring all serde aliases at each segment
    /// so password redaction cannot miss duplicate or aliased keys.
    fn resolve_all_submitted<'a>(
        &self,
        object: &'a InputObject,
        path: &str,
        include_confirmations: bool,
    ) -> Vec<(Vec<String>, Option<&'a InputValue>)> {
        let mut results = Vec::new();
        if let Some((head, tail)) = path.split_once('.') {
            match self.definition(head) {
                Some((declared, definition)) => {
                    let schema = definition.resolved_schema();
                    for candidate in definition.names(declared) {
                        let Some(value) = object.get(candidate) else {
                            continue;
                        };
                        match &schema {
                            Some(schema) => results.extend(
                                schema
                                    .resolve_all_submitted(value, tail, include_confirmations)
                                    .into_iter()
                                    .map(|found| prefixed([candidate.to_owned()], found)),
                            ),
                            None if definition.list => {
                                let (index, rest) = split_segment(tail);
                                let Some((submitted_key, item)) = list_item(value, index) else {
                                    continue;
                                };
                                let head = [candidate.to_owned(), submitted_key];
                                match rest {
                                    None => results.push((head.into(), Some(item))),
                                    Some(rest) => results.extend(
                                        descend_with_confirmation(item, rest, include_confirmations)
                                            .map(|found| prefixed(head, found)),
                                    ),
                                }
                            }
                            None => results.extend(
                                descend_with_confirmation(value, tail, include_confirmations)
                                    .map(|found| prefixed([candidate.to_owned()], found)),
                            ),
                        }
                    }
                }
                None => results.extend(
                    object
                        .get(head)
                        .and_then(|value| descend_with_confirmation(value, tail, include_confirmations))
                        .map(|found| prefixed([head.to_owned()], found)),
                ),
            }
            return results;
        }

        match self.definition(path) {
            Some((declared, definition)) => {
                for candidate in definition.names(declared) {
                    if let Some(value) = object.get(candidate) {
                        results.push((vec![candidate.to_owned()], Some(value)));
                    } else if include_confirmations && object.contains_key(&format!("{candidate}_confirmation")) {
                        results.push((vec![candidate.to_owned()], None));
                    }
                }
            }
            None => {
                if let Some(value) = object.get(path) {
                    results.push((vec![path.to_owned()], Some(value)));
                } else if include_confirmations && object.contains_key(&format!("{path}_confirmation")) {
                    results.push((vec![path.to_owned()], None));
                }
            }
        }
        results
    }

    fn label_for(&self, path: &str) -> Option<String> {
        for (declared_name, definition) in &self.0 {
            for name in definition.names(declared_name) {
                if path == name {
                    return definition.presentation.label.clone();
                }
                let Some(rest) = path.strip_prefix(name).and_then(|rest| rest.strip_prefix('.')) else {
                    continue;
                };
                if let Some(schema) = definition.resolved_schema()
                    && let Some(label) = schema.label_for(rest, definition.item_presentation.label.as_deref())
                {
                    return Some(label);
                }
            }
        }
        None
    }

    fn date_formats_for(&self, path: &str) -> Option<Vec<String>> {
        self.0.iter().find_map(|(declared_name, definition)| {
            definition.names(declared_name).find_map(|name| {
                if path == name {
                    return definition.rules.iter().find_map(Rule::date_formats).map(<[_]>::to_vec);
                }
                let rest = path.strip_prefix(name)?.strip_prefix('.')?;
                definition.resolved_schema()?.date_formats_for(Some(rest))
            })
        })
    }
}

struct ValidateContext<'a> {
    input: &'a InputObject,
    failed_paths: &'a HashMap<String, DecodeFailure>,
    request: Option<&'a Request>,
    mode: ValidationMode,
}

impl ValidateContext<'_> {
    /// The field at the walk's current path, which `owner` declares.
    fn field<'f>(
        &'f self,
        walk: &'f WalkPath,
        owner: Owner<'f>,
        presentation: &'f Presentation,
        value: Option<&'f InputValue>,
        decoded: &'f Decoded<'f>,
    ) -> Field<'f> {
        Field {
            name: walk.dotted(),
            value,
            input: self.input,
            decoded,
            decoded_object: owner.decoded,
            object: owner.object,
            key: None,
            scope: walk.scope(owner.scope),
            parent_segments: walk.parent_segments(owner.scope),
            rules: owner.rules,
            own_rules: &[],
            presentation,
            request: self.request,
            message_override: None,
            from_type: false,
            mode: self.mode,
            is_option: false,
            confirm: None,
            failed_paths: self.failed_paths,
        }
    }
}

/// The object that declares the rules being checked, where a rule looks up sibling fields.
#[derive(Clone, Copy)]
struct Owner<'a> {
    object: &'a InputObject,
    rules: &'a Rules,
    decoded: Option<&'a Decoded<'a>>,
    scope: ParentScope,
}

/// The text a transform such as `trim` rewrote, which rules check in place of the submitted text.
fn transformed_text(decoded: &Decoded<'_>, raw: Option<&InputValue>) -> Option<InputValue> {
    match (decoded, raw.and_then(InputValue::as_str)) {
        (Decoded::String(text), Some(raw)) if raw != text.as_ref() => Some(InputValue::string(text)),
        _ => None,
    }
}

fn lookup_decoded_field<'a>(
    decoded_object: Option<&'a Decoded<'a>>,
    declared_name: &str,
    rules: &Rules,
    raw_value: Option<&'a InputValue>,
) -> (DecodedRef<'a>, bool, Option<&'a dyn ConfirmOps>) {
    if let Some(decoded_obj) = decoded_object {
        if declared_name.contains('.') {
            if let Some((decoded, _, is_option)) = decoded_obj.get_path(declared_name, rules) {
                return (DecodedRef::Borrowed(decoded), is_option, None);
            }
        } else if let Decoded::Struct(s) = decoded_obj
            && let Some(field) = s.fields.get(declared_name)
        {
            return (
                DecodedRef::Borrowed(&field.value),
                field.is_option,
                field.confirm.as_deref(),
            );
        }
    }
    let fallback = raw_value.map_or(Decoded::Missing, Decoded::Raw);
    (DecodedRef::Owned(fallback), false, None)
}

/// Reusable dotted path and segment stack for recursive validation walks so collection items don't
/// clone the full parent prefix on every element.
#[derive(Default)]
struct WalkPath {
    dotted: String,
    segments: Vec<String>,
}

/// Snapshot of the enclosing struct's prefix in [`WalkPath`], passed as lengths instead of borrows
/// so the walker can push and pop child segments without cloning the parent path.
#[derive(Clone, Copy, Default)]
struct ParentScope {
    dotted_len: usize,
    segment_len: usize,
}

impl WalkPath {
    const fn snapshot(&self) -> ParentScope {
        ParentScope {
            dotted_len: self.dotted.len(),
            segment_len: self.segments.len(),
        }
    }

    fn push(&mut self, segment: &str) -> usize {
        let prev_len = self.dotted.len();
        if !self.dotted.is_empty() {
            self.dotted.push('.');
        }
        self.dotted.push_str(segment);
        self.segments.push(segment.to_owned());
        prev_len
    }

    fn push_owned(&mut self, segment: String) -> usize {
        let prev_len = self.dotted.len();
        if !self.dotted.is_empty() {
            self.dotted.push('.');
        }
        self.dotted.push_str(&segment);
        self.segments.push(segment);
        prev_len
    }

    fn pop(&mut self, prev_len: usize) {
        self.dotted.truncate(prev_len);
        self.segments.pop();
    }

    fn dotted(&self) -> &str {
        &self.dotted
    }

    fn scope(&self, parent: ParentScope) -> &str {
        &self.dotted[..parent.dotted_len]
    }

    fn parent_segments(&self, parent: ParentScope) -> &[String] {
        &self.segments[..parent.segment_len]
    }
}

#[derive(Clone, Copy)]
struct ChildConfig<'a> {
    presentation: &'a Presentation,
    item_presentation: &'a Presentation,
    each_rules: Option<&'a [Rule]>,
    nullable_items: bool,
    fallback_schema: Option<&'a Schema>,
}

impl<'a> ChildConfig<'a> {
    fn nested(presentation: &'a Presentation) -> Self {
        Self {
            presentation,
            item_presentation: &DEFAULT_PRESENTATION,
            each_rules: None,
            nullable_items: false,
            fallback_schema: None,
        }
    }
}

fn decode_failure_check<'a>(failure: DecodeFailure, raw: Option<&'a InputValue>) -> (Decoded<'a>, fn(&Rule) -> bool) {
    match failure {
        DecodeFailure::MissingOrNull => (
            if raw.is_some() { Decoded::Null } else { Decoded::Missing },
            Rule::implicit,
        ),
        DecodeFailure::TypeMismatch => (raw.map_or(Decoded::Missing, Decoded::Raw), Rule::is_format_or_type_rule),
    }
}

fn validate_decoded_children<'a>(
    decoded: &'a Decoded<'a>,
    raw: Option<&'a InputValue>,
    walk: &'a mut WalkPath,
    owner: Owner<'a>,
    config: ChildConfig<'a>,
    ctx: &'a ValidateContext<'a>,
    validation: &'a mut Validation,
) -> std::pin::Pin<Box<dyn Future<Output = crate::Result<()>> + Send + 'a>> {
    Box::pin(async move {
        match decoded {
            Decoded::Struct(child_struct) => {
                let child_rules = (child_struct.rules)();
                let child_obj = raw.and_then(InputValue::as_object).unwrap_or(&EMPTY_OBJECT);
                return child_rules
                    .validate_decoded_object(Some(decoded), child_obj, walk, ctx, validation)
                    .await;
            }
            Decoded::Raw(raw_val) => {
                let Some(schema) = config.fallback_schema else {
                    return Ok(());
                };
                let owner = Owner { decoded: None, ..owner };
                return schema.validate_raw(raw_val, walk, owner, config, ctx, validation).await;
            }
            Decoded::Map(map) => {
                if map.has_colliding_keys {
                    reject_once(
                        validation,
                        walk.dotted(),
                        &Message::rule("invalid"),
                        config.presentation,
                    );
                    return Ok(());
                }
            }
            Decoded::Set(set) => {
                if set.has_colliding_items {
                    reject_once(
                        validation,
                        walk.dotted(),
                        &Message::rule("invalid"),
                        config.presentation,
                    );
                    return Ok(());
                }
            }
            Decoded::List(items) => {
                let raw_items = raw.and_then(InputValue::as_array);
                if raw_items.is_some() || raw.and_then(list_entries).is_none() {
                    return validate_decoded_slice(items, raw_items, walk, owner, config, ctx, validation).await;
                }
            }
            _ => return Ok(()),
        }

        for (key, value, raw) in collection_entries(decoded, raw).unwrap_or_default() {
            let Some(value) = value else { continue };
            if validation.errors.is_full() {
                return Ok(());
            }
            let prev_len = walk.push_owned(key);
            validation.remember_presentation(walk.dotted(), config.item_presentation);
            let result = validate_decoded_entry(value, raw, walk, owner, config, ctx, validation).await;
            walk.pop(prev_len);
            result?;
        }
        Ok(())
    })
}

/// A collection's entry: its submitted key, its decoded value unless the collection is untyped, and its
/// submitted value.
type CollectionEntry<'a> = (String, Option<&'a Decoded<'a>>, Option<&'a InputValue>);

/// The entries of a list, set, or map in submitted order, or `None` when the value isn't a collection.
fn collection_entries<'a>(decoded: &'a Decoded<'a>, raw: Option<&'a InputValue>) -> Option<Vec<CollectionEntry<'a>>> {
    let indexed = |items: &'a [Decoded<'a>], raw_items: Option<&'a [InputValue]>| {
        items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let raw = raw_items.and_then(|raw_items| raw_items.get(index));
                (index.to_string(), Some(item), raw)
            })
            .collect()
    };

    let entries = match decoded {
        Decoded::Map(map) => {
            let raw_object = raw.and_then(InputValue::as_object);
            map.entries
                .iter()
                .map(|(key, _, value)| (key.clone(), Some(value), raw_object.and_then(|obj| obj.get(key))))
                .collect()
        }
        // A set walks each distinct stored item once at its first submitted position, plus...
        // every submitted entry that failed to decode (see `project_set`)...
        Decoded::Set(set) => match raw.and_then(sorted_list_entries) {
            Some(mut raw_entries) => set
                .walk
                .iter()
                .filter_map(|&(pos, idx)| {
                    let (key, raw_entry) = raw_entries.get_mut(pos)?;
                    let value = set.items.get(idx)?;
                    Some((std::mem::take(key), Some(value), Some(*raw_entry)))
                })
                .collect(),
            None => indexed(&set.items, None),
        },
        Decoded::List(items) => {
            let raw_items = raw.and_then(InputValue::as_array);
            let sparse = raw.filter(|_| raw_items.is_none()).and_then(list_entries);
            match sparse {
                // Keep the submitted order of a sparse object such as `{"7": .., "2": ..}`, pairing each...
                // entry with the item its index sorts to...
                Some(raw_entries) => {
                    let mut by_index: Vec<usize> = (0..raw_entries.len()).collect();
                    by_index.sort_by_key(|&at| raw_entries[at].0.parse::<usize>().unwrap_or(usize::MAX));
                    let mut item_at = vec![0; raw_entries.len()];
                    for (item, submitted) in by_index.into_iter().enumerate() {
                        item_at[submitted] = item;
                    }
                    raw_entries
                        .into_iter()
                        .zip(item_at)
                        .filter_map(|((key, raw), item)| Some((key, Some(items.get(item)?), Some(raw))))
                        .collect()
                }
                None => indexed(items, raw_items),
            }
        }
        Decoded::Raw(value) => {
            let entries = match value.kind() {
                InputKind::Array(items) => array_entries(items),
                InputKind::Object(items) => object_entries(items),
                _ => return None,
            };
            entries.into_iter().map(|(key, raw)| (key, None, Some(raw))).collect()
        }
        _ => return None,
    };
    Some(entries)
}

async fn validate_decoded_slice<'a>(
    items: &'a [Decoded<'a>],
    raw_items: Option<&'a [InputValue]>,
    walk: &'a mut WalkPath,
    owner: Owner<'a>,
    config: ChildConfig<'a>,
    ctx: &'a ValidateContext<'a>,
    validation: &'a mut Validation,
) -> crate::Result<()> {
    let has_presentation = (config.item_presentation.label.is_some() || config.item_presentation.invalid.is_some())
        && validation.needs_presentations_under(walk.dotted());
    let has_item_rules = config
        .each_rules
        .is_some_and(|rules| !validation.ancestor_failed || rules.iter().any(|rule| !rule.queries_database()));
    if !has_item_rules
        && ctx.failed_paths.is_empty()
        && !has_presentation
        && !items.iter().any(|item| {
            matches!(
                item,
                Decoded::Struct(_) | Decoded::List(_) | Decoded::Set(_) | Decoded::Map(_) | Decoded::Raw(_)
            )
        })
    {
        return Ok(());
    }

    for (index, value) in items.iter().enumerate() {
        if validation.errors.is_full() {
            return Ok(());
        }
        let raw = raw_items.and_then(|slice| slice.get(index));
        let prev_len = walk.push_owned(index.to_string());
        if has_presentation {
            validation.remember_presentation(walk.dotted(), config.item_presentation);
        }
        let result = validate_decoded_entry(value, raw, walk, owner, config, ctx, validation).await;
        walk.pop(prev_len);
        result?;
    }
    Ok(())
}

fn validate_decoded_entry<'a>(
    entry_val: &'a Decoded<'a>,
    entry_raw: Option<&'a InputValue>,
    walk: &'a mut WalkPath,
    owner: Owner<'a>,
    config: ChildConfig<'a>,
    ctx: &'a ValidateContext<'a>,
    validation: &'a mut Validation,
) -> std::pin::Pin<Box<dyn Future<Output = crate::Result<()>> + Send + 'a>> {
    Box::pin(async move {
        if !ctx.failed_paths.is_empty()
            && let Some(&failure) = ctx.failed_paths.get(walk.dotted())
        {
            if let Some(rules) = config.each_rules {
                let (decoded_for_err, filter) = decode_failure_check(failure, entry_raw);
                let item = Field {
                    is_option: config.nullable_items,
                    ..ctx.field(walk, owner, config.item_presentation, entry_raw, &decoded_for_err)
                };
                validate_matching_rules(rules, config.nullable_items, &item, validation, filter).await?;
            }
            return Ok(());
        }

        let entry_nullable = config.nullable_items || entry_val.is_null();
        if let Some(rules) = config.each_rules {
            let transformed_entry = transformed_text(entry_val, entry_raw);
            let item = Field {
                is_option: entry_nullable,
                ..ctx.field(
                    walk,
                    owner,
                    config.item_presentation,
                    transformed_entry.as_ref().or(entry_raw),
                    entry_val,
                )
            };
            if !validate_rules(rules, entry_nullable, &item, validation).await? {
                return Ok(());
            }
        }
        if entry_val.is_null() && entry_nullable {
            return Ok(());
        }

        let prev_ancestor_failed = validation.ancestor_failed;
        validation.ancestor_failed = prev_ancestor_failed || validation.failed(walk.dotted());
        let result = validate_decoded_children(
            entry_val,
            entry_raw,
            walk,
            owner,
            ChildConfig::nested(config.item_presentation),
            ctx,
            validation,
        )
        .await;
        validation.ancestor_failed = prev_ancestor_failed;
        result
    })
}

impl Schema {
    fn is_collection(&self) -> bool {
        match self {
            Self::List(_) | Self::Map(_) => true,
            Self::Nullable(inner) | Self::And(_, inner) => inner.is_collection(),
            Self::Object(_) | Self::Values(_) | Self::Password => false,
        }
    }

    fn is_password(&self) -> bool {
        match self {
            Self::Password => true,
            Self::Nullable(inner) | Self::And(_, inner) => inner.is_password(),
            Self::Object(_) | Self::List(_) | Self::Map(_) | Self::Values(_) => false,
        }
    }

    fn has_confirmed_inner(&self, visited: &mut HashSet<usize>) -> bool {
        match self {
            Self::Values(rules) => rules.iter().any(Rule::is_confirmed),
            Self::And(rules, inner) => rules.iter().any(Rule::is_confirmed) || inner.has_confirmed_inner(visited),
            Self::Nullable(inner) | Self::List(inner) | Self::Map(inner) => inner.has_confirmed_inner(visited),
            Self::Object(rules) => rules.has_confirmed_inner(visited),
            Self::Password => false,
        }
    }

    /// Walks an untyped [`InputValue`] against this schema (for standalone `Rules::validate` and
    /// manual `impl Validate` types that don't project a typed struct).
    fn validate_raw<'a>(
        &'a self,
        value: &'a InputValue,
        walk: &'a mut WalkPath,
        owner: Owner<'a>,
        config: ChildConfig<'a>,
        ctx: &'a ValidateContext<'a>,
        validation: &'a mut Validation,
    ) -> std::pin::Pin<Box<dyn Future<Output = crate::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let decoded = Decoded::Raw(value);
            let password_rules;
            let rules = match self {
                Self::Nullable(inner) => {
                    let inner = peel_nullable(inner);
                    if !value.is_null() {
                        return inner.validate_raw(value, walk, owner, config, ctx, validation).await;
                    }
                    if let Self::Values(rules) | Self::And(rules, _) = inner {
                        let item = Field {
                            is_option: true,
                            ..ctx.field(walk, owner, config.presentation, Some(value), &decoded)
                        };
                        validate_rules(rules, true, &item, validation).await?;
                    }
                    return Ok(());
                }
                Self::Object(rules) => {
                    match value.as_object() {
                        Some(object) => {
                            rules
                                .validate_decoded_object(None, object, walk, ctx, validation)
                                .await?;
                        }
                        None => reject_once(validation, walk.dotted(), &shape_message(value), config.presentation),
                    }
                    return Ok(());
                }
                Self::List(inner) | Self::Map(inner) => {
                    let entries = match value.kind() {
                        InputKind::Object(items) if matches!(self, Self::Map(_)) => Some(object_entries(items)),
                        _ if matches!(self, Self::List(_)) => list_entries(value),
                        _ => None,
                    };
                    let Some(entries) = entries else {
                        reject_once(validation, walk.dotted(), &shape_message(value), config.presentation);
                        return Ok(());
                    };
                    let entry_config = ChildConfig::nested(config.item_presentation);
                    for (entry_key, entry_value) in entries {
                        if validation.errors.is_full() {
                            return Ok(());
                        }
                        let prev_len = walk.push_owned(entry_key);
                        validation.remember_presentation(walk.dotted(), config.item_presentation);
                        let result = inner
                            .validate_raw(entry_value, walk, owner, entry_config, ctx, validation)
                            .await;
                        walk.pop(prev_len);
                        result?;
                    }
                    return Ok(());
                }
                Self::And(rules, inner) => {
                    let item = ctx.field(walk, owner, config.presentation, Some(value), &decoded);
                    if !validate_rules(rules, false, &item, validation).await? {
                        return Ok(());
                    }
                    let prev_ancestor_failed = validation.ancestor_failed;
                    validation.ancestor_failed = prev_ancestor_failed || validation.failed(walk.dotted());
                    let result = inner.validate_raw(value, walk, owner, config, ctx, validation).await;
                    validation.ancestor_failed = prev_ancestor_failed;
                    return result;
                }
                Self::Values(rules) => rules.as_slice(),
                Self::Password => {
                    password_rules = [Rule::__password()];
                    &password_rules
                }
            };
            let item = ctx.field(walk, owner, config.presentation, Some(value), &decoded);
            validate_rules(rules, false, &item, validation).await?;
            Ok(())
        })
    }

    fn contains_password(&self) -> bool {
        let mut visited = HashSet::new();
        self.contains_password_inner(&mut visited)
    }

    fn contains_password_inner(&self, visited: &mut HashSet<usize>) -> bool {
        match self {
            Self::Password => true,
            Self::Values(rules) => rules.iter().any(Rule::is_password),
            Self::And(rules, inner) => rules.iter().any(Rule::is_password) || inner.contains_password_inner(visited),
            Self::Nullable(inner) | Self::List(inner) | Self::Map(inner) => inner.contains_password_inner(visited),
            Self::Object(rules) => rules.contains_password_inner(visited),
        }
    }

    fn collect_password_paths(&self, value: &InputValue, segments: &mut Vec<String>, paths: &mut Vec<Vec<String>>) {
        match self {
            Self::Nullable(inner) => {
                if !value.is_null() {
                    inner.collect_password_paths(value, segments, paths);
                }
            }
            Self::Object(rules) => match value.as_object() {
                Some(object) => rules.collect_password_paths(object, segments, paths),
                None if self.contains_password() => paths.push(segments.clone()),
                None => {}
            },
            Self::List(inner) | Self::Map(inner) => {
                if !inner.contains_password() {
                    return;
                }
                match value.kind() {
                    InputKind::Array(items) if matches!(self, Self::List(_)) => {
                        for (index, item) in items.iter().enumerate() {
                            segments.push(index.to_string());
                            inner.collect_password_paths(item, segments, paths);
                            segments.pop();
                        }
                    }
                    InputKind::Object(items) => {
                        for (key, item) in items {
                            segments.push(key.clone());
                            inner.collect_password_paths(item, segments, paths);
                            segments.pop();
                        }
                    }
                    _ => paths.push(segments.clone()),
                }
            }
            Self::And(rules, inner) => {
                let has_password_rule = rules.iter().any(Rule::is_password);
                if has_password_rule {
                    paths.push(segments.clone());
                }
                if !(matches!(&**inner, Self::Password) && has_password_rule) {
                    inner.collect_password_paths(value, segments, paths);
                }
            }
            Self::Values(rules) => {
                if rules.iter().any(Rule::is_password) {
                    paths.push(segments.clone());
                }
            }
            Self::Password => {
                paths.push(segments.clone());
            }
        }
    }

    fn resolve_submitted<'a>(&self, value: &'a InputValue, path: &str) -> Option<(String, &'a InputValue)> {
        match self {
            Self::Nullable(inner) => {
                if value.is_null() {
                    return None;
                }
                inner.resolve_submitted(value, path)
            }
            Self::Object(rules) => {
                let object = value.as_object()?;
                rules.resolve_submitted(object, path)
            }
            Self::List(inner) => {
                let (index, tail) = split_segment(path);
                let (submitted_key, item) = list_item(value, index)?;
                match tail {
                    None => Some((submitted_key, item)),
                    Some(tail) => {
                        let (tail_path, value) = inner.resolve_submitted(item, tail)?;
                        Some((format!("{submitted_key}.{tail_path}"), value))
                    }
                }
            }
            Self::Map(inner) => {
                let (key, tail) = split_segment(path);
                let object = value.as_object()?;
                let item = object.get(key)?;
                match tail {
                    None => Some((key.to_owned(), item)),
                    Some(tail) => {
                        let (tail_path, value) = inner.resolve_submitted(item, tail)?;
                        Some((format!("{key}.{tail_path}"), value))
                    }
                }
            }
            Self::And(_, inner) => inner.resolve_submitted(value, path),
            Self::Values(_) => crate::http::input::descend_input(value, path.split('.')).map(|v| (path.to_owned(), v)),
            Self::Password => None,
        }
    }

    fn resolve_all_submitted<'a>(
        &self,
        value: &'a InputValue,
        path: &str,
        include_confirmations: bool,
    ) -> Vec<(Vec<String>, Option<&'a InputValue>)> {
        match self {
            Self::Nullable(inner) => {
                if value.is_null() {
                    return Vec::new();
                }
                inner.resolve_all_submitted(value, path, include_confirmations)
            }
            Self::Object(rules) => {
                let Some(object) = value.as_object() else {
                    return Vec::new();
                };
                rules.resolve_all_submitted(object, path, include_confirmations)
            }
            Self::List(inner) => {
                let (index, tail) = split_segment(path);
                let Some((submitted_key, item)) = list_item(value, index) else {
                    return Vec::new();
                };
                match tail {
                    None => vec![(vec![submitted_key], Some(item))],
                    Some(tail) => inner
                        .resolve_all_submitted(item, tail, include_confirmations)
                        .into_iter()
                        .map(|found| prefixed([submitted_key.clone()], found))
                        .collect(),
                }
            }
            Self::Map(inner) => {
                let (key, tail) = split_segment(path);
                let Some(object) = value.as_object() else {
                    return Vec::new();
                };
                match tail {
                    None => {
                        if let Some(item) = object.get(key) {
                            vec![(vec![key.to_owned()], Some(item))]
                        } else if include_confirmations && object.contains_key(&format!("{key}_confirmation")) {
                            vec![(vec![key.to_owned()], None)]
                        } else {
                            Vec::new()
                        }
                    }
                    Some(tail) => {
                        let Some(item) = object.get(key) else {
                            return Vec::new();
                        };
                        inner
                            .resolve_all_submitted(item, tail, include_confirmations)
                            .into_iter()
                            .map(|found| prefixed([key.to_owned()], found))
                            .collect()
                    }
                }
            }
            Self::And(_, inner) => inner.resolve_all_submitted(value, path, include_confirmations),
            Self::Values(_) => descend_with_confirmation(value, path, include_confirmations)
                .into_iter()
                .collect(),
            Self::Password => Vec::new(),
        }
    }

    fn label_for(&self, path: &str, item_label: Option<&str>) -> Option<String> {
        match self {
            Self::Nullable(inner) | Self::And(_, inner) => inner.label_for(path, item_label),
            Self::Object(rules) => rules.label_for(path),
            Self::List(inner) | Self::Map(inner) => {
                let (key, child) = split_segment(path);
                if matches!(self, Self::List(_)) && !is_list_index(key) {
                    return None;
                }
                match child {
                    None => item_label.map(str::to_owned),
                    Some(child) => inner.label_for(child, None),
                }
            }
            Self::Values(_) | Self::Password => None,
        }
    }

    /// The date formats declared at `path` inside this schema, or on the schema itself without a path.
    fn date_formats_for(&self, path: Option<&str>) -> Option<Vec<String>> {
        match (self, path) {
            (Self::Values(rules) | Self::And(rules, _), None) => {
                rules.iter().find_map(Rule::date_formats).map(<[_]>::to_vec)
            }
            (Self::Nullable(inner) | Self::And(_, inner), _) => inner.date_formats_for(path),
            (Self::Object(rules), Some(path)) => rules.date_formats_for(path),
            (Self::List(inner) | Self::Map(inner), Some(path)) => inner.date_formats_for(split_segment(path).1),
            _ => None,
        }
    }
}

fn split_segment(path: &str) -> (&str, Option<&str>) {
    path.split_once('.')
        .map_or((path, None), |(head, tail)| (head, Some(tail)))
}

fn prefixed<const N: usize>(
    head: [String; N],
    (tail, found): (Vec<String>, Option<&InputValue>),
) -> (Vec<String>, Option<&InputValue>) {
    (head.into_iter().chain(tail).collect(), found)
}

fn descend_with_confirmation<'a>(
    value: &'a InputValue,
    path: &str,
    include_confirmations: bool,
) -> Option<(Vec<String>, Option<&'a InputValue>)> {
    if let Some(found) = crate::http::input::descend_input(value, path.split('.')) {
        return Some((path.split('.').map(str::to_owned).collect(), Some(found)));
    }
    if include_confirmations {
        let confirmation = format!("{path}_confirmation");
        if crate::http::input::descend_input(value, confirmation.split('.')).is_some() {
            return Some((path.split('.').map(str::to_owned).collect(), None));
        }
    }
    None
}

/// Zero-allocation matcher for `Precognition-Validate-Only` headers.
///
/// Matches comma-separated dotted field patterns where `*` matches one or more
/// non-`.` characters within a segment, matching the same inputs as the former
/// regex without compiling an NFA/DFA from untrusted header text.
pub(crate) struct ValidateOnly(String);

impl ValidateOnly {
    pub(crate) fn new(value: &str) -> Self {
        Self(value.to_owned())
    }

    pub(crate) fn matches(&self, path: &str) -> bool {
        self.0.split(',').any(|pattern| matches_dotted_pattern(pattern, path))
    }
}

fn matches_dotted_pattern(pattern: &str, path: &str) -> bool {
    let mut pat_segments = pattern.split('.');
    let mut path_segments = path.split('.');
    loop {
        match (pat_segments.next(), path_segments.next()) {
            (Some(pat), Some(seg)) => {
                if !matches_segment(pat, seg) {
                    return false;
                }
            }
            (None, None) => return true,
            _ => return false,
        }
    }
}

fn matches_segment(pattern: &str, segment: &str) -> bool {
    if pattern == "*" {
        return !segment.is_empty();
    }
    if !pattern.contains('*') {
        return pattern == segment;
    }
    let (p, s) = (pattern.as_bytes(), segment.as_bytes());
    let (mut pi, mut si) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while si < s.len() || pi < p.len() {
        if pi < p.len() && p[pi] == b'*' {
            if si >= s.len() {
                return false;
            }
            let ch_len = segment[si..].chars().next().map_or(1, char::len_utf8);
            si += ch_len;
            pi += 1;
            star = Some((pi, si));
        } else if pi < p.len() && si < s.len() && p[pi] == s[si] {
            pi += 1;
            si += 1;
        } else if let Some((star_pi, star_si)) = star
            && star_si < s.len()
        {
            let ch_len = segment[star_si..].chars().next().map_or(1, char::len_utf8);
            let next_si = star_si + ch_len;
            pi = star_pi;
            si = next_si;
            star = Some((star_pi, next_si));
        } else {
            return false;
        }
    }
    true
}

#[derive(Default)]
pub(crate) struct Validation {
    pub(crate) errors: InvalidInput,
    only: Option<ValidateOnly>,
    stopped: Vec<String>,
    presentations: IndexMap<String, Presentation>,
    submitted_paths: IndexMap<String, String>,
    // Only decode errors and conflicts need these lookups, so valid requests avoid per-item allocations...
    needed_exact: HashSet<String>,
    needed_prefixes: HashSet<String>,
    ancestor_failed: bool,
    oversized: Vec<String>,
}

impl Validation {
    fn new(
        only: Option<ValidateOnly>,
        failed_paths: &HashMap<String, DecodeFailure>,
        request: Option<&Request>,
    ) -> Self {
        let mut validation = Self {
            only,
            ..Self::default()
        };
        for path in failed_paths.keys() {
            validation.mark_needed(path);
        }
        if let Some(request) = request {
            for conflict in request.conflicts() {
                validation.mark_needed(&conflict.join("."));
            }
        }
        validation
    }

    fn failed(&self, path: &str) -> bool {
        self.errors.errors().contains_key(path) || self.oversized.iter().any(|list| list == path)
    }

    fn has_failed_ancestor(&self, mut path: &str) -> bool {
        while let Some((parent, _)) = path.rsplit_once('.') {
            if self.failed(parent) {
                return true;
            }
            path = parent;
        }
        false
    }

    fn mark_needed(&mut self, path: &str) {
        if path.is_empty() || !self.needed_exact.insert(path.to_owned()) {
            return;
        }
        self.needed_prefixes.insert(path.to_owned());
        let mut rest = path;
        while let Some((prefix, _)) = rest.rsplit_once('.') {
            if !self.needed_prefixes.insert(prefix.to_owned()) {
                break;
            }
            rest = prefix;
        }
    }

    fn needs_presentations_under(&self, prefix: &str) -> bool {
        if self.needed_exact.is_empty() {
            return false;
        }
        prefix.is_empty() || self.needed_prefixes.contains(prefix)
    }

    fn includes(&self, path: &str) -> bool {
        self.only.as_ref().is_none_or(|only| only.matches(path))
    }

    fn remember_submitted_path(&mut self, declared_path: &str, submitted: &str) {
        if self.needed_prefixes.is_empty() || !self.needed_prefixes.contains(declared_path) {
            return;
        }
        self.submitted_paths
            .insert(declared_path.to_owned(), submitted.to_owned());
        let rewritten: Vec<String> = self
            .needed_exact
            .iter()
            .filter_map(|needed| {
                if needed == declared_path {
                    Some(submitted.to_owned())
                } else {
                    needed
                        .strip_prefix(declared_path)
                        .and_then(|rest| rest.strip_prefix('.'))
                        .map(|rest| format!("{submitted}.{rest}"))
                }
            })
            .collect();
        for path in rewritten {
            self.mark_needed(&path);
        }
    }

    fn remember_presentation(&mut self, path: &str, presentation: &Presentation) {
        if (presentation.label.is_some() || presentation.invalid.is_some()) && self.needed_exact.contains(path) {
            self.presentations.insert(path.to_owned(), presentation.clone());
        }
    }

    /// Reject a segment path with the `invalid` message, after the rules ran.
    pub(crate) fn reject(&mut self, segments: &[String]) {
        let path = segments.join(".");
        if !self.includes(&path) {
            return;
        }
        let presentation = self.presentations.get(&path).cloned().unwrap_or_default();
        add_error(
            &mut self.errors,
            &path,
            Message::rule("invalid").render(&path, &presentation, None),
        );
    }

    /// Merges decode errors for fields without rule errors and outside stopped parents, formatted
    /// with the field presentations gathered from the final rules.
    pub(crate) fn merge_decode_errors(&mut self, errors: Vec<DecodeError>) {
        for error in errors {
            if self.errors.is_full() {
                break;
            }
            let field = if error.path.is_empty() {
                "input".to_owned()
            } else {
                self.submitted_path(&error.key())
            };
            if !error.path.is_empty() && !self.includes(&field) {
                continue;
            }
            let has_rule_errors = self.errors.errors().contains_key(&field);
            let has_stopped_parent = self
                .stopped
                .iter()
                .any(|parent| field.strip_prefix(parent).is_some_and(|rest| rest.starts_with('.')));
            if has_rule_errors || has_stopped_parent {
                continue;
            }
            let presentation = self.presentations.get(&field).unwrap_or(&DEFAULT_PRESENTATION);
            let rendered = error.message.render(&field, presentation, None);
            add_error(&mut self.errors, &field, rendered);
        }
    }

    // Serde can name the declared field when rejecting a recovery placeholder for an alias...
    fn submitted_path(&self, path: &str) -> String {
        let mut submitted = String::new();
        for segment in path.split('.') {
            if !submitted.is_empty() {
                submitted.push('.');
            }
            submitted.push_str(segment);
            if let Some(alias) = self.submitted_paths.get(&submitted) {
                submitted.clone_from(alias);
            }
        }
        submitted
    }
}

pub(crate) fn strip_failed_lenient(
    input: &mut InputObject,
    rules: &Rules,
    lenient: Lenient,
    paths: impl IntoIterator<Item = impl AsRef<str>>,
) -> bool {
    let mut removed = false;
    for path in paths {
        let root = path.as_ref().split('.').next().unwrap_or_default();
        if lenient.contains(rules, root) {
            for name in rules.names(root) {
                if input.shift_remove(name).is_some() {
                    removed = true;
                }
            }
        }
    }
    removed
}

pub(super) fn child_path(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}.{name}")
    }
}

/// Parses a canonical base-10 non-negative list index (no leading zeros or signs).
pub(super) fn parse_list_index(key: &str) -> Option<usize> {
    match key.as_bytes() {
        [b'0'] => Some(0),
        [b'1'..=b'9', rest @ ..] if rest.iter().all(u8::is_ascii_digit) => key.parse::<usize>().ok(),
        _ => None,
    }
}

pub(super) fn is_list_index(key: &str) -> bool {
    parse_list_index(key).is_some()
}

/// Resolves the `index`-th decoded element of a list, matching `typed::deserialize_seq`'s
/// sorted-index order for sparse numeric objects, returning `(submitted_key, value)`.
fn list_item<'a>(value: &'a InputValue, index: &str) -> Option<(String, &'a InputValue)> {
    let position = parse_list_index(index)?;
    match value.kind() {
        InputKind::Array(items) => items.get(position).map(|item| (index.to_owned(), item)),
        _ => sorted_list_entries(value)?.into_iter().nth(position),
    }
}

/// The entries that a list's item rules check: an array, or an object whose keys are all canonical
/// list indexes, in submitted order.
fn list_entries(value: &InputValue) -> Option<Vec<(String, &InputValue)>> {
    match value.kind() {
        InputKind::Array(items) => Some(array_entries(items)),
        InputKind::Object(items) if items.keys().all(|key| is_list_index(key)) => Some(object_entries(items)),
        _ => None,
    }
}

/// The entries of a list or tuple sorted in the same numeric index order `typed::deserialize_seq` uses.
pub(super) fn sorted_list_entries(value: &InputValue) -> Option<Vec<(String, &InputValue)>> {
    match value.kind() {
        InputKind::Array(items) => Some(array_entries(items)),
        InputKind::Object(items) if items.keys().all(|key| is_list_index(key)) => {
            let mut entries: Vec<_> = items.iter().collect();
            entries.sort_by_key(|(key, _)| key.parse::<usize>().unwrap_or(usize::MAX));
            Some(entries.into_iter().map(|(key, value)| (key.clone(), value)).collect())
        }
        _ => None,
    }
}

fn array_entries(items: &[InputValue]) -> Vec<(String, &InputValue)> {
    items
        .iter()
        .enumerate()
        .map(|(index, item)| (index.to_string(), item))
        .collect()
}

fn object_entries(items: &InputObject) -> Vec<(String, &InputValue)> {
    items.iter().map(|(key, value)| (key.clone(), value)).collect()
}

/// Rejects the value at `path`, unless the path already has an error.
fn reject_once(validation: &mut Validation, path: &str, message: &Message, presentation: &Presentation) {
    if validation.includes(path) && !validation.errors.errors().contains_key(path) {
        add_error(&mut validation.errors, path, message.render(path, presentation, None));
    }
}

fn shape_message(value: &InputValue) -> Message {
    if value.is_null() {
        Message::rule("required")
    } else {
        Message::rule("array").implied_by_type()
    }
}

async fn validate_rules(
    rules: &[Rule],
    nullable: bool,
    field: &Field<'_>,
    validation: &mut Validation,
) -> crate::Result<bool> {
    validate_matching_rules(rules, nullable, field, validation, |_| true).await
}

async fn validate_matching_rules(
    rules: &[Rule],
    nullable: bool,
    field: &Field<'_>,
    validation: &mut Validation,
    filter: fn(&Rule) -> bool,
) -> crate::Result<bool> {
    // An unselected parent can still have selected children, and some of a list's rules report on them...
    let selected = validation.includes(field.name);
    if !selected && !rules.iter().any(Rule::reports_on_items) {
        return Ok(true);
    }
    let field = &Field {
        own_rules: rules,
        ..*field
    };
    let bail = rules.iter().any(Rule::is_bail);
    for rule in rules {
        if !filter(rule) || (!selected && !rule.reports_on_items()) {
            continue;
        }
        if !rule.implicit() && skips_ordinary_rules(field, nullable) {
            continue;
        }
        // A field that already failed, or that sits in a list or object that failed, isn't looked up in the...
        // database, so it gets one error and a list over `max_items` can't run a query per item...
        if rule.queries_database()
            && (validation.ancestor_failed || validation.errors.errors().contains_key(field.name))
        {
            continue;
        }
        let mut failures = rule.failures(field).await?;
        failures.retain(|(path, _)| validation.includes(path));
        if failures.is_empty() {
            continue;
        }
        for (path, message) in failures {
            if rule.reports_on_items() && validation.errors.is_full() {
                break;
            }
            add_error(&mut validation.errors, &path, message);
        }
        if bail || rule.stops_on_failure() {
            validation.stopped.push(field.name.to_owned());
            return Ok(false);
        }
    }
    Ok(true)
}

fn skips_ordinary_rules(field: &Field<'_>, nullable: bool) -> bool {
    if !field.is_present() {
        return true;
    }
    if nullable && field.decoded.is_null() {
        return true;
    }
    field.decoded.as_str().is_some_and(blank)
}

fn add_error(errors: &mut InvalidInput, path: &str, message: String) {
    if !errors
        .errors()
        .get(path)
        .is_some_and(|messages| messages.contains(&message))
    {
        errors.add(path, message);
    }
}

pub(super) fn blank(value: &str) -> bool {
    value.trim_matches([' ', '\t', '\n', '\r', '\0', '\u{b}']).is_empty()
}

/// Request input decoded and validated before the handler runs.
///
/// Take `Valid<T>` as the handler's last argument, because it reads the request body. It
/// dereferences to `T`, so you can read fields directly as `form.email`, or destructure
/// `Valid(form): Valid<T>` (or call [`into_inner`](Self::into_inner)) when you need the owned
/// value. When the input is invalid, a JSON or API request gets a `422` response, and a browser
/// form gets a redirect back with the errors and old input. To render the form yourself instead,
/// call [`Request::validate`] and match its error.
#[derive(Debug)]
pub struct Valid<T: ValidatesRequest>(pub T);

impl<T: ValidatesRequest> Valid<T> {
    /// Returns the validated input by value.
    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T: ValidatesRequest> std::ops::Deref for Valid<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: ValidatesRequest> std::ops::DerefMut for Valid<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

impl<S, T> FromRequest<S> for Valid<T>
where
    S: Send + Sync,
    T: DeserializeOwned + ValidatesRequest + Send,
{
    type Rejection = axum::response::Response;

    async fn from_request(request: http::Request<Body>, state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(ValidRequest::<T>::from_request(request, state).await?.input))
    }
}

/// Validated input together with the request it came from.
///
/// Like [`Valid<T>`], `ValidRequest<T>` validates `T` before the handler runs and reads the request
/// body, so take it as the handler's last argument. It dereferences to `T`, and
/// [`request`](Self::request) returns the request. Use it in a handler that needs both, such as one
/// that also reads the client's IP address.
///
/// ```no_run
/// use laravel::validation::{ValidRequest, Validate};
///
/// #[derive(serde::Deserialize, Validate)]
/// #[validate(anyone)]
/// struct Login {
///     #[validate(required, email)]
///     email: String,
/// }
///
/// async fn login(login: ValidRequest<Login>) -> String {
///     format!("{}|{}", login.email, login.request().ip())
/// }
/// ```
#[derive(Debug)]
pub struct ValidRequest<T: ValidatesRequest> {
    input: T,
    request: Request,
}

impl<T: ValidatesRequest> ValidRequest<T> {
    /// Returns the request the input came from.
    pub const fn request(&self) -> &Request {
        &self.request
    }

    /// Returns the validated input and the request, by value.
    pub fn into_parts(self) -> (T, Request) {
        (self.input, self.request)
    }
}

impl<T: ValidatesRequest> std::ops::Deref for ValidRequest<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.input
    }
}

impl<T: ValidatesRequest> std::ops::DerefMut for ValidRequest<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.input
    }
}

impl<S, T> FromRequest<S> for ValidRequest<T>
where
    S: Send + Sync,
    T: DeserializeOwned + ValidatesRequest + Send,
{
    type Rejection = axum::response::Response;

    async fn from_request(request: http::Request<Body>, state: &S) -> Result<Self, Self::Rejection> {
        use axum::response::IntoResponse;

        let request = Request::from_request(request, state)
            .await
            .map_err(IntoResponse::into_response)?;
        if request.is_precognitive() {
            let result = request.validate_precognition::<T>().await;
            return Err(match result {
                Ok(()) => crate::routing::precognition::success(),
                Err(error) => error.into_response(),
            });
        }
        let input = request
            .validate()
            .await
            .map_err(|error| crate::Error::from(error).into_response())?;
        Ok(Self { input, request })
    }
}

/// Several validated inputs from one request, for a form whose fields several types check,
/// each the fields it declares. Take it as the handler's last argument, as `ValidAll<(A, B)>`.
///
/// It checks every input before answering, so the user sees all of a submission's errors at
/// once, where a handler validating each in turn stops at the first input that fails. On a
/// live validation request (see [`Request::precognition_errors`]) it answers with every input's
/// errors, where [`Valid`] answers with the first input's.
///
/// ```no_run
/// use laravel::validation::Validate;
/// use laravel_http::validation::ValidAll;
///
/// #[derive(serde::Deserialize, Validate)]
/// #[validate(anyone)]
/// struct Account {
///     #[validate(required)]
///     name: String,
/// }
///
/// #[derive(serde::Deserialize, Validate)]
/// #[validate(anyone)]
/// struct Billing {
///     #[validate(required)]
///     plan: String,
/// }
///
/// async fn store(ValidAll((account, billing), _request): ValidAll<(Account, Billing)>) -> String {
///     format!("{} on {}", account.name, billing.plan)
/// }
/// ```
#[derive(Debug)]
pub struct ValidAll<T>(pub T, pub Request);

/// Adds `more`'s messages to `errors`, keeping their order.
fn merge_errors(errors: &mut InvalidInput, more: &InvalidInput) {
    for (field, messages) in more.errors() {
        for message in messages {
            errors.add(field.clone(), message.clone());
        }
    }
}

macro_rules! valid_all {
    ($($input:ident: $Input:ident),+) => {
        impl<S, $($Input),+> FromRequest<S> for ValidAll<($($Input,)+)>
        where
            S: Send + Sync,
            $($Input: DeserializeOwned + ValidatesRequest + Send,)+
        {
            type Rejection = axum::response::Response;

            async fn from_request(request: http::Request<Body>, state: &S) -> Result<Self, Self::Rejection> {
                use axum::response::IntoResponse;

                let request = Request::from_request(request, state)
                    .await
                    .map_err(IntoResponse::into_response)?;
                let mut errors = InvalidInput::new();
                if request.is_precognitive() {
                    $(
                        let found = request
                            .precognition_errors::<$Input>()
                            .await
                            .map_err(IntoResponse::into_response)?;
                        merge_errors(&mut errors, &found);
                    )+
                    return Err(if errors.is_empty() {
                        crate::routing::precognition::success()
                    } else {
                        crate::Error::from(ValidationError::Invalid(errors)).into_response()
                    });
                }
                $(
                    let $input = match request.validate::<$Input>().await {
                        Ok(input) => Some(input),
                        Err(ValidationError::Invalid(found)) => {
                            merge_errors(&mut errors, &found);
                            None
                        }
                        Err(error) => return Err(crate::Error::from(error).into_response()),
                    };
                )+
                match ($($input,)+) {
                    ($(Some($input),)+) if errors.is_empty() => Ok(Self(($($input,)+), request)),
                    _ => Err(crate::Error::from(ValidationError::Invalid(errors)).into_response()),
                }
            }
        }
    };
}

valid_all!(a: A, b: B);
valid_all!(a: A, b: B, c: C);
valid_all!(a: A, b: B, c: C, d: D);
valid_all!(a: A, b: B, c: C, d: D, e: E);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_only_matches_comma_and_segment_wildcards_without_regex() {
        let only = ValidateOnly::new("email,items.*.name,a*b,*.end,tags.**");
        assert!(only.matches("email"));
        assert!(!only.matches("email.extra"));
        assert!(only.matches("items.0.name"));
        assert!(only.matches("items.foo.name"));
        assert!(!only.matches("items..name"));
        assert!(!only.matches("items.0.1.name"));
        assert!(only.matches("axb"));
        assert!(only.matches("aééb"));
        assert!(!only.matches("ab"));
        assert!(only.matches("first.end"));
        assert!(!only.matches(".end"));
        assert!(only.matches("tags.ab"));
        assert!(!only.matches("tags.a"));

        let huge = (0..4_000).map(|i| format!("*.f{i}.*")).collect::<Vec<_>>().join(",");
        let only = ValidateOnly::new(&huge);
        assert!(only.matches("a.f3999.b"));
        assert!(!only.matches("a.f4000.b"));
    }

    #[tokio::test]
    async fn valid_large_list_with_item_labels_stores_no_presentations() {
        let mut items = Vec::with_capacity(5_000);
        for _ in 0..5_000 {
            items.push(InputValue::from("ok"));
        }
        let mut input = InputObject::new();
        input.insert("items".into(), InputValue::array(items));

        let rules = Rules::new()
            .each_value("items", [Rule::string()])
            .item_label("items", "item");
        let empty_failures = HashMap::new();
        let validation = rules
            .validate_decoded(
                &Decoded::Missing,
                &input,
                &empty_failures,
                None,
                ValidationMode::Request,
                None,
            )
            .await
            .unwrap();
        assert!(validation.errors.is_empty());
        assert!(validation.presentations.is_empty());
        assert!(validation.submitted_paths.is_empty());
    }
}
