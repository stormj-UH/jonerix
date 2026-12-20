// Copyright (c) 2026 Jon-Erik G. Storm, Inc., a California Corporation,
// doing business as LAVA GOAT SOFTWARE. All rights reserved.
// SPDX-License-Identifier: MIT

//! `jpkg` — the main jpkg binary, routing subcommands to `jpkg::cmd::*`.
//!
//! Mirrors `packages/jpkg/src/main.c` exit-code and dispatch semantics:
//! - `update`, `install`/`add`, `remove`/`del`, `upgrade`, `search`, `info`,
//!   `list`, `owns`, `verify`, `license-audit`, `keygen`, `sign`, `build`,
//!   `build-world` are built-in.
//! - Unknown subcommands fall through to a PATH lookup of `jpkg-<verb>` and
//!   `execvp`, so external sub-commands (`jpkg-conform`, `jpkg-local`, etc.)
//!   continue to work transparently.
//! - Global options consumed BEFORE the verb: `-v/--verbose`, `-q/--quiet`,
//!   `-r/--root <path>`, `-V/--version`, `-h/--help`.

use std::process::ExitCode;

const USAGE: &str = "\
jpkg — jonerix package manager

USAGE:
    jpkg [GLOBAL_OPTS] <COMMAND> [ARGS...]
    jpkg -uu [UPGRADE_ARGS...]    Refresh repos then upgrade everything (Arch-style `pacman -Syu`)

GLOBAL OPTIONS:
    -v, --verbose         Set log level to DEBUG
    -q, --quiet           Set log level to ERROR
    -r, --root <path>     Operate on an alternate rootfs
    -V, --version         Print version and exit
    -h, --help            Print this help and exit

BUILT-IN COMMANDS:
    update                Fetch the package index from configured mirrors
    install <pkg>...      (alias: add)    Install one or more packages
    remove  <pkg>...      (alias: del)    Remove one or more packages
    upgrade               Upgrade all installed packages
    -uu                   Run `update` then `upgrade` (stop on update failure)
    search  <query>       Search the index by name and description
    info    <pkg>         Show package metadata
    list    [-q] [<str>]  List installed packages (name and version)
    owns    <path>...     Show which installed package owns each path
    owns    --conflicts   List files claimed by more than one package
    verify  [<pkg>...]    Verify installed files against their manifests
    license-audit         Show installed-package licenses
    keygen  [<name>] [--dir <dir>]
                          Generate an Ed25519 keypair <name>.pub/.sec (default
                          dir: $JPKG_ROOT/etc/jpkg/keys, below the current
                          directory when JPKG_ROOT is not set)
    sign    <key> <file>  Sign <file> with Ed25519 secret key <key>
    resign  <pkg>...      Bulk re-sign existing .jpkg archives
    build   <recipe>      Build a recipe.toml into a .jpkg (--arch overrides target arch)
    build-world           Rebuild every package in scripts/build-order.txt

EXTERNAL COMMANDS:
    Unknown commands are dispatched as `jpkg-<verb>` from $PATH (e.g. the
    `jpkg-local` and `jpkg-conform` binaries that ship with this package).

ENVIRONMENT:
    JPKG_MIRROR                  Mirror URL(s), whitespace-separated; replaces
                                 mirrors.conf and repos.conf for this run
    JPKG_ALLOW_INDEX_ROLLBACK=1  Accept an INDEX older than the newest one
                                 accepted before from the mirrors in use
    JPKG_INDEX_MAX_AGE_DAYS      Warn when the INDEX is older (default 120,
                                 0 = never)
    JPKG_ALLOW_HTTP=1            Allow plain http beyond loopback hosts
    JPKG_HOST_HOOKS=1            Run hooks for a root that cannot be
                                 chrooted into on this system (otherwise
                                 they are skipped)
    JPKG_STAGE_DIR               Staging directory for installs
";

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().collect();
    let mut idx = 1;
    let mut root: Option<String> = None;
    let mut log_filter: Option<&'static str> = None;

    // ── Global option parsing ───────────────────────────────────────────────
    while idx < argv.len() {
        match argv[idx].as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            "-V" | "--version" => {
                println!("jpkg {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "-v" | "--verbose" => {
                log_filter = Some("debug");
                idx += 1;
            }
            "-q" | "--quiet" => {
                log_filter = Some("error");
                idx += 1;
            }
            "-r" | "--root" => {
                if idx + 1 >= argv.len() {
                    eprintln!("jpkg: --root requires a path argument");
                    return ExitCode::from(2);
                }
                root = Some(argv[idx + 1].clone());
                idx += 2;
            }
            // `-uu` is the only short-option-shaped verb: Arch-style
            // "refresh repos then upgrade everything".  Break out of the
            // global-option loop so the normal verb dispatcher below picks
            // it up — keeping the dispatch table the single source of truth
            // for what every verb does.
            "-uu" => break,
            // First non-option token is the verb.
            s if !s.starts_with('-') => break,
            other => {
                eprintln!("jpkg: unknown global option: {other}");
                return ExitCode::from(2);
            }
        }
    }

    // ── Initialise logging ──────────────────────────────────────────────────
    let mut env_builder = env_logger::Builder::new();
    if let Some(lvl) = log_filter {
        env_builder.parse_filters(lvl);
    } else if let Ok(env) = std::env::var("JPKG_LOG") {
        env_builder.parse_filters(&env);
    } else {
        env_builder.parse_filters("info");
    }
    let _ = env_builder.try_init();

    // ── Verb extraction ─────────────────────────────────────────────────────
    if idx >= argv.len() {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    let verb = &argv[idx];
    let verb_args: Vec<String> = argv[idx + 1..].to_vec();

    // The `--root` global is propagated to subcommand modules via env so each
    // module can `std::env::var("JPKG_ROOT")` without threading state.
    if let Some(r) = &root {
        std::env::set_var("JPKG_ROOT", r);
    }

    use jpkg::cmd;
    let rc: i32 = match verb.as_str() {
        "update" => cmd::update::run(&verb_args),
        "install" | "add" => cmd::install::run(&verb_args),
        "remove" | "del" => cmd::remove::run(&verb_args),
        "upgrade" => cmd::upgrade::run(&verb_args),
        "-uu" => cmd::update_upgrade::run(&verb_args),
        "search" => cmd::search::run(&verb_args),
        "info" => cmd::info::run(&verb_args),
        "list" => cmd::list::run(&verb_args),
        "owns" => cmd::owns::run(&verb_args),
        "verify" => cmd::verify::run(&verb_args),
        "license-audit" => cmd::license_audit::run(&verb_args),
        "keygen" => cmd::keygen::run(&verb_args),
        "sign" => cmd::sign::run(&verb_args),
        "resign" => cmd::resign::run(&verb_args),
        "build" => cmd::build::run(&verb_args),
        "build-world" => cmd::build_world::run(&verb_args),
        other => {
            // External subcommand: search PATH for `jpkg-<verb>` and exec it.
            return external_subcommand(other, &verb_args);
        }
    };

    ExitCode::from(rc.clamp(0, 255) as u8)
}

/// Search PATH for `jpkg-<name>` and `execvp` it with the remaining args.
/// Mirrors `packages/jpkg/src/main.c:146-168`.
fn external_subcommand(name: &str, rest: &[String]) -> ExitCode {
    use std::os::unix::process::CommandExt;

    let target = format!("jpkg-{name}");

    // Prefer canonical paths first (matches the C lookup order).
    let canonical_dirs = ["/bin", "/usr/bin", "/usr/local/bin", "/sbin", "/usr/sbin"];
    let mut candidate: Option<std::path::PathBuf> = None;
    for d in canonical_dirs {
        let p = std::path::Path::new(d).join(&target);
        if p.is_file() {
            candidate = Some(p);
            break;
        }
    }
    // Fall back to $PATH if not found in canonical_dirs.
    if candidate.is_none() {
        if let Ok(path) = std::env::var("PATH") {
            for d in path.split(':') {
                if d.is_empty() {
                    continue;
                }
                let p = std::path::Path::new(d).join(&target);
                if p.is_file() {
                    candidate = Some(p);
                    break;
                }
            }
        }
    }

    let Some(bin) = candidate else {
        eprintln!(
            "jpkg: '{name}' is not a built-in subcommand and no `{target}` was found on PATH"
        );
        return ExitCode::from(127);
    };

    // execvp into the external binary. On success it never returns; on
    // failure we surface the error.
    let err = std::process::Command::new(&bin).args(rest).exec();
    eprintln!("jpkg: failed to exec {}: {err}", bin.display());
    ExitCode::from(127)
}
