# Signing keys for jonerix packages

## Trust model

jonerix signs with one Ed25519 key.

- **Public key:** `jonerix.pub`, 32 raw bytes, sha256
  `7fb2623bed3a7a54e3b75e6694555babacab10333000e36ef1d6eccdbd1a5a4b`.
  On a host it is `/etc/jpkg/keys/jonerix.pub`.
- **Secret key:** 64 raw bytes (seed[32] || public key[32]).  It exists
  only as the GitHub Actions secret `JPKG_SIGNING_KEY`, base64-encoded.
  The name is historical: the value is raw binary in base64, not PEM.

Two things are signed:

| What | Signature | Made by |
|------|-----------|---------|
| Every `.jpkg` | Embedded `[signature]` table (`algorithm = "ed25519"`, `key_id`, base64 `sig`) over the canonical bytes: `"jpkg-canon\0"`, the canonical-form version byte, the payload's sha256 and the metadata without its `[signature]` table | `jpkg build --sign-key` in `scripts/ci-build-*.sh`; `jpkg resign` for existing assets |
| `INDEX.zst` of each release | Detached `INDEX.zst.sig`, 64 bytes (R‖S), over the compressed bytes exactly as served | `jpkg sign INDEX.zst --key …` in `publish-packages.yml` and `regen-tag-index.yml` |

jpkg tries every `*.pub` in the keyring; `key_id` is informational.

## Where the public key comes from

Since jonerix 1.2.5 the **`jonerix-keys`** package owns the keyring:

- `packages/core/jonerix-keys/keys/jonerix.pub` is installed as
  `/etc/jpkg/keys/jonerix.pub`.  The recipe checks the sha256 and the
  32-byte size and refuses to build anything else.
- jpkg 2.2.14 and later depend on `jonerix-keys`, so `jpkg upgrade jpkg`
  installs it.
- Key paths (`etc/jpkg/keys/`) are package data to jpkg 2.2.14, not config
  files: a key the package ships is replaced on every update, written under
  a scratch name and renamed, and one a later version stops shipping is
  removed.  Key files with other names that an admin adds are left alone.

`config/defaults/etc/jpkg/keys/jonerix.pub` holds **the same bytes**.
Image builds and installers copy it into a new root before any package can
be verified (`Dockerfile`, `Dockerfile.minimal`, `install/wsl/build-rootfs.sh`,
`install/pi5-install.sh`): something has to verify the first INDEX.
Installing `jonerix-keys` afterwards takes that file over.  The two copies
must stay identical; change both in the same commit.

### The 2.2.13 hand-over

A host running jpkg 2.2.13 has an unowned `/etc/jpkg/keys/jonerix.pub`
from its image.  `jpkg update && jpkg upgrade jpkg` (or `jpkg install
jpkg` where jpkg is not registered) is performed by 2.2.13, which installs
`jonerix-keys` before jpkg 2.2.14.  To 2.2.13 the key is a config file:
it keeps the file that is there, which has the same bytes, and records it
as the package's.  The keyring holds `jonerix.pub` at every step.

## What jpkg checks (2.2.14)

`signature_policy` is read from `/etc/jpkg/repos.conf` (under `--root`,
the target's).  The default is `require`.

| Value | Packages | INDEX |
|-------|----------|-------|
| `require` (default) | Must carry a valid signature by a key in the keyring | `INDEX.zst.sig` must verify, the INDEX must carry a `[meta] timestamp`, and it must not be older than the newest INDEX this root accepted from any mirror of the list in use |
| `warn` | Unsigned: warning, installed.  Signed but invalid or by an unknown key: refused | Verified when keys are present; an empty keyring is a warning |
| `ignore` | Unsigned: installed silently.  Signed but invalid: refused | As `warn` |

With `require`, an empty, missing or unreadable keyring is an error:
jpkg fetches and installs nothing.  A key file that is not a regular
32-byte file is skipped and named in the log.  Under `--root`, a target
without keys uses the host's `/etc/jpkg/keys`.

`jpkg-local install <url>` checks the downloaded package the same way
(the target root's keyring and policy); `--allow-unsigned` skips the
check.  A local file or standard input is installed as given.

### Recovering an empty keyring

With the default policy, a keyring with no usable key stops `jpkg update`
and `jpkg install` before anything is downloaded, and that includes
`jpkg install jonerix-keys`: the package that would put the key back is
refused by the same check.

Restore the public key from a trusted copy of the source tree or another
trusted host. For the 2.2.14 transition, verify its SHA-256 digest before
installing it. Run the following as root from the directory containing
the trusted `jonerix.pub` file.

```sh
set -e
expected=7fb2623bed3a7a54e3b75e6694555babacab10333000e36ef1d6eccdbd1a5a4b
actual=$(sha256sum < jonerix.pub)
[ "${actual%% *}" = "$expected" ] || exit 1
install -d -m 755 /etc/jpkg/keys
install -m 644 jonerix.pub /etc/jpkg/keys/jonerix.pub
jpkg update
jpkg install --force jonerix-keys
jpkg verify jonerix-keys
```

For offline recovery, verify the `jonerix-keys` archive against a trusted
public key on another machine before transferring it on trusted media.
Use `jpkg-local install ./jonerix-keys-20261218-$(uname -m).jpkg` on the
target. Local files receive no automatic signature check. Keep the
repository signature policy set to `require`.

### INDEX freshness

`scripts/gen-index.sh` writes `[meta] timestamp = "YYYY-MM-DDTHH:MM:SSZ"`
(UTC) into every INDEX.  jpkg keeps one mark per mirror URL in
`<root>/var/db/jpkg/index-state`: the newest timestamp it accepted from
that mirror.

The mirrors jpkg uses for a run form one list: `/etc/jpkg/mirrors.conf`,
else the legacy `repos.conf`, else the default mirror, or, when it is set,
every URL of `JPKG_MIRROR`.  An INDEX older than the newest mark of **any
mirror of that list** is refused, whichever mirror serves it.  The next
mirror is still tried, and its INDEX is judged against the same marks, so
a refusal or an outage of the primary never lets an older INDEX in through
a secondary.  This stops a mirror, or anyone between the host and its
mirrors, from serving an old, validly signed INDEX that still lists
vulnerable packages, for as long as the host keeps the same mirror list.

- Marks of URLs that are not in the list are ignored.  `jpkg conform`
  pins a release tag with `JPKG_MIRROR`, so the tag is judged against its
  own mark only: conforming to an older release works, and the tag's
  INDEX, which is regenerated after the rolling one, never holds back or
  warns about the rolling list later.
- Not covered: the first INDEX from a list none of whose mirrors has a
  mark (a new root, or a mirror list replaced by new URLs) is accepted as
  it comes; so is an INDEX served while the state file is unusable.
- Mirrors listed together must serve the same repository.  A release tag
  listed in `mirrors.conf` next to the rolling URL is held to the rolling
  mark; pin a tag with `JPKG_MIRROR` instead.
- An INDEX older than `JPKG_INDEX_MAX_AGE_DAYS` days (default 120, `0`
  turns it off) is used with a warning.
- `JPKG_ALLOW_INDEX_ROLLBACK=1` accepts an older INDEX for a deliberate
  rollback and lowers the marks of the list to it, so the next run accepts
  the same INDEX without the override.
- A state file that cannot be parsed is renamed to `index-state.corrupt`
  and the marks start over.

Every publication must regenerate the INDEX. Signing an old file again
preserves its timestamp, so clients can still refuse it. The Actions jobs
that write the rolling INDEX, manage an open release or regenerate a tag
share the `jpkg-index-writers` concurrency group. Keep manual index writes
out of that window. All three jobs build the signer from the checkout
before generating the INDEX. Remove superseded assets only after uploading
the new INDEX and signature.

For the 2.2.14 transition, publish `jonerix-keys` on both architectures,
then `jpkg`, before dispatching the image rebuild. The new key package
contains the public key that the old clients trust. No key rotation or
mass re-signing is needed.

## How the key flows through CI

```
GitHub secret JPKG_SIGNING_KEY (base64 of the 64-byte secret key)
  │
  │  "Materialise signing key" step (publish-packages.yml)
  ▼
a 0600 temporary file, exported as JPKG_SIGN_KEY
  │
  │  bind-mounted read-only into the build container
  ▼
jpkg build <recipe_dir> --build-jpkg --output /var/cache/jpkg \
    --sign-key "$JPKG_SIGN_KEY"          (scripts/ci-build-*.sh)
  │
  ▼
<package>-<version>-<arch>.jpkg with an embedded [signature]
  │
  │  "Remove signing key" step (if: always())
  ▼
key file deleted

gen-index.sh → INDEX → INDEX.zst
  │  "Sign INDEX.zst" step: jpkg sign INDEX.zst --key <tmp>/jpkg-sign.sec
  ▼
INDEX.zst + INDEX.zst.sig uploaded to the release
```

Without the secret the build falls back to unsigned packages, which hosts
with the default policy refuse.

## Generating a key

Generate keys on a trusted machine, never into a host's keyring.  Always
pass `--dir`: without it, `jpkg keygen` writes into
`$JPKG_ROOT/etc/jpkg/keys`, which is `/etc/jpkg/keys` under `jpkg -r /`
but `./etc/jpkg/keys` below the current directory when `JPKG_ROOT` is not
set.  The name argument is a file name, not a directory; a name with `/`
in it is refused.

```sh
umask 077
mkdir -p ~/jonerix-keys-new
jpkg keygen jonerix-2027 --dir ~/jonerix-keys-new
# jonerix-2027.pub  32 bytes (public key)
# jonerix-2027.sec  64 bytes (secret key, mode 0600)
sha256sum ~/jonerix-keys-new/jonerix-2027.pub
base64 < ~/jonerix-keys-new/jonerix-2027.sec    # value for JPKG_SIGNING_KEY
```

Store the secret, then destroy the plaintext copy.

## Rotating the key

1. Generate the new key as above.
2. Add `jonerix-2027.pub` to `packages/core/jonerix-keys/keys/` next to
   `jonerix.pub`, install it in the recipe with its own sha256 check, and
   bump the version.  Add the same file to
   `config/defaults/etc/jpkg/keys/`.
3. Publish that `jonerix-keys` (still signed with the old key) and wait
   until hosts have it.  Both keys are trusted meanwhile.
4. Switch `JPKG_SIGNING_KEY` to the new secret.  Re-sign the published
   packages (`scripts/bulk-resign-release.sh`) and regenerate the INDEX.
5. Remove `jonerix.pub` from `jonerix-keys` and `config/defaults`, bump the
   version and publish.  jpkg 2.2.14 removes the key from every host that
   upgrades; hosts still on an older jpkg keep a key file they changed.

## Revoking a compromised key

Ship a `jonerix-keys` without the key, signed with the remaining key, and
announce `jpkg update && jpkg upgrade jonerix-keys`.  Hosts that never
upgrade keep trusting the old key: the rollback marks only stop an old
INDEX, not a new INDEX signed with a stolen key.
Until hosts have upgraded, treat the compromised key as able to sign
anything for them.
