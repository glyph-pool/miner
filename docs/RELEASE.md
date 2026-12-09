# Releases and updates

The miner version is `0.1.0` for the first distributable build. `package.json` is the
single source of truth: `glyph-miner --version` and `glyph-miner update --version` print it.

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

## Manifest

The release workflow publishes `manifest.json` on each versioned release. A manifest is
either one release object or an object with a `releases` array (the client accepts both so
a hosted R2 index can replace GitHub Releases without changing the contract):

```json
{
  "version": "0.1.0",
  "channel": "stable",
  "publishedAt": "2026-12-09T00:00:00Z",
  "assets": {
    "linux-x64": { "url": "https://…/glyph-miner-linux-x64", "sha256": "…" },
    "linux-arm64": { "url": "https://…/glyph-miner-linux-arm64", "sha256": "…" },
    "darwin-arm64": { "url": "https://…/glyph-miner-darwin-arm64", "sha256": "…" }
  }
}
```

Channel selection rules:

- `stable` requires a non-prerelease version.
- `beta` requires a prerelease version whose first identifier is not `nightly`.
- `nightly` requires a prerelease version whose first identifier starts with `nightly`.
- The release's `channel` field must also match the requested channel.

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

`install.sh` detects Linux x64/arm64 and macOS arm64, downloads the binary and
`SHA256SUMS`, verifies SHA-256, and atomically installs `${PREFIX:-$HOME/.local/bin}/glyph-miner`
with mode `0755`. It never invokes `sudo`; if the prefix is not writable it stops with a
message. Re-running is idempotent and does not touch `config.toml` or the stored Rig ID.

```sh
sh install.sh
sh install.sh --channel beta
sh install.sh --version 0.1.0          # pinned install
sh install.sh --prefix /opt/glyph/bin
sh install.sh --dry-run
```

`--dry-run` resolves the platform, channel, source URLs, and destination without network
access or writes. The release base can be overridden with
`GLYPH_MINER_RELEASES_BASE_URL`.

## Updating

```sh
glyph-miner update --check
glyph-miner update
glyph-miner update --channel beta
glyph-miner update --allow-downgrade
```

The update path:

1. Fetch and validate the channel manifest.
2. Select the highest matching semver release and the platform asset.
3. Refuse a downgrade unless `--allow-downgrade` is set.
4. Download the asset to a temporary file in the install directory.
5. Verify SHA-256 before touching the installed binary.
6. Preserve the existing mode, then `rename` over the installed path atomically.
7. Print the previous and new versions and the installed path.

A manifest, download, or checksum failure leaves the installed binary untouched. No
signature scheme exists yet; SHA-256 is the current integrity check.

The install path is `process.execPath` for a compiled binary or
`GLYPH_MINER_INSTALL_PATH` when set. Running from source cannot self-replace Bun; use the
installer for that case.

## Startup notification

`auto_update = "notify"` (default) performs one startup check. It only notifies: the
Settings page shows the state and the shell shows one update banner. It never downloads or
installs without `glyph-miner update`. `auto_update = "off"` disables the startup check;
the manual check in Settings (`u`) still works.

## Release workflow

`.github/workflows/release.yml` runs on `v*` tags and refuses tags that are not semver,
not reachable from `main`, or whose base version does not match `package.json`.

1. Build native binaries on `ubuntu-latest` (linux x64), `ubuntu-24.04-arm` (linux arm64),
   and `macos-14` (darwin arm64).
2. Verify each binary runs `--version`.
3. Generate `SHA256SUMS` and `manifest.json`.
4. Publish the versioned GitHub release with all assets. Prereleases are marked
   prerelease; only stable releases become latest.
5. For beta and nightly, update the rolling `beta`/`nightly` release with the current
   binaries, `SHA256SUMS`, and manifest so channel installs resolve to the newest verified
   build.

## Rollback

Pinned reinstall is the supported rollback:

```sh
sh install.sh --version 0.1.0
```

To stay on a pinned version, do not run `glyph-miner update` and set
`auto_update = "off"` if the startup check should be silent. `glyph-miner update
--allow-downgrade` can reinstall an older manifest release, but the installer is the
explicit, version-pinned path.
