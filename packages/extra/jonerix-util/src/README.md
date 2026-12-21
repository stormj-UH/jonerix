# jonerix-util - part of the GNO stack

Clean-room, MIT-licensed replacements for five util-linux commands, written
for jonerix.  No external crates; system calls go through `extern "C"`
declarations of the C library.

## Binaries

| Tool      | What it does | Not implemented (the option is refused, exit 1) |
|-----------|--------------|--------------------------------------------------|
| `lscpu`   | summary, `-J`, per-CPU tables `-e` / `-p` with column lists, `-a` `-b` `-c`, `-x`, `-s DIR` | `-C`, `-B`, `-r`, `-y`, `--hierarchic`, `--output-all`; columns BOGOMIPS, CLUSTER, BOOK, DRAWER, POLARIZATION, ADDRESS, CONFIGURED, MHZ, SCALMHZ%, MODELNAME |
| `hwclock` | `--show`, `--get`, `--hctosys`, `--systohc`, `--set --date`, `--systz`; `-u` / `-l`, `-f`, the adjtime file, `--noadjfile`, `--adjfile`, `--delay`, `--test`, `-v` | `--adjust`, `--predict`, `--update-drift`, `--getepoch`, `--setepoch`, `--epoch`, `--directisa`, `--vl-read`, `--vl-clear`, `--param-get`, `--param-set` |
| `ionice`  | show or set class and priority of processes (`-p`), process groups (`-P`) or users (`-u`); run a command; `-c`, `-n`, `-t` | |
| `nsenter` | enter the namespaces of a process (`-t`) or of namespace files; `-a`, `-m -u -i -n -p -C -U -T`, `-S`, `-G`, `--preserve-credentials`, `-r`, `-w`, `-F` | `-N`, `--user-parent`, `--keep-caps`, `-W`, `-e`, `-Z`, `-c` |
| `chsh`    | change a login shell: `-s SHELL [USER]`, `-n N`, `-l` / `--list-shells`, or a prompt | |

An option a tool does not know is an error (exit 1), as is an option from
the right-hand column.

Notes on behaviour:

- `nsenter` opens every requested namespace before it enters the first one,
  and runs the program only when all of them were entered.  A namespace that
  was asked for and cannot be entered is an error (exit 1).  With `--all`,
  the user namespace is left alone when the target shares the caller's.
- `hwclock --date` takes local time as `YYYY-MM-DD HH:MM:SS`, `YYYY-MM-DD` or
  `HH:MM[:SS]`; other date formats are refused.  `--get` and `--hctosys` apply
  the drift rate recorded in the adjtime file; nothing here computes or
  changes that rate.  `--systohc` and `--set` write the adjtime file.
- `ionice` accepts priority levels 0-7 only.
- `chsh` accepts the shells `chsh -l` lists: files in `/bin`, also once
  symlinks are followed, that `/etc/shells` names or that have the name of a
  known shell (sh, mksh, brash, bash, zsh and others).  Any other program,
  such as `/bin/rm`, is refused, as is a shell name in `/bin` that is a
  symlink to somewhere else.
- Run by root, `chsh` adds the chosen shell to `/etc/shells` if it is not
  there yet and rewrites `/etc/passwd` while holding two locks: a record
  lock (fcntl) on `/etc/.pwd.lock`, which every chsh takes and the kernel
  enforces, so two chsh runs never write at the same time; and
  `/etc/passwd.lock`, the lock the shadow tools take.  A stale
  `/etc/passwd.lock` (its process is gone) is taken over with an atomic
  swap, and a lock that changed hands in the meantime is given back.  The
  new file is renamed into place only if `/etc/passwd.lock` is still
  chsh's own; otherwise chsh fails without writing.  The previous file is
  kept as `/etc/passwd-`.  Run by anybody else, chsh hands over to
  `/bin/shadow-chsh`.  The `JONERIX_PASSWD_FILE` and `JONERIX_SHELLS_FILE`
  variables exist for the tests; they are ignored when chsh runs set-user-ID
  or as root on behalf of another user (sudo, doas, or `USER`/`LOGNAME` naming
  somebody else).

## Tests

```sh
# In a jonerix:builder container:
cargo build --release
cargo test
```

- `nsenter`: the tests that create and enter namespaces need root with
  CAP_SYS_ADMIN.  Where that is missing they print `SKIPPED` and pass;
  `JXUTIL_REQUIRE_NS=1` turns a skip into a failure, and
  `JXUTIL_SKIP_NS=1` skips them without creating a namespace (the jonerix
  package build runs the suite that way).
- `chsh`: the tests of the write path need root.  They work on a scratch copy
  of a passwd file.  Forty chsh runs at once, 25 rounds with and 25 without
  a stale `passwd.lock`, must all succeed and keep every change while a
  reader never sees a partial file; forty more run alongside a writer that
  uses only the shadow tools' lock.
- `hwclock`: no test opens an RTC device or sets a clock.  The functions are
  tested against a simulated clock (`src/clock.rs`); the command line is
  tested with `--test` and with files that are not clocks.
- `lscpu`: tested against three described machines in `tests/fixtures`
  (a Raspberry Pi 5; the same board as its own kernel describes it, with
  four NUMA nodes that each list every CPU; a two-socket x86 server with
  one CPU offline).
- `tests/source_rules.rs` checks what this file says about the source: every
  `unsafe` block has a `SAFETY` comment, there are no external crates, and
  version and licence agree in Cargo.toml, Cargo.lock, LICENSE and here.

## Changes in 0.1.2

- nsenter: a requested namespace that could not be used was skipped and the
  program ran in the caller's namespaces with exit status 0.  It is now an
  error.  `-a` no longer fails on a user namespace shared with the target.
  Option parsing follows getopt_long; `-S`, `-G`, `-r`, `-w`, `-T`,
  `--preserve-credentials` are new.
- chsh: locking (a record lock on `/etc/.pwd.lock` and the shadow tools'
  `/etc/passwd.lock`), atomic replacement with a backup, only the listed
  login shells accepted, test overrides ignored for privileged callers
  acting for others, `--list-shells`, `-V`.
- ionice: `-c3 CMD`, `--class=3` and the other documented forms; several
  IDs; `-P`, `-u`; class `none`; exit status 127 / 126 when the command
  cannot be run.
- hwclock: `-u`, `-l`, `--systz`, `--get`, `--test`, `--verbose`, the adjtime
  file; local-time conversion; output in local time with the UTC offset;
  the clock is read and written on a second boundary.
- lscpu: options are parsed and checked (0.1.1 ignored all but `-J`);
  `-e`, `-p`, `-s`, `-x`; Arm vendor and core names; JSON field names end in
  a colon as in the reference output; cache lines give the total size and
  the number of caches; `Frequency boost`; caches are numbered by the
  kernel's cache ID when it gives one; a CPU that several NUMA nodes list
  belongs to the first.

## License

MIT.  See `LICENSE`.  Written from the manual pages, kernel interface
documentation and the observed behaviour of the reference programs; no
util-linux source was read.
