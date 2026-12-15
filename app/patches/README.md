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

## laravel-rust-http 0.3.0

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
