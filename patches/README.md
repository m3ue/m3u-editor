# Framework patches

Fixes to Laravel for Rust crates that the released versions don't have yet. `Cargo.toml`'s
`[patch.crates-io]` builds each folder here in place of the published crate. Each is the
published crate's source, unchanged apart from the changes below, so it can be diffed
against the registry copy and turned into an upstream PR.

Cargo only applies a patch whose version matches the dependency, so upgrading the framework
fails to build until the patch is redone: copy the new version's source over the folder
(`~/.cargo/registry/src/index.crates.io-*/laravel-rust-http-<version>`, without its
`.cargo-ok`, `.cargo_vcs_info.json` and `Cargo.lock`), re-apply the changes below, or drop the
patch once the framework has them.

## laravel-rust-http 0.5.0

### The local disk follows symlinked folders

The local disk opens its root with cap-std, which refuses any path that leaves the root,
including through a symlink, and the disk has no setting to allow it. The container links
`storage/app/private/epg`, `playlist`, `epg-cache`, `cached-logos`, `playlist-epg-files`,
`m3u-editor-backups` and `plugin-data` to the config volume (`start-container`), so every disk
call under them failed with "a path led outside of the filesystem". Laravel's local disk
follows them.

`src/storage/local.rs`: `Local::locate()` walks a path and, at a component that's a symlinked
directory, continues from a directory opened at the link's real target, which every operation
now uses. A path with `..` or an absolute path is left to the root's sandbox as before, a
symlinked file still can't leave its directory, and `delete` and `delete_directory`
(`locate_entry()`) remove a link itself rather than what it points to, as
`std::fs::remove_dir_all` does. `list()` keeps the paths it returns relative to the disk while
reading through the link. Tested by the app's `tests/storage_links.rs`.

### Relative signed URLs

The framework signs and checks only absolute URLs (scheme, host, path and query), so a URL
signed for one host fails on another. Laravel's `absolute: false` signs only the path and
query, which the editor's DVR, image and media server proxy URLs need, since players reach them
through whatever host or port they were given.

- `src/routing/signed.rs`: `signed_relative_route()`, `temporary_signed_relative_route()` and
  `sign_relative()` (a path that isn't a route), which sign with an empty origin. A relative
  payload keeps its leading `/`, as Laravel's `'/'.$request->path()` does.
- `src/routing/request.rs`: `Request::has_valid_relative_signature()` and
  `validate_relative_signature()` (Laravel's `hasValidRelativeSignature()` and
  `hasValidRelativeSignatureWhileIgnoring()`).
- `src/routing/middleware.rs`: `ValidateSignature::relative()` and
  `ValidateSignatureIgnoring::relative()` (Laravel's `ValidateSignature::relative()`).
- `src/url.rs` exports the new functions.

The umbrella `laravel-rust` crate names the `url` items it re-exports, so the app reaches the
new functions through a direct dependency on this crate, renamed `laravel_http` in
`Cargo.toml` (its library is also named `laravel`). The `Request` and middleware methods come
through `laravel` as they are.

### Reading declared rules, and validating several inputs

A form that shows which fields are required had to say so a second time, beside the input
type's `#[validate(...)]` rules, because the declared rules couldn't be read. And a handler
whose form several input types check (the Sources form: its fields, its Output tab's and the
playlist tabs') could validate them only one at a time, so a submission showed one type's
errors, and a live validation request (Precognition) answered with the first `Valid<T>`'s.

- `src/validation/rules.rs`: `Rule::name()` (`required`, `required_if`, `max_length`: the
  attribute's and constructor's name) and `Rule::parameters()` (the rule's arguments as JSON:
  the other fields for `required_without`, the field and its values for `required_if`).
- `src/validation/mod.rs`: `Rules::declared()`, every declared field's own rules by path (a
  nested struct's fields as `address.city`, a list's items as `lines.*`), which the editor's
  `Form::rules_from` reads. `ValidAll<(A, B, ...)>` (two to five inputs), an extractor that
  validates each input from one request and fails with all their errors, and answers a live
  validation request with all their errors too. `Rules::checked_when_missing(name)` undoes a
  `Sometimes` field's `sometimes`, so a presence rule a rules hook gives it (the Sources' and
  EPGs' `url`, required without a file) runs when the request leaves the field out.
- `src/validation/request.rs`: `Request::precognition_errors::<T>()`, a live validation
  request's check of one input, returning its errors rather than answering, which `ValidAll`
  uses for each input.

`ValidAll` isn't among the names the umbrella crate re-exports, so the app takes it from
`laravel_http::validation`, as it does the relative signed URLs.

### Validation messages in the user's language

The framework renders a declared rule's message and the field's label in English, so a form's
errors stayed English for a user who picked another language, while the editor's own messages
(`lang::trans`) followed it.

- `src/validation/messages.rs`: `messages::translate_with(fn(&str) -> String)`, set once at boot
  (`app::configure` passes `support::lang::get`). A rule's message template and the field's
  label are looked up through it before the `:attribute` and other replacements, so they are
  `lang/*.json` keys like the rest of the editor's text. It stands in for the framework's own
  `lang::translate` there, which reads `APP_BASE_PATH`'s `lang` (the worker's directory in the
  container, not the editor's) in the request's framework locale, which the editor doesn't set.
  Without a translator they render as the framework does.

`translate_with` is reached through `laravel_http::validation::messages`, as `ValidAll` is.
