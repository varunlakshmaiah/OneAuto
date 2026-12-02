# Releasing

1. Bump `version` in the root `Cargo.toml` (`[workspace.package]`), update `Cargo.lock` (`cargo update -w`, or the
   workspace crates' `version` lines), and add a `CHANGELOG.md` entry.
2. Run `tools/ci.sh` and `tools/ci-shell.sh`; both must pass.
3. Build both images from a clean commit (`docs/dev/build-and-flash.md`):
   `tools/br.sh build`, `tools/br.sh build dev`, then `tools/br.sh release && tools/br.sh release dev`. `release`
   writes `dist/`: the `.img.xz`, its `.sha256` and the `.legal-info.tar` (the GPL corresponding source:
   Buildroot's licences and sources, `git archive HEAD` and the vendored crates).
4. Make the update bundles with `tools/release-ota.sh` (signing happens on the maintainer's machine; signing keys never
   go to a build server). Do not run the `gh release create` command it prints; step 6 does that.
5. Tag the release commit `vVERSION` and push the tag.
6. Run `tools/publish-release.sh VERSION dist dist/ota`. It refuses unless the tag exists and every file is present with
   matching checksums, then creates the full release (units read "latest", which skips drafts and pre-releases) with both
   `.img.xz` and `.sha256`, both `.legal-info.tar`, both `.oaupd` and both `.idx`, and checks the asset list afterwards.
   The release notes are the CHANGELOG entry plus a footer whose source paragraph says the GPL corresponding source
   archives (`.legal-info.tar`) are attached.

The default update address is `buildroot/board/oneauto/update-url`
(`https://github.com/varunlakshmaiah/OneAuto/releases/latest/download/oneauto-{kind}.idx`). It must agree with
`ONEAUTO_RELEASE_REPO` in `tools/release-ota.sh` and with `buildroot/board/oneauto/test-rootfs.sh`.

## Secret checks before publishing

Print file names and commit IDs only, never contents.

Run from a clone with all branches fetched. `--all` covers every branch and tag, not unreachable objects or other clones.

- [ ] **Key-like files, by name**, with the commit that added each:

```sh
git log --all --name-only --format='C %h' | awk '/^C /{c=$2;next}
  tolower($0) ~ /(\.(key|pem|seed|p12|pfx|jks|der)$|\.key\.txt$|(^|\/)id_(rsa|dsa|ecdsa|ed25519)|(^|\/)wifi\.txt$|(^|\/)secrets\/|(^|\/)ota-[^\/]*$|authorized_keys$|\.env$)/ {print c, $0}' | sort -u
```

- [ ] **Private-key headers, by content** (prints a commit and the files that changed it, not the lines):

```sh
git log --all -G'BEGIN [A-Z ]*PRIVATE KEY' --format='commit %h' --name-only
```

- [ ] **A signing seed is 64 hex digits** (32 bytes) in a text file; look for any such file:

```sh
git log --all -G'^[0-9a-f]{64}$' --format='commit %h' --name-only | grep -v '^$'
```

- [ ] Nothing tracked now: `git ls-files | grep -iE 'secrets/|wifi\.txt|\.seed$|\.pem$|\.key$'` prints nothing, and
  `git status --ignored` shows `secrets/`, `dist/`, `captures/` only as ignored.
