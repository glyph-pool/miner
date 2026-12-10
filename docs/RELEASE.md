# Releases and updates

Status: installer, updater and the tag-driven release workflow are implemented; no release tag or
GitHub release exists yet. The version below is the first intended distributable build.

The miner version is `0.1.0`. `package.json` is the single source of truth:
`glyph-miner --version` and `glyph-miner update --version` print it.
`package.json.scorer` pins the matching scorer release (`version`, `abi`, `repository`).

## Channels

| Channel | Tag shape | Source | Default |
| --- | --- | --- | --- |
| `stable` | `v0.1.0` | latest non-prerelease GitHub release | yes |
| `beta` | `v0.1.0-beta.1` | rolling `beta` release manifest | no |
| `nightly` | `v0.1.0-nightly.20261209` | rolling `nightly` release manifest | no |

The channel is TUI configuration (`channel = "stable"`), a CLI flag
(`--channel beta`), or environment (`GLYPH_MINER_CHANNEL`). `glyph-miner update
--channel beta` selects that release for the invocation; set `channel` in `config.toml`
(or the environment) to make it the persistent channel. Changing channels does not change
the stored Rig ID.

## Release artifact names

Each miner release publishes the Bun binary and the matching platform-local scorer
library:

| Platform | Miner binary | Scorer library (release) | Installed library name |
| --- | --- | --- | --- |
| `linux-x64` | `glyph-miner-linux-x64` | `libglyph_scorer-linux-x64.so` | `libglyph_scorer.so` |
| `linux-arm64` | `glyph-miner-linux-arm64` | `libglyph_scorer-linux-arm64.so` | `libglyph_scorer.so` |
| `darwin-arm64` | `glyph-miner-darwin-arm64` | `libglyph_scorer-darwin-arm64.dylib` | `libglyph_scorer.dylib` |

`darwin-x64` has a scorer-release library (`libglyph_scorer-darwin-x64.dylib`) but no miner
build; the installer rejects it explicitly. The `linux-arm64` and `darwin-arm64` libraries
are scalar-only (no NEON kernel); the x86 libraries use AVX-512/AVX2/scalar dispatch.

The release also contains `SHA256SUMS` (checksums for every published asset),
an SPDX SBOM per platform (`glyph-miner-<target>.spdx.json`), build-provenance
attestations, and `manifest.json`. The scorer source release is a separate
repository tag `scorer-v<version>`; the miner workflow downloads and
checksum-verifies the pinned asset before bundling it.

## Manifest

The release workflow publishes `manifest.json` on each versioned release. A manifest is
either one release object or an object with a `releases` array (the client accepts both so
a hosted R2 index can replace GitHub Releases without changing the contract):

```json
{
  "version": "0.1.0",
  "channel": "stable",
  "publishedAt": "2026-12-09T00:00:00Z",
  "scorerVersion": "0.1.0",
  "scorerAbi": 2,
  "assets": {
    "linux-x64": {
      "url": "https://…/glyph-miner-linux-x64",
      "sha256": "…",
      "size": 12345,
      "scorer": {
        "url": "https://…/libglyph_scorer-linux-x64.so",
        "sha256": "…",
        "size": 456789,
        "version": "0.1.0",
        "abi": 2,
        "file": "libglyph_scorer.so"
      }
    },
    "linux-arm64": { "url": "…", "sha256": "…", "scorer": { "…": "…" } },
    "darwin-arm64": { "url": "…", "sha256": "…", "scorer": { "…": "…" } }
  }
}
```

Channel selection rules:

- `stable` requires a non-prerelease version.
- `beta` requires a prerelease version whose first identifier is not `nightly`.
- `nightly` requires a prerelease version whose first identifier starts with `nightly`.
- The release's `channel` field must also match the requested channel.

The miner refuses to install a release whose per-platform `scorer` block is missing, whose
`scorer.abi` is not `2`, or whose scorer library checksum does not verify. Both the binary
and library SHA-256 values are checked.

The manifest URL is `GLYPH_MINER_MANIFEST_URL` when set. Otherwise the client resolves:

```text
stable   https://github.com/glyph-pool/miner/releases/latest/download/manifest.json
beta     https://github.com/glyph-pool/miner/releases/download/beta/manifest.json
nightly  https://github.com/glyph-pool/miner/releases/download/nightly/manifest.json
```

`GLYPH_MINER_RELEASES_BASE_URL` overrides the GitHub base for staging and tests. Asset URLs
must be HTTPS (HTTP is accepted only for loopback), and SHA-256 values must be 64 hex
characters.

## Installer

`install.sh` detects Linux x64/arm64 and macOS arm64, downloads the binary, the matching
scorer library, and `SHA256SUMS`, verifies both SHA-256 values, and installs:

```text
${PREFIX:-$HOME/.local/bin}/glyph-miner
${PREFIX:-$HOME/.local/bin}/libglyph_scorer.so       # Linux
${PREFIX:-$HOME/.local/bin}/libglyph_scorer.dylib    # macOS
```

The binary is mode `0755`; the library is `0755`, and an update preserves each file's
existing mode. Both are staged in the prefix and renamed into place; the previous pair is
kept as `<file>.rollback`. It never invokes `sudo`; if the prefix is not writable it stops
with a message. Re-running is idempotent and does not touch `config.toml` or the stored Rig
ID. A pinned install additionally runs the installed binary's `--version` and refuses a
mismatch, restoring the previous pair (or removing the first-install pair) before exiting
non-zero. A trailing slash on `GLYPH_MINER_RELEASES_BASE_URL` is normalized.

```sh
sh install.sh
sh install.sh --channel beta
sh install.sh --version 0.1.0          # pinned install
sh install.sh --prefix /opt/glyph/bin
sh install.sh --dry-run
sh install.sh --rollback               # restore the previous binary/library pair
sh install.sh --no-sudo                # accepted; installing without sudo is the default
```

`--dry-run` resolves the platform, channel, source URLs, destination files, rollback
paths, and cache path without network access or writes. The release base can be overridden
with `GLYPH_MINER_RELEASES_BASE_URL`.

## Runtime library resolution

The running miner tries, in order:

1. `GLYPH_SCORER_LIB`
2. the explicit `scorer_path` / `--scorer` / `GLYPH_SCORER_PATH` value
3. `libglyph_scorer.{so,dylib}` beside the compiled binary
4. `$XDG_CACHE_HOME/glyph-pool/scorer/libglyph_scorer.{so,dylib}` (or `~/.cache/…`)

The first library that exports ABI 2 and a known CPU backend is used. The UI reports the
resolved version, ABI, backend, and path. A missing library is an explicit
`scorer.unavailable`, never a fabricated score. See [`SCORER.md`](SCORER.md).

## Updating

```sh
glyph-miner update --check
glyph-miner update
glyph-miner update --channel beta
glyph-miner update --allow-downgrade
glyph-miner update --rollback
```

The update path:

1. Fetch and validate the channel manifest.
2. Select the highest matching semver release and the platform asset.
3. Refuse a downgrade unless `--allow-downgrade` is set.
4. Download the binary and scorer library to temporary files in the install directory.
5. Verify both SHA-256 values and the scorer ABI before touching the installed files.
6. Preserve each existing mode, back up the current pair to `<file>.rollback`, then
   `rename` both staged files over the installed paths atomically per file.
7. Print the previous and new versions, both installed paths, and both modes.

A manifest, download, checksum, or ABI failure leaves the installed pair untouched. A
failure between the two renames restores the previous binary. `--rollback` restores the
`.rollback` pair; it requires both rollback files so a mismatched binary/library is never
installed.

No signature scheme exists yet; SHA-256 is the current integrity check.

The install path is `process.execPath` for a compiled binary or
`GLYPH_MINER_INSTALL_PATH` when set. Running from source cannot self-replace Bun; use the
installer for that case.

## Cache path

The loader's writable fallback is:

```text
$XDG_CACHE_HOME/glyph-pool/scorer/libglyph_scorer.so       # Linux
$XDG_CACHE_HOME/glyph-pool/scorer/libglyph_scorer.dylib    # macOS
```

`XDG_CACHE_HOME` is honored only when absolute; otherwise `$HOME/.cache` is used. The
installer prints the effective path in `--dry-run` and after install. A future embedded
Bun extraction will write to this path after checksum verification.

## Startup notification

`auto_update = "notify"` (default) performs one startup check. It only notifies: the
Settings page shows the state and the shell shows one update banner. It never downloads or
installs without `glyph-miner update`. `auto_update = "off"` disables the startup check;
the manual check in Settings (`u`) still works.

## Release workflow

`.github/workflows/release.yml` runs on `v*` tags and refuses tags that are not semver,
not reachable from `main`, or whose base version does not match `package.json`.

1. Build native binaries on `ubuntu-latest` (linux x64), `ubuntu-24.04-arm` (linux arm64),
   and `macos-15` (darwin arm64; the scorer library targets macOS 13+, so the
   newer runner build remains loadable on older supported systems).
2. Verify each binary reports the tag version via `--version`.
3. Download the pinned `scorer-v<version>` release, verify the scorer manifest version/ABI,
   and verify the selected library SHA-256 against that manifest. The workflow uses
   `secrets.SCORER_RELEASE_TOKEN` when set (required if the scorer repository is private)
   and otherwise `github.token` for the public scorer repository.
4. Bundle the binary plus the platform-local library, generate `SHA256SUMS` and
   `manifest.json`, and publish the versioned GitHub release.
5. Prereleases are marked prerelease; only stable releases become latest.
6. For beta and nightly, update the rolling `beta`/`nightly` release with the current
   binaries, libraries, `SHA256SUMS`, and manifest so channel installs resolve to the
   newest verified build.

Actions artifacts do not preserve the executable bit, so the release job treats the
downloaded bundle as data: it checks each file is non-empty, copies it, then `chmod 0755`.
Before publishing it re-checks `SHA256SUMS`, rejects a manifest whose three platform
assets, channel, ABI, checksums, sizes, or HTTPS URLs are inconsistent, and uses the pinned
scorer ABI in the release notes.

## Verification

```sh
sh -n install.sh
sh install.sh --dry-run
bun run typecheck
bunx vitest run test/update.test.ts test/install.test.ts
```

The installer tests run against temporary prefixes with fake `curl`/`wget`/`uname`
commands. Dry-run cases assert no network call and no write; installation cases cover
checksum refusal, mode preservation, pinned-version mismatch removal, and rollback,
including an incomplete rollback pair.

## Rollback

Quick rollback of the last update:

```sh
glyph-miner update --rollback
# or, without the installed binary:
sh install.sh --rollback
```

Pinned reinstall is the durable rollback:

```sh
sh install.sh --version 0.1.0
```

To stay on a pinned version, do not run `glyph-miner update` and set
`auto_update = "off"` if the startup check should be silent. `glyph-miner update
--allow-downgrade` can reinstall an older manifest release, but the installer is the
explicit, version-pinned path.

## Licensing

The miner repository is Apache-2.0. The scorer release contains vendored `qubic/core`
scoring kernels under the **Anti-Military License**, which is source-available, not
Apache-2.0, and not OSI-approved. Scorer releases ship `QUBIC-CORE-LICENSE.md` and
`THIRD_PARTY.md`; the miner binary bundles only the compiled library and does not relicense
it. GPU support is future work: the current scorer advertises CPU only and a GPU request
fails explicitly.
