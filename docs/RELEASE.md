# Releases and updates

The miner is a Rust workspace at version `0.2.10`. `Cargo.toml` is the single source of truth:
`glyph-miner --version` prints the `glyph-miner` crate version, and the release workflow
refuses a tag whose base version disagrees with it. The scorer pin lives in
`[workspace.metadata.scorer]`:

```toml
[workspace.metadata.scorer]
version = "0.1.4"
abi = 2
repository = "glyph-pool/scorer"
```

The `v0.2.10` tag and GitHub release are published as the latest stable release, with
`scorerVersion` `0.1.4` and `scorerAbi` `2`. The workflow below describes that build and
subsequent tags.

## Platforms

The release ships two targets and no others:

| Target | Runner | Rust target | Binary | Scorer library asset |
| --- | --- | --- | --- | --- |
| `linux-x64` | `ubuntu-latest` | `x86_64-unknown-linux-gnu` | `glyph-miner-linux-x64` | `libglyph_scorer-linux-x64.so` |
| `windows-x64` | `windows-latest` | `x86_64-pc-windows-msvc` | `glyph-miner-windows-x64.exe` | `libglyph_scorer-windows-x64.dll` |

Both binaries link OpenTUI statically. The build fetches the pinned native archive with
`scripts/fetch-opentui.sh --platform <target>` (OpenTUI `0.9.17`), and the workflow rejects
a Linux binary whose `ldd` output mentions `libopentui`. Windows is built natively with the
MSVC target; `.cargo/config.toml` sets `+crt-static`, and the workflow checks the output
starts with the `MZ` PE magic.

## Channels

| Channel | Tag shape | Install source | Default |
| --- | --- | --- | --- |
| `stable` | `v0.2.10` | `/releases/latest/download/` | yes |
| `beta` | `v0.2.10-beta.1` | rolling `beta` release | no |
| `nightly` | `v0.2.10-nightly.20261210` | rolling `nightly` release | no |

The workflow derives the channel from the tag: a version containing `-nightly` is
`nightly`, any other prerelease is `beta`, everything else is `stable`. The channel is
configuration (`channel = "stable"` in `config.toml`), a flag (`--channel beta`), or
`GLYPH_MINER_CHANNEL`. `glyph-miner update --channel beta` selects that channel for the
invocation only; set it in configuration to make it persistent. Switching channels never
changes the stored Rig ID.

## Published assets

The current workflow publishes exactly these files:

```text
glyph-miner-linux-x64
libglyph_scorer-linux-x64.so
glyph-miner-windows-x64.exe
libglyph_scorer-windows-x64.dll
SHA256SUMS
manifest.json
```

`SHA256SUMS` covers all four binaries. Each platform receives the miner binary and the
platform-local scorer library; the installed library is renamed to
`libglyph_scorer.so` or `libglyph_scorer.dll` beside the executable. The scorer library is
built and released from the separate `glyph-pool/scorer` repository at tag
`scorer-v0.1.4`; its manifest pins the platform asset name and SHA-256, and the miner
workflow re-hashes the downloaded file before bundling it.

## Manifest

Each versioned release carries `manifest.json`. The client accepts either one release
object or `{ "releases": [ ... ] }`, so a hosted index can replace GitHub Releases without
changing the contract. A workflow-generated manifest is:

```json
{
  "version": "0.2.10",
  "channel": "stable",
  "publishedAt": "2026-12-10T13:57:07Z",
  "scorerVersion": "0.1.4",
  "scorerAbi": 2,
  "assets": {
    "linux-x64": {
      "url": "https://github.com/glyph-pool/miner/releases/download/v0.2.10/glyph-miner-linux-x64",
      "sha256": "<64 hex>",
      "size": 12345678,
      "scorer": {
        "url": "https://github.com/glyph-pool/miner/releases/download/v0.2.10/libglyph_scorer-linux-x64.so",
        "sha256": "<64 hex>",
        "size": 456789,
        "version": "0.1.4",
        "abi": 2,
        "file": "libglyph_scorer.so"
      }
    },
    "windows-x64": {
      "url": "https://github.com/glyph-pool/miner/releases/download/v0.2.10/glyph-miner-windows-x64.exe",
      "sha256": "<64 hex>",
      "size": 12345678,
      "scorer": {
        "url": "https://github.com/glyph-pool/miner/releases/download/v0.2.10/libglyph_scorer-windows-x64.dll",
        "sha256": "<64 hex>",
        "size": 456789,
        "version": "0.1.4",
        "abi": 2,
        "file": "libglyph_scorer.dll"
      }
    }
  }
}
```

The parser rejects unknown keys at every level, a `size` that is present but zero, a digest
that is not 64 hex characters, and any URL that is not HTTPS (plain HTTP is accepted only
for a loopback host). URLs with embedded credentials are rejected. `size` is optional to
the parser; the release workflow always publishes a positive size and re-validates it.

Channel selection rules:

- `stable` requires a non-prerelease version.
- `beta` requires a prerelease whose first identifier does not start with `nightly`.
- `nightly` requires a prerelease whose first identifier starts with `nightly`.
- The release's `channel` field must match the requested channel.

Among matching releases the client selects the highest semantic version.

The manifest URL is `GLYPH_MINER_MANIFEST_URL` when set. Otherwise the client resolves
against `GLYPH_MINER_RELEASES_BASE_URL` (default
`https://github.com/glyph-pool/miner/releases`):

```text
stable   <base>/latest/download/manifest.json
beta     <base>/download/beta/manifest.json
nightly  <base>/download/nightly/manifest.json
```

## Release workflow

`.github/workflows/release.yml` runs on `v*` tags.

1. **Verify.** The tag must match `v<semver>` (an optional prerelease suffix is allowed),
   must be reachable from `origin/main`, and its base version must equal the `glyph-miner`
   crate version. `[workspace.metadata.scorer]` must pin both `version` and `abi`.
2. **Build.** A matrix builds `linux-x64` and `windows-x64` natively with
   `dtolnay/rust-toolchain@stable`, fetches the pinned OpenTUI archive, and runs
   `cargo build --release --locked --package glyph-miner --target <rust-target>`.
3. **Verify output.** The binary must be non-empty, Windows output must start with `4d5a`,
   Linux output must not dynamically link `libopentui`, and `--version` must print exactly
   `glyph-miner <tag version without v>`. Each bundle is uploaded as
   `miner-bundle-<target>`.
4. **Bundle the scorer.** The release job downloads `manifest.json` from the
   `scorer-v<version>` release, requires matching `version` and `abiVersion`, requires a
   `platforms[<target>]` entry, downloads that library, and compares its SHA-256 with the
   manifest. It renames the files to the published asset names and marks them `0755`.
   `secrets.SCORER_RELEASE_TOKEN` is used when set, otherwise the job token.
5. **Checksums and manifest.** `SHA256SUMS` is generated with `sha256sum` and re-checked
   with `sha256sum -c`. `manifest.json` is generated from the real file sizes and digests,
   then validated with `jq`: channel, version, scorer ABI, exactly two platform keys, and
   positive sizes, 64-hex digests, HTTPS URLs, and matching scorer ABI on every asset.
6. **Publish.** The versioned release is created with `--verify-tag`. Stable releases are
   marked latest; beta and nightly releases are marked prerelease. Release notes state the
   channel, scorer version and ABI, and that each platform ships the Rust binary with a
   statically linked OpenTUI plus the platform-local scorer library.
7. **Rolling channels.** For beta and nightly the workflow also creates or updates the
   `beta`/`nightly` release with `manifest.json`, `SHA256SUMS`, and the four binaries so
   channel installs resolve to the newest verified build.

The workflow builds and publishes only; it does not run the test suite.

## Installers

`install.sh` supports Linux x86_64. It downloads the binary, the matching scorer library,
and `SHA256SUMS`, verifies both digests, and installs:

```text
${PREFIX:-$HOME/.local/bin}/glyph-miner
${PREFIX:-$HOME/.local/bin}/libglyph_scorer.so
```

```sh
sh install.sh
sh install.sh --channel beta
sh install.sh --version 0.2.10
sh install.sh --prefix /opt/glyph/bin
sh install.sh --dry-run
sh install.sh --rollback
sh install.sh --no-sudo          # accepted; sudo is never used
```

- A pinned install uses `/releases/download/v<version>/`; an unpinned stable install uses
  `/releases/latest/download/`, and beta/nightly use `/releases/download/<channel>/`.
- `--dry-run` prints the platform, channel, source URLs, destinations, rollback paths, and
  cache path without network access or writes.
- The installer refuses an unwritable prefix instead of invoking `sudo`. `curl` or `wget`
  and `sha256sum` or `shasum` must already exist.
- Files are staged in the prefix and renamed into place. Existing modes are preserved
  (`0755` for a new install). The previous pair is copied to `<file>.rollback` before the
  rename.
- A pinned install runs the installed `--version`; on a mismatch it restores the previous
  pair (or removes the first-install pair) and exits non-zero.
- `--rollback` requires both `.rollback` files and moves them back, so a mismatched
  binary/library pair is never restored.
- Re-running is idempotent and never touches `config.toml` or the stored Rig ID.

`install.ps1` installs into `%LOCALAPPDATA%\GlyphPool` by default:

```powershell
irm https://raw.githubusercontent.com/glyph-pool/miner/main/install.ps1 | iex
.\install.ps1 -Channel beta -Version 0.2.10
.\install.ps1 -Prefix C:\Tools\Glyph
.\install.ps1 -NoPath
```

It downloads `glyph-miner-windows-x64.exe`, `libglyph_scorer-windows-x64.dll`, and
`SHA256SUMS`, verifies both entries, copies the previous pair to `<file>.rollback`, installs
`glyph-miner.exe` and `libglyph_scorer.dll`, adds the directory to the user `PATH` unless
`-NoPath` is passed, and prints `--version`. It has no dry-run, rollback switch, or release
base override.

## Runtime library resolution

The shipped binary builds its scorer search list from two sources, in order:

1. `GLYPH_SCORER_LIB` — used verbatim when non-blank.
2. The resolved `scorer_path`: `--scorer`, `GLYPH_SCORER_PATH`, or `scorer_path` in
   `config.toml`.

Blank entries are ignored. The first candidate that opens, exports ABI 2, reports a known
CPU backend, and accepts the configured device is used; every failure is typed. The
release installs the library beside the binary, but this build does not add that directory
automatically, so set one of the two paths above to the installed `libglyph_scorer.so` or
`libglyph_scorer.dll`. The loader crate also exposes candidate helpers for a
beside-the-binary path and an XDG cache path, but the binary does not call them.

`install.sh` reports
`$XDG_CACHE_HOME/glyph-pool/scorer/libglyph_scorer.so` (or `~/.cache/...`) as the cache
location. Nothing in the install or update path writes the library there; it is reported
only. See [`SCORER.md`](SCORER.md) for device and ABI details.

## Updating

```sh
glyph-miner update --check
glyph-miner update
glyph-miner update --channel beta
glyph-miner update --allow-downgrade
glyph-miner update --rollback
```

`update` accepts `--channel`, `--config`, `--check`, `--allow-downgrade`, `--rollback`,
`--help`, and `--version`. Flags that would carry a secret (`--password`, `--token`,
`--secret`, `--bearer`) are refused.

The update path:

1. Resolve the channel manifest URL and fetch the manifest.
2. Validate it, select the highest matching release, and require a `linux-x64` or
   `windows-x64` asset for the host.
3. Refuse a downgrade unless `--allow-downgrade` is set; an equal version is up to date.
4. Require an installed binary at the resolved install path, a per-platform `scorer` block,
   and scorer ABI `2`, before downloading.
5. Download both assets, verify both SHA-256 values, and stage them in the install
   directory.
6. Preserve the existing binary mode (the library defaults to `0755`), copy the current
   pair to `<file>.rollback`, rename the binary and then the library into place. A failure
   after the first rename restores the previous binary and removes staged files.
7. Print the previous and new version, both installed paths, and both modes.

A manifest, download, checksum, ABI, or install failure leaves the installed pair
untouched. `--rollback` requires both rollback files and restores them; it does not use the
network. A successful `--check` prints the available, newer-installed, or up-to-date result
and exits zero; a fetch or manifest failure exits non-zero with a typed code.

The install path is `GLYPH_MINER_INSTALL_PATH` when set, otherwise the running executable.
The scorer library is written beside it as `libglyph_scorer.so` (Linux) or
`libglyph_scorer.dll` (Windows). There is no signature scheme; SHA-256 is the current
integrity check.

`auto_update = "notify"` is the default and `auto_update = "off"` is accepted. The setting
is surfaced in Settings, but this build performs no automatic release check at startup:
run `glyph-miner update --check` (or open an update check from the operator workflow) to
query the manifest. The updater never installs without `glyph-miner update`.

## Rollback

```sh
glyph-miner update --rollback
sh install.sh --rollback           # Linux, without the installed binary
.\install.ps1 -Version 0.2.10       # Windows pinned reinstall
```

Pinned reinstall is the durable rollback:

```sh
sh install.sh --version 0.2.10
```

To stay pinned, do not run `glyph-miner update`; `auto_update = "off"` keeps the setting
explicit. `glyph-miner update --allow-downgrade` can install an older manifest release, but
the installer is the version-pinned path.

## Verification

The repository checks that the release contract depends on:

```sh
sh -n install.sh
sh install.sh --dry-run
cargo test -p update --test update
cargo test -p gpp-core --test fixtures   # needs the sibling protocol/fixtures checkout
cargo test -p glyph-scorer
scripts/fetch-opentui.sh --platform linux-x64
cargo build --release --locked --package glyph-miner
./target/release/glyph-miner --version
```

The update integration tests cover manifest parsing, channel and version selection,
checksum refusal, ABI refusal, atomic install, mode preservation, and rollback including a
missing rollback pair. They use temporary directories and fake filesystem or manifest
data, not GitHub.

## Licensing

The miner repository is Apache-2.0. The scorer release is Apache-2.0 for its own code, but
its vendored `qubic/core` scoring kernels retain the upstream source-available
anti-military license in `third_party/qubic_core/LICENSE.md`; that license does not
relicense Glyph Pool code and Apache-2.0 does not relicense the vendored code. The miner
ships the compiled library without relicensing it. The current scorer is CPU-only; a GPU
request fails explicitly.
