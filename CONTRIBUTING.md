# Contributing to OneAuto

Thank you for your interest. Bug reports, hardware test results and pull requests are welcome.

## Setup

You need git and Docker (Docker Desktop on macOS). All builds and tests run in containers, so no Rust, GStreamer or
cross toolchain is needed on the host.

```sh
git clone https://github.com/varunlakshmaiah/OneAuto.git
cd OneAuto
tools/ci.sh                # Rust tests and clippy in the Debian Trixie container
tools/ci.sh -p aa-session  # one crate (any cargo test arguments)
tools/ci-shell.sh          # shell test suites and shellcheck
```

Images are built with `tools/br.sh` (see `docs/dev/build-and-flash.md`). On a Raspberry Pi with the dev image,
`tools/dev-push.sh` installs a new build on the running unit.

## Making a change

- Open an issue first for anything larger than a small fix, so the approach can be agreed.
- Keep changes focused; one topic per pull request.
- Add or update tests with every behaviour change. `tools/ci.sh` and `tools/ci-shell.sh` must pass.
- Follow the style of the surrounding code: Rust 2024 edition, no new `unsafe` without a `// SAFETY:` comment, no new
  clippy warnings, shell scripts that pass shellcheck. Comments explain why, not what.
- Update the documentation in `docs/` and `CHANGELOG.md` when behaviour visible to users changes.
- Never commit keys, certificates, Wi-Fi credentials or other secrets; `secrets/` is git-ignored for that reason.
- Hardware findings are valuable: say which board, display, phone and image (car or dev) you used.

## Developer Certificate of Origin

Contributions are accepted under the project's licence, GPL-3.0-or-later. Every commit must be signed off to certify
the [Developer Certificate of Origin](https://developercertificate.org/):

```sh
git commit -s -m "your message"
```

This adds a `Signed-off-by: Your Name <you@example.com>` line, which states that you wrote the change or have the
right to submit it under the project's licence.

## Conduct

Everyone taking part is expected to follow the [Code of Conduct](CODE_OF_CONDUCT.md).
