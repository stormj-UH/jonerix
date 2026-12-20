# jmake

`jmake` is a clean-room implementation of GNU Make 4.4.1's makefile language, written in Rust: variables, automatic variables, pattern and double-colon rules, secondary expansion, `MAKEFLAGS`, conditional directives, `$(eval)`, `$(call)`, parallel builds with `-j` and `--debug`. It is not a complete drop-in replacement: there is no jobserver (each recursive sub-make runs its own `-j` jobs), `-o` and `-O` are accepted and ignored, and an interrupted target is left in place. The upstream README lists the differences. License: MIT.

This release removes the imported Make test fixtures and their extractor.
The build runs the project's own examples and regression tests offline.

The [recipe](recipe.toml) pins the exact source archive for this build.

## Install (any Linux)

One-liner:

```sh
curl -fsSL https://raw.githubusercontent.com/stormj-UH/jonerix/main/packages/develop/jmake/install.sh | sh
```


Or with options:

```sh
sh install.sh --version 1.2.8 --prefix /usr/local --arch aarch64
sh install.sh --make-default                   # also link $PREFIX/bin/make → jmake
```

Flags:

| Flag                   | Default       | Meaning                                              |
|------------------------|---------------|------------------------------------------------------|
| `--version VER`        | `1.2.8`       | Published `.jpkg` version to fetch                    |
| `--prefix DIR`         | `/usr/local`  | Install root                                          |
| `--arch ARCH`          | `uname -m`    | `aarch64` or `x86_64`                                 |
| `--make-default`       | off           | Also symlink `$PREFIX/bin/make → jmake`               |
| `--no-make-default`    | (default)     | Skip the `make` symlink                               |
| `--no-prompt`, `--yes` | off           | Non-interactive: honor flags only, no prompts         |
| `--help`, `-h`         |               | Show usage                                            |

Long-form `--key=value` is accepted.

**Default install** lays down only:

```
$PREFIX/bin/jmake
$PREFIX/share/licenses/jmake/LICENSE
$PREFIX/share/man/...                       (if shipped)
```

The `$PREFIX/bin/make` symlink is **strictly opt-in** — either pass `--make-default`, or accept the interactive prompt (when stdin is a tty). The installer never replaces `/usr/bin/make`. Even with `--make-default`, only `$PREFIX/bin/make` is touched, and the installer warns if `/usr/bin/make` is ahead on `$PATH` (which would shadow the new symlink).

### Install (jonerix users)

You don't need this script. Use `jpkg`:

```sh
jpkg install jmake
```

## Where things live

- [`recipe.toml`](recipe.toml) — jonerix package recipe.
- [`install.sh`](install.sh) is the standalone installer.
- The matching source archive is vendored in [sources](../../../sources/).
