# Contributing to ibackup

Thanks for helping. This project handles people's personal data, so a few rules matter
more than usual.

## Ground rules

1. **No network access.** ibackup must never open an internet connection: no telemetry, update checks or
   crash reporting. A pull request that adds a network dependency will not be merged.
2. **Never log or store secrets.** Backup passwords go straight to the phone and must not be
   written to disk, logs or error messages.
3. **Don't lose data.** Write to a temporary file, verify it, then rename it into place. Never
   delete or overwrite a user's existing backup or photos without asking.
4. **Keep dependencies few.** Each new crate is more code people have to trust. Explain why
   it's needed in the PR.
5. **Don't add anything personal.** Don't commit real backups, photos, UDIDs, device names or
   pairing records, including in tests or screenshots.

## Layout

- `crates/core`: all phone logic. It never prints, and reports progress through callbacks.
- `crates/cli`, `crates/gui`: thin front ends over `core`.

New features go in `core` first, then get wired into both front ends.

## Before opening a PR

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

If your change touches the phone protocol, say which iPhone model and iOS version you tested
it on, and on which OS.

## License of contributions

Unless you explicitly state otherwise, any contribution intentionally submitted for
inclusion in this project by you, as defined in the Apache-2.0 license, shall be dual
licensed under MIT or Apache-2.0, without any additional terms or conditions.
