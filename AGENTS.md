# M3U Editor

The app is in `app/` (Laravel for Rust, with an Inertia, React and shadcn/ui frontend). Read `app/AGENTS.md` for its layout, commands and conventions, and `docs/local-development.md` to run and test it.

This folder holds what the app reads besides its own code (`.env`, `lang/*.json`, `public/`, `storage/`), the container (`Dockerfile`, `start-container`, `docker/`), the compose files, `tools/` and `docs/`. `config/dev.php` only keeps the version for installs from before the Rust app; the app's own is `app/config/editor.json`.

- PRs target `dev`.
- No em or en dashes anywhere. Use American English, and call the product "M3U Editor".
- New user-facing strings go in every `lang/*.json`; then run `m3ue-worker lang:merge-conflicts` (from `app/`, `target/fastdev/m3ue-worker lang:merge-conflicts`).
