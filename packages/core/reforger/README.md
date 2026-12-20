# reforger

Reforger provides MIT-licensed Rust tools for ext2/3/4 and FAT. Version
0.2.4 refuses to clear dir_index on a volume with indexed directories and
refuses writes to entries within those directories. See the archived README
for other limitations.

The maintainer confirms that the implementers, including the language
models used during development, did not consult the original tool sources.
The project's definition of observable behavior at the time included
inspection of compiled binaries. Historical records describe binary
analysis, including decompilation. This is a statement of project history.
The tests for this release use independently written cases and run
reference binaries on disposable images.

The [recipe](recipe.toml) pins the exact source archive for this build.

## Install (any Linux)

One-liner:

```sh
curl -fsSL https://raw.githubusercontent.com/stormj-UH/jonerix/main/packages/core/reforger/install.sh | sh
```

Or with options:

```sh
sh install.sh --version 0.2.4 --prefix /usr/local --arch aarch64
```

Flags:

| Flag                     | Default       | Meaning                                                       |
|--------------------------|---------------|---------------------------------------------------------------|
| `--version VER`          | `0.2.4`    | Published `.jpkg` version to fetch                             |
| `--prefix DIR`           | `/usr/local`  | Install root                                                   |
| `--arch ARCH`            | `uname -m`    | `aarch64` or `x86_64`                                          |
| `--install-etc`          | off           | Install any `etc/` payload to the live `/etc/` instead of `$PREFIX/etc-default/` (review staged config first) |
| `--no-install-etc`       | (default)     | Stage `etc/` payload at `$PREFIX/etc-default/` for review only |
| `--no-prompt`, `--yes`   | off           | Non-interactive: honor flags only, no prompts                  |
| `--help`, `-h`           |               | Show usage                                                     |

Long-form `--key=value` is accepted.

The script downloads `reforger-<VERSION>-<ARCH>.jpkg` from the `stormj-UH/jonerix` `packages` release pool, checks the JPKG header magic (it does not verify the package signature or checksum; use `jpkg` on jonerix for verified installs), and extracts the zstd-compressed tar payload.

**Default install** lays down all binaries (`mkfs.ext{2,3,4}`, `e2fsck`, `tune2fs`, `debugfs`, `dumpe2fs`, `resize2fs`, etc.) plus internal mkfs/fsck dispatch symlinks, license, and man pages — all under `$PREFIX/`. **No system `/etc/`** is written; any `etc/` payload is staged at `$PREFIX/etc-default/` for the user to review and copy.

### Install (jonerix users)

You don't need this script. Use `jpkg`:

```sh
jpkg install reforger
```

## Where things live

- [`recipe.toml`](recipe.toml) — jonerix package recipe.
- [`install.sh`](install.sh) is the standalone installer.
- The matching source archive is vendored in [sources](../../../sources/).
