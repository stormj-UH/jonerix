// Copyright (c) 2026 Jon-Erik G. Storm, Inc., a California Corporation,
// doing business as LAVA GOAT SOFTWARE. All rights reserved.
// SPDX-License-Identifier: MIT

//! Synchronous HTTPS fetch layer — port of `jpkg/src/fetch.c` (libtls) to
//! `ureq` + `rustls`.
//!
//! # Invariants
//!
//! 1. **Atomicity**: [`download_to`] writes to a randomly named `.partial`
//!    file created with `O_EXCL` in the directory of `dest` and renames it
//!    into place only on complete success.  On any error that file is
//!    removed and `dest` is untouched.  Callers must not treat a missing
//!    `dest` as a permanent error; the mirror fallback in
//!    [`download_via_mirrors_to`] retries the next mirror.
//!
//! 2. **Transport policy** ([`check_url`]): `https://` only.  Plain
//!    `http://` is accepted for a loopback host (`127.0.0.0/8`, `::1`,
//!    `localhost`, which is never looked up in DNS) and, for any host, when
//!    `JPKG_ALLOW_HTTP=1` is in the environment.  Redirects are followed by
//!    this module, one hop at a time (at most [`MAX_REDIRECTS`]), each hop
//!    passing the same policy; a redirect from `https` to anything else is
//!    always refused.
//!
//! 3. **TLS trust** ([`root_store`]): the CA bundle of the running system,
//!    [`HOST_CA_BUNDLE`] (the ca-certificates package; never a file below a
//!    `--root` target), when it parses to at least [`MIN_HOST_ROOTS`] roots.
//!    Otherwise the compiled-in fallback: the `webpki-roots` set plus
//!    DigiCert Trusted Root G4, [`FALLBACK_ROOT_COUNT`] roots, the same set
//!    the ca-certificates package of this release ships.  Whichever source
//!    is used, the roots in [`DISTRUSTED_ROOTS`] are dropped from it.  The
//!    two sources are never merged.  `-v` logs which one is in use.
//!
//! 4. **Size limits**: every body is read through a byte limit chosen by
//!    the caller ([`download_limited`], [`download_to_limited`]); a larger
//!    `Content-Length`, or a body that runs past the limit, is
//!    [`FetchError::TooLarge`].
//!
//! 5. **Timeout bounds**: both connect and read timeouts are 30 seconds.  A
//!    [`FetchError::Timeout`] is returned when either limit is exceeded.
//!    [`download_via_mirrors`] and [`download_via_mirrors_to`] log a warning
//!    and move to the next mirror on any per-mirror error, including timeouts.
//!
//! 6. **URL joining**: [`join_mirror`] ensures exactly one `/` separates the
//!    mirror base and the relative path regardless of whether either side
//!    has a trailing/leading slash.

use log::{debug, warn};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, TrustAnchor};
use rustls::{ClientConfig, RootCertStore};
use sha2::{Digest, Sha256};
use std::error::Error as StdError;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use url::{Host, Url};

// ─── Limits ─────────────────────────────────────────────────────────────────

/// Redirect hops followed for one request.
pub const MAX_REDIRECTS: usize = 10;
/// A detached Ed25519 signature is exactly this long.
pub const MAX_SIGNATURE_BYTES: u64 = 64;
/// Largest `INDEX.zst` accepted (the published one is about 20 KiB).
pub const MAX_INDEX_ZST_BYTES: u64 = 16 * 1024 * 1024;
/// Largest decompressed INDEX accepted.
pub const MAX_INDEX_BYTES: u64 = 64 * 1024 * 1024;
/// Largest recipe fetched by URL.
pub const MAX_RECIPE_BYTES: u64 = 4 * 1024 * 1024;
/// Largest package accepted when no INDEX entry gives its size (the
/// largest package ever published is under 600 MiB).
pub const MAX_PACKAGE_BYTES: u64 = 4 * 1024 * 1024 * 1024;

// ─── Error type ─────────────────────────────────────────────────────────────

#[derive(Debug)]
pub enum FetchError {
    Io(io::Error),
    Http { status: u16, url: String },
    Transport(String),
    NoMirrors,
    BadUrl(String),
    Timeout,
    /// The transport policy refused the URL or a redirect (plain http to a
    /// host that is not loopback, a scheme other than http/https, or a
    /// redirect away from https).
    Insecure(String),
    /// The body is, or announces itself as, larger than the caller allows.
    TooLarge { url: String, limit: u64 },
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FetchError::Io(e) => write!(f, "I/O error: {}", e),
            FetchError::Http { status, url } => {
                write!(f, "HTTP {} fetching {}", status, url)
            }
            FetchError::Transport(msg) => write!(f, "transport error: {}", msg),
            FetchError::NoMirrors => write!(f, "all mirrors failed"),
            FetchError::BadUrl(u) => write!(f, "bad URL: {}", u),
            FetchError::Timeout => write!(f, "request timed out"),
            FetchError::Insecure(msg) => write!(f, "refused by transport policy: {}", msg),
            FetchError::TooLarge { url, limit } => {
                write!(f, "{} is larger than the {} bytes allowed here", url, limit)
            }
        }
    }
}

impl std::error::Error for FetchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            FetchError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for FetchError {
    fn from(e: io::Error) -> Self {
        if e.kind() == io::ErrorKind::TimedOut {
            FetchError::Timeout
        } else {
            FetchError::Io(e)
        }
    }
}

// ─── Transport policy ───────────────────────────────────────────────────────

/// True when `JPKG_ALLOW_HTTP=1`: plain http is then accepted for any host.
pub fn http_allowed_by_env() -> bool {
    std::env::var("JPKG_ALLOW_HTTP").as_deref() == Ok("1")
}

/// True for `http://` or `https://` (the only schemes this module fetches).
pub fn is_remote_url(s: &str) -> bool {
    s.starts_with("https://") || s.starts_with("http://")
}

fn host_is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(a)) => a.is_loopback(),
        Some(Host::Ipv6(a)) => a.is_loopback(),
        Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

/// Parse `url` and apply the transport policy with an explicit answer to
/// "is plain http allowed everywhere" (what `JPKG_ALLOW_HTTP=1` says).
pub fn check_url_with(url: &str, allow_http: bool) -> Result<Url, FetchError> {
    if url.is_empty() {
        return Err(FetchError::BadUrl(url.to_owned()));
    }
    let parsed = Url::parse(url).map_err(|e| FetchError::BadUrl(format!("{url}: {e}")))?;
    if parsed.host().is_none() {
        return Err(FetchError::BadUrl(format!("{url}: no host")));
    }
    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" if host_is_loopback(&parsed) => Ok(parsed),
        "http" if allow_http => {
            warn!("JPKG_ALLOW_HTTP=1: fetching {url} over plain http");
            Ok(parsed)
        }
        "http" => Err(FetchError::Insecure(format!(
            "{url}: plain http is only accepted for a loopback host; use https, \
             or set JPKG_ALLOW_HTTP=1 to accept the risk"
        ))),
        other => Err(FetchError::Insecure(format!("{url}: scheme {other:?} is not supported"))),
    }
}

/// Parse `url` and apply the transport policy (module doc, invariant 2).
pub fn check_url(url: &str) -> Result<Url, FetchError> {
    check_url_with(url, http_allowed_by_env())
}

/// Policy for following a redirect from `from` to `to`: the target must pass
/// [`check_url_with`] on its own, and a request that started on https never
/// continues on anything else, whatever the environment says.
fn check_redirect(from: &Url, to: &Url, allow_http: bool) -> Result<(), FetchError> {
    if from.scheme() == "https" && to.scheme() != "https" {
        return Err(FetchError::Insecure(format!(
            "redirect from {from} to {to} leaves https"
        )));
    }
    check_url_with(to.as_str(), allow_http).map(|_| ())
}

// ─── TLS trust ──────────────────────────────────────────────────────────────

/// CA bundle of the running system, as installed by the ca-certificates
/// package.  Always this path on the host: a `--root` target's bundle is
/// never read, because the target is the thing being verified into
/// existence.
pub const HOST_CA_BUNDLE: &str = "/etc/ssl/certs/ca-certificates.crt";

/// Fewest roots a host bundle must yield to be used.  Mozilla's set has
/// over a hundred; a file with fewer than this is truncated, half-written
/// or not a general-purpose bundle, and trusting it alone could cut jpkg
/// off from the mirror that would repair it.
pub const MIN_HOST_ROOTS: usize = 50;

/// Size of the compiled-in fallback set: Mozilla's server-auth roots as of
/// 2026-12-03 (113) without emSign Root CA - G1.
pub const FALLBACK_ROOT_COUNT: usize = 112;

/// Largest host bundle read (the shipped one is under 200 KiB).
const MAX_HOST_BUNDLE_BYTES: u64 = 16 * 1024 * 1024;

/// A root jpkg never trusts, whichever source it would come from.
pub struct DistrustedRoot {
    pub name: &'static str,
    /// SHA-256 of the certificate (DER), as the ca-certificates recipe
    /// lists it.
    pub cert_sha256: &'static str,
    /// SHA-256 of the contents of its SubjectPublicKeyInfo.  Matched too,
    /// so a re-issued or cross-signed certificate for the same key is
    /// dropped as well, and so that the compiled-in anchors (which carry no
    /// certificate) can be checked.
    pub spki_sha256: &'static str,
}

/// Roots dropped from every trust source.  emSign Root CA - G1: NSS 3.134
/// distrusts its server certificates issued after 2026-11-16 (Mozilla bug
/// 2089115), which neither a PEM bundle nor a trust anchor can express, so
/// it is left out entirely, as in the ca-certificates package.  The others
/// are the roots the compromised eMudhra chains reach (bug 2083449).
pub const DISTRUSTED_ROOTS: &[DistrustedRoot] = &[
    DistrustedRoot {
        name: "emSign Root CA - G1",
        cert_sha256: "40f6af0346a99aa1cd1d555a4e9cce62c7f9634603ee406615833dc8c8d00367",
        spki_sha256: "cab0f2c8bbee0c4808d7842ca2a84b9c4c61d564f3b3db2d34c9b82b7d38530d",
    },
    DistrustedRoot {
        name: "emSign ECC Root CA - G3",
        cert_sha256: "86a1ecba089c4a8d3bbe2734c612ba341d813e043cf9e8a862cd5c57a36bbe6b",
        spki_sha256: "e5004cd7da050648e22344ab697f6975ad6a5a0c005428f1d6fca14e92c7582d",
    },
    DistrustedRoot {
        name: "AAA Certificate Services",
        cert_sha256: "d7a7a0fb5d7e2731d771e9484ebcdef71d5f0c3e0a2948782bc83ee0ea699ef4",
        spki_sha256: "3066deb0d0d15398d3018571fe2a1e9ebcae925d3b9952b76fe329c284d85fa9",
    },
    DistrustedRoot {
        name: "emSign Root TLS CA - G3",
        cert_sha256: "7dd78d5f4f13459a83dff9abbba62edbaf6f2d102bf257fd712f4d9f2746ed8d",
        spki_sha256: "291af8654e165d4ef23c90e8b11400df1e7edc4a298655583496428afc03d71a",
    },
    DistrustedRoot {
        name: "emSign Root TLS CA - G3 (cross-signed)",
        cert_sha256: "3094025792039a68af6e553686410bdab7c0d4a36b9084cba64202e35d6ebbdd",
        spki_sha256: "291af8654e165d4ef23c90e8b11400df1e7edc4a298655583496428afc03d71a",
    },
    DistrustedRoot {
        name: "emSign Root CS CA - G3",
        cert_sha256: "f2edaaff3d9b701fb4d14c9f285f8c0bad90fc3bcc1fa07d47f4718edaba34a5",
        spki_sha256: "87acd9df29a6d9e4f1c0d524583f201f8615faa28d893ce233312c1488471922",
    },
    DistrustedRoot {
        name: "emSign Root CS CA - G3 (cross-signed)",
        cert_sha256: "7137fa71ad46ba686f746d1014ac57e8e6c6e9af4aa2f73c0c44a5cf27debb59",
        spki_sha256: "87acd9df29a6d9e4f1c0d524583f201f8615faa28d893ce233312c1488471922",
    },
];

/// DigiCert Trusted Root G4 (certificate SHA-256 552f7bdc...9988), copied
/// from curl.se cacert-2026-12-03.pem.  Mozilla's set of that date holds it
/// and the ca-certificates package ships it; webpki-roots 1.0.12 leaves it
/// out, so the fallback adds it to be the same 112 roots as the package.
const DIGICERT_TRUSTED_ROOT_G4_PEM: &str = "\
-----BEGIN CERTIFICATE-----\n\
MIIFkDCCA3igAwIBAgIQBZsbV56OITLiOQe9p3d1XDANBgkqhkiG9w0BAQwFADBiMQswCQYDVQQG\n\
EwJVUzEVMBMGA1UEChMMRGlnaUNlcnQgSW5jMRkwFwYDVQQLExB3d3cuZGlnaWNlcnQuY29tMSEw\n\
HwYDVQQDExhEaWdpQ2VydCBUcnVzdGVkIFJvb3QgRzQwHhcNMTMwODAxMTIwMDAwWhcNMzgwMTE1\n\
MTIwMDAwWjBiMQswCQYDVQQGEwJVUzEVMBMGA1UEChMMRGlnaUNlcnQgSW5jMRkwFwYDVQQLExB3\n\
d3cuZGlnaWNlcnQuY29tMSEwHwYDVQQDExhEaWdpQ2VydCBUcnVzdGVkIFJvb3QgRzQwggIiMA0G\n\
CSqGSIb3DQEBAQUAA4ICDwAwggIKAoICAQC/5pBzaN675F1KPDAiMGkz7MKnJS7JIT3yithZwuEp\n\
pz1Yq3aaza57G4QNxDAf8xukOBbrVsaXbR2rsnnyyhHS5F/WBTxSD1Ifxp4VpX6+n6lXFllVcq9o\n\
k3DCsrp1mWpzMpTREEQQLt+C8weE5nQ7bXHiLQwb7iDVySAdYyktzuxeTsiT+CFhmzTrBcZe7Fsa\n\
vOvJz82sNEBfsXpm7nfISKhmV1efVFiODCu3T6cw2Vbuyntd463JT17lNecxy9qTXtyOj4DatpGY\n\
QJB5w3jHtrHEtWoYOAMQjdjUN6QuBX2I9YI+EJFwq1WCQTLX2wRzKm6RAXwhTNS8rhsDdV14Ztk6\n\
MUSaM0C/CNdaSaTC5qmgZ92kJ7yhTzm1EVgX9yRcRo9k98FpiHaYdj1ZXUJ2h4mXaXpI8OCiEhtm\n\
mnTK3kse5w5jrubU75KSOp493ADkRSWJtppEGSt+wJS00mFt6zPZxd9LBADMfRyVw4/3IbKyEbe7\n\
f/LVjHAsQWCqsWMYRJUadmJ+9oCw++hkpjPRiQfhvbfmQ6QYuKZ3AeEPlAwhHbJUKSWJbOUOUlFH\n\
dL4mrLZBdd56rF+NP8m800ERElvlEFDrMcXKchYiCd98THU/Y+whX8QgUWtvsauGi0/C1kVfnSD8\n\
oR7FwI+isX4KJpn15GkvmB0t9dmpsh3lGwIDAQABo0IwQDAPBgNVHRMBAf8EBTADAQH/MA4GA1Ud\n\
DwEB/wQEAwIBhjAdBgNVHQ4EFgQU7NfjgtJxXWRM3y5nP+e6mK4cD08wDQYJKoZIhvcNAQEMBQAD\n\
ggIBALth2X2pbL4XxJEbw6GiAI3jZGgPVs93rnD5/ZpKmbnJeFwMDF/k5hQpVgs2SV1EY+CtnJYY\n\
ZhsjDT156W1r1lT40jzBQ0CuHVD1UvyQO7uYmWlrx8GnqGikJ9yd+SeuMIW59mdNOj6PWTkiU0Tr\n\
yF0Dyu1Qen1iIQqAyHNm0aAFYF/opbSnr6j3bTWcfFqK1qI4mfN4i/RN0iAL3gTujJtHgXINwBQy\n\
7zBZLq7gcfJW5GqXb5JQbZaNaHqasjYUegbyJLkJEVDXCLG4iXqEI2FCKeWjzaIgQdfRnGTZ6iah\n\
ixTXTBmyUEFxPT9NcCOGDErcgdLMMpSEDQgJlxxPwO5rIHQw0uA5NBCFIRUBCOhVMt5xSdkoF1BN\n\
5r5N0XWs0Mr7QbhDparTwwVETyw2m+L64kW4I1NsBm9nVX9GtUw/bihaeSbSpKhil9Ie4u1Ki7wb\n\
/UdKDd9nZn6yW0HQO+T0O/QEY+nvwlQAUaCKKsnOeMzV6ocEGLPOr0mIr/OSmbaz5mEP0oUA51Aa\n\
5BuVnRmhuZyxm7EAHu/QD09CbMkKvO5D+jpxpchNJqU1/YldvIViHTLSoCtU7ZpXwdv6EM8Zt4tK\n\
G48BtieVU+i2iW1bvGjUI+iLUaJW+fCmgKDWHrO8Dw9TdSmq6hN35N6MgSGtBxBHEa2HPQfRdbzP\n\
82Z+\n\
-----END CERTIFICATE-----\n";

fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn spki_is_distrusted(anchor: &TrustAnchor<'_>) -> Option<&'static str> {
    let h = sha256_hex(anchor.subject_public_key_info.as_ref());
    DISTRUSTED_ROOTS.iter().find(|d| d.spki_sha256 == h).map(|d| d.name)
}

fn cert_is_distrusted(der: &[u8]) -> Option<&'static str> {
    let h = sha256_hex(der);
    DISTRUSTED_ROOTS.iter().find(|d| d.cert_sha256 == h).map(|d| d.name)
}

fn same_anchor(a: &TrustAnchor<'_>, b: &TrustAnchor<'_>) -> bool {
    a.subject.as_ref() == b.subject.as_ref()
        && a.subject_public_key_info.as_ref() == b.subject_public_key_info.as_ref()
}

/// The compiled-in fallback set: `webpki-roots` without the distrusted
/// roots, plus DigiCert Trusted Root G4.
pub fn fallback_roots() -> Vec<TrustAnchor<'static>> {
    let mut roots: Vec<TrustAnchor<'static>> = webpki_roots::TLS_SERVER_ROOTS
        .iter()
        .filter(|a| spki_is_distrusted(a).is_none())
        .cloned()
        .collect();
    let mut extra = RootCertStore::empty();
    if let Ok(der) = CertificateDer::from_pem_slice(DIGICERT_TRUSTED_ROOT_G4_PEM.as_bytes()) {
        // Cannot fail for the constant above; the unit tests pin the count.
        let _ = extra.add(der);
    }
    for a in extra.roots {
        if !roots.iter().any(|r| same_anchor(r, &a)) {
            roots.push(a);
        }
    }
    roots
}

/// What [`host_roots`] found in a bundle.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct HostBundleReport {
    /// Trust anchors kept.
    pub roots: usize,
    /// Names of the distrusted roots that were present and dropped.
    pub distrusted: Vec<&'static str>,
    /// Certificates that could not be parsed, and duplicates.
    pub skipped: usize,
}

/// Read the PEM bundle at `path`: every certificate that parses, minus the
/// distrusted roots and duplicates.  `Err` holds the reason the file could
/// not be used at all.
pub fn host_roots(path: &Path) -> Result<(Vec<TrustAnchor<'static>>, HostBundleReport), String> {
    let meta = fs::metadata(path).map_err(|e| format!("cannot stat: {e}"))?;
    if !meta.is_file() {
        return Err("not a regular file".to_owned());
    }
    if meta.len() > MAX_HOST_BUNDLE_BYTES {
        return Err(format!("{} bytes is too large for a CA bundle", meta.len()));
    }
    let pem = fs::read(path).map_err(|e| format!("cannot read: {e}"))?;
    let mut report = HostBundleReport::default();
    let mut roots: Vec<TrustAnchor<'static>> = Vec::new();
    for cert in CertificateDer::pem_slice_iter(&pem) {
        let Ok(der) = cert else {
            report.skipped += 1;
            continue;
        };
        if let Some(name) = cert_is_distrusted(der.as_ref()) {
            report.distrusted.push(name);
            continue;
        }
        let mut one = RootCertStore::empty();
        if one.add(der).is_err() {
            report.skipped += 1;
            continue;
        }
        for a in one.roots {
            if let Some(name) = spki_is_distrusted(&a) {
                report.distrusted.push(name);
            } else if roots.iter().any(|r| same_anchor(r, &a)) {
                report.skipped += 1;
            } else {
                roots.push(a);
            }
        }
    }
    report.roots = roots.len();
    Ok((roots, report))
}

/// The trust store built from the bundle at `host_bundle`, or the fallback,
/// and one line saying which and why (module doc, invariant 3).
pub fn root_store_from(host_bundle: &Path) -> (RootCertStore, String) {
    let why_not = match host_roots(host_bundle) {
        Ok((roots, report)) if roots.len() >= MIN_HOST_ROOTS => {
            let mut desc = format!("host bundle {} ({} roots", host_bundle.display(), report.roots);
            if !report.distrusted.is_empty() {
                desc.push_str(&format!("; dropped distrusted: {}", report.distrusted.join(", ")));
            }
            if report.skipped != 0 {
                desc.push_str(&format!("; {} unparsable or duplicate skipped", report.skipped));
            }
            desc.push(')');
            return (RootCertStore { roots }, desc);
        }
        Ok((roots, _)) => format!(
            "{} yields {} roots, fewer than the {} a usable bundle has",
            host_bundle.display(),
            roots.len(),
            MIN_HOST_ROOTS
        ),
        Err(e) => format!("{}: {e}", host_bundle.display()),
    };
    let roots = fallback_roots();
    let desc = format!("compiled-in fallback ({} roots; {})", roots.len(), why_not);
    (RootCertStore { roots }, desc)
}

/// The trust store jpkg verifies TLS servers against.
pub fn root_store() -> (RootCertStore, String) {
    root_store_from(Path::new(HOST_CA_BUNDLE))
}

/// The TLS client configuration, built once per process: TLS 1.2 and 1.3,
/// the ring provider, [`root_store`], no client certificate.  Logs the
/// trust source at debug level (`-v`).
pub fn tls_config() -> Arc<ClientConfig> {
    static CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let (store, desc) = root_store();
            debug!("TLS trust store: {desc}");
            let cfg = ClientConfig::builder_with_provider(
                rustls::crypto::ring::default_provider().into(),
            )
            // with_protocol_versions returns Err only when a protocol version
            // is unsupported by the selected crypto provider.  The ring
            // provider ships with TLS 1.2 and TLS 1.3 support compiled in, so
            // this is unreachable in all configurations we build.
            .with_protocol_versions(&[&rustls::version::TLS12, &rustls::version::TLS13])
            .expect("TLS protocol config: ring provider always supports TLS 1.2 and 1.3")
            .with_root_certificates(store)
            .with_no_client_auth();
            Arc::new(cfg)
        })
        .clone()
}

// ─── Agent ──────────────────────────────────────────────────────────────────

/// Resolve `localhost` to the loopback addresses without asking DNS: the
/// plain-http exception for loopback must not depend on a resolver.
fn resolve(netloc: &str) -> io::Result<Vec<SocketAddr>> {
    if let Some((host, port)) = netloc.rsplit_once(':') {
        if host.eq_ignore_ascii_case("localhost") {
            if let Ok(port) = port.parse::<u16>() {
                return Ok(vec![
                    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
                    SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port),
                ]);
            }
        }
    }
    netloc.to_socket_addrs().map(|i| i.collect())
}

/// One agent per request hop.  Redirects are not followed by ureq
/// (`redirects(0)`): [`request`] follows them so that every hop passes the
/// transport policy.  An agent for an https URL refuses anything else.
fn build_agent(https_only: bool) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .tls_config(tls_config())
        .https_only(https_only)
        .resolver(resolve)
        .timeout_connect(Duration::from_secs(30))
        .timeout_read(Duration::from_secs(30))
        .redirects(0)
        .build()
}

// ─── Error mapping ───────────────────────────────────────────────────────────

fn map_ureq(err: ureq::Error, url: &str) -> FetchError {
    match err {
        ureq::Error::Status(status, _resp) => FetchError::Http {
            status,
            url: url.to_owned(),
        },
        ureq::Error::Transport(t) => {
            // Surface timeouts distinctly.
            if let Some(src) = StdError::source(&t) {
                if let Some(io_err) = src.downcast_ref::<io::Error>() {
                    if io_err.kind() == io::ErrorKind::TimedOut {
                        return FetchError::Timeout;
                    }
                }
            }
            FetchError::Transport(t.to_string())
        }
    }
}

// ─── Request with policy-checked redirects ──────────────────────────────────

/// Send `method` to `url`, following redirects under the transport policy.
/// Returns the first response that is not a redirect; a status outside
/// 200..=299 is an error.
fn request(method: &str, url: &str) -> Result<ureq::Response, FetchError> {
    let allow_http = http_allowed_by_env();
    let mut current = check_url_with(url, allow_http)?;
    for _ in 0..=MAX_REDIRECTS {
        let agent = build_agent(current.scheme() == "https");
        let resp = agent
            .request_url(method, &current)
            .call()
            .map_err(|e| map_ureq(e, current.as_str()))?;
        let status = resp.status();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let location = resp.header("location").ok_or_else(|| {
                FetchError::Transport(format!("HTTP {status} from {current} without a Location header"))
            })?;
            let next = current
                .join(location)
                .map_err(|e| FetchError::BadUrl(format!("redirect to {location:?}: {e}")))?;
            check_redirect(&current, &next, allow_http)?;
            debug!("fetch: redirect {status} {current} -> {next}");
            current = next;
            continue;
        }
        if !(200..300).contains(&status) {
            return Err(FetchError::Http { status, url: current.to_string() });
        }
        return Ok(resp);
    }
    Err(FetchError::Transport(format!("more than {MAX_REDIRECTS} redirects fetching {url}")))
}

fn content_length(resp: &ureq::Response) -> Option<u64> {
    resp.header("content-length").and_then(|v| v.trim().parse::<u64>().ok())
}

fn refuse_announced_size(resp: &ureq::Response, url: &str, limit: u64) -> Result<(), FetchError> {
    match content_length(resp) {
        Some(len) if len > limit => Err(FetchError::TooLarge { url: url.to_owned(), limit }),
        _ => Ok(()),
    }
}

// ─── Public API ──────────────────────────────────────────────────────────────

/// GET `url` into memory, refusing a body larger than `limit` bytes.
/// On any 4xx/5xx, returns `FetchError::Http` (does NOT retry).
/// 30-second connect + read timeouts.
pub fn download_limited(url: &str, limit: u64) -> Result<Vec<u8>, FetchError> {
    debug!("fetch: GET {} (at most {} bytes)", url, limit);
    let resp = request("GET", url)?;
    refuse_announced_size(&resp, url, limit)?;
    let mut body = Vec::new();
    resp.into_reader()
        .take(limit.saturating_add(1))
        .read_to_end(&mut body)
        .map_err(FetchError::from)?;
    if body.len() as u64 > limit {
        return Err(FetchError::TooLarge { url: url.to_owned(), limit });
    }
    Ok(body)
}

/// GET `url` into memory with the package size limit ([`MAX_PACKAGE_BYTES`]).
pub fn download(url: &str) -> Result<Vec<u8>, FetchError> {
    download_limited(url, MAX_PACKAGE_BYTES)
}

/// GET `url`, streaming to `dest`, refusing a body larger than `limit`
/// bytes.  Atomic: the body goes to a randomly named `.partial` file
/// created with `O_EXCL` next to `dest` and is renamed over `dest` on
/// success (mode 0644).  Creates parent directories as needed.  On failure
/// the partial file is removed and `dest` is left as it was.
pub fn download_to_limited(url: &str, dest: &Path, limit: u64) -> Result<(), FetchError> {
    use std::os::unix::fs::PermissionsExt;
    debug!("fetch: GET {} -> {} (at most {} bytes)", url, dest.display(), limit);

    let parent: PathBuf = match dest.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    fs::create_dir_all(&parent).map_err(FetchError::from)?;
    let base = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| FetchError::BadUrl(format!("no file name in {}", dest.display())))?;

    let resp = request("GET", url)?;
    refuse_announced_size(&resp, url, limit)?;
    let mut reader = resp.into_reader().take(limit.saturating_add(1));

    // Dropping `tmp` on any early return removes the partial file.
    let mut tmp = tempfile::Builder::new()
        .prefix(&format!(".{base}."))
        .suffix(".partial")
        .tempfile_in(&parent)
        .map_err(FetchError::from)?;
    let mut written: u64 = 0;
    let mut buf = [0u8; 65536];
    loop {
        let n = reader.read(&mut buf).map_err(FetchError::from)?;
        if n == 0 {
            break;
        }
        written += n as u64;
        if written > limit {
            return Err(FetchError::TooLarge { url: url.to_owned(), limit });
        }
        tmp.write_all(&buf[..n]).map_err(FetchError::from)?;
    }
    tmp.flush().map_err(FetchError::from)?;
    tmp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o644))
        .map_err(FetchError::from)?;
    tmp.persist(dest).map_err(|e| FetchError::from(e.error))?;
    Ok(())
}

/// [`download_to_limited`] with the package size limit ([`MAX_PACKAGE_BYTES`]).
pub fn download_to(url: &str, dest: &Path) -> Result<(), FetchError> {
    download_to_limited(url, dest, MAX_PACKAGE_BYTES)
}

/// HEAD request.  Returns the parsed Content-Length if present.
pub fn head_content_length(url: &str) -> Result<Option<u64>, FetchError> {
    debug!("fetch: HEAD {}", url);
    let resp = request("HEAD", url)?;
    Ok(content_length(&resp))
}

/// Try a list of mirror URLs in order, appending `path` to each, with a
/// size limit.  Returns the body from the first mirror that succeeds.
/// Logs a warning for each failed mirror.
/// Returns `FetchError::NoMirrors` if every mirror fails.
pub fn download_via_mirrors_limited(
    mirrors: &[String],
    path: &str,
    limit: u64,
) -> Result<Vec<u8>, FetchError> {
    if mirrors.is_empty() {
        return Err(FetchError::NoMirrors);
    }
    for mirror in mirrors {
        let url = join_mirror(mirror, path);
        match download_limited(&url, limit) {
            Ok(bytes) => return Ok(bytes),
            Err(e) => {
                warn!("mirror {} failed: {}", url, e);
            }
        }
    }
    Err(FetchError::NoMirrors)
}

/// [`download_via_mirrors_limited`] with the package size limit.
pub fn download_via_mirrors(mirrors: &[String], path: &str) -> Result<Vec<u8>, FetchError> {
    download_via_mirrors_limited(mirrors, path, MAX_PACKAGE_BYTES)
}

/// Like [`download_via_mirrors_limited`] but writes to `dest` (atomic).
pub fn download_via_mirrors_to_limited(
    mirrors: &[String],
    path: &str,
    dest: &Path,
    limit: u64,
) -> Result<(), FetchError> {
    if mirrors.is_empty() {
        return Err(FetchError::NoMirrors);
    }
    for mirror in mirrors {
        let url = join_mirror(mirror, path);
        match download_to_limited(&url, dest, limit) {
            Ok(()) => return Ok(()),
            Err(e) => {
                warn!("mirror {} failed: {}", url, e);
            }
        }
    }
    Err(FetchError::NoMirrors)
}

/// [`download_via_mirrors_to_limited`] with the package size limit.
pub fn download_via_mirrors_to(
    mirrors: &[String],
    path: &str,
    dest: &Path,
) -> Result<(), FetchError> {
    download_via_mirrors_to_limited(mirrors, path, dest, MAX_PACKAGE_BYTES)
}

/// Join a mirror base URL and a relative path, inserting exactly one `/`
/// between them and tolerating a separator on either side (e.g.
/// `"https://m"` + `"INDEX.zst"`, `"https://m/"` + `"INDEX.zst"`,
/// `"https://m"` + `"/INDEX.zst"`, `"https://m/"` + `"/INDEX.zst"` all
/// produce `"https://m/INDEX.zst"`).
#[inline]
pub fn join_mirror(mirror: &str, path: &str) -> String {
    let m = mirror.trim_end_matches('/');
    let p = path.trim_start_matches('/');
    format!("{m}/{p}")
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::thread;

    // ── Tiny one-shot HTTP server helpers ────────────────────────────────────

    /// Bind a listener on 127.0.0.1:0.  Returns (listener, port).
    fn bind_local() -> (TcpListener, u16) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("local_addr").port();
        (listener, port)
    }

    /// Serve exactly one HTTP/1.0 response then close.
    /// `response_bytes` must be a fully-formed HTTP response (status line +
    /// headers + blank line + body).
    fn serve_once(listener: TcpListener, response_bytes: Vec<u8>) {
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                // Drain request (we don't inspect it).
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(&response_bytes);
                // Drop → close → EOF to client.
            }
        });
    }

    fn ok_response(body: &[u8]) -> Vec<u8> {
        let mut r = format!(
            "HTTP/1.0 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\n\r\n",
            body.len()
        )
        .into_bytes();
        r.extend_from_slice(body);
        r
    }

    fn not_found_response() -> Vec<u8> {
        b"HTTP/1.0 404 Not Found\r\nContent-Length: 9\r\n\r\nnot found".to_vec()
    }

    fn head_response(content_length: u64) -> Vec<u8> {
        format!(
            "HTTP/1.0 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\n\r\n",
            content_length
        )
        .into_bytes()
    }

    // ── download: 200 ────────────────────────────────────────────────────────

    #[test]
    fn test_download_200() {
        let (listener, port) = bind_local();
        let body = b"hello jpkg";
        serve_once(listener, ok_response(body));

        let url = format!("http://127.0.0.1:{}/", port);
        let result = download(&url).expect("download should succeed");
        assert_eq!(result, body);
    }

    // ── download: 404 → FetchError::Http ────────────────────────────────────

    #[test]
    fn test_download_404() {
        let (listener, port) = bind_local();
        serve_once(listener, not_found_response());

        let url = format!("http://127.0.0.1:{}/missing", port);
        match download(&url) {
            Err(FetchError::Http { status, .. }) => assert_eq!(status, 404),
            other => panic!("expected FetchError::Http(404), got {:?}", other),
        }
    }

    // ── download_to: atomic write + cleanup on mid-body drop ─────────────────

    #[test]
    fn test_download_to_atomic_success() {
        let (listener, port) = bind_local();
        let body = b"atomic content";
        serve_once(listener, ok_response(body));

        let dir = tempfile::tempdir().expect("tempdir");
        let dest: PathBuf = dir.path().join("out.bin");
        let url = format!("http://127.0.0.1:{}/file", port);

        download_to(&url, &dest).expect("download_to should succeed");

        let written = fs::read(&dest).expect("dest should exist after success");
        assert_eq!(written, body);

        // .partial must not remain.
        let mut partial = dest.as_os_str().to_os_string();
        partial.push(".partial");
        assert!(
            !Path::new(&partial).exists(),
            ".partial file should be cleaned up"
        );
    }

    #[test]
    fn test_download_to_cleans_partial_on_connection_drop() {
        // Send a response that is cut off mid-body (no content-length,
        // connection drops while body is still being written).
        // We advertise Content-Length: 10000 but only send 5 bytes before
        // closing the socket — ureq will surface an IO error.
        let (listener, port) = bind_local();
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                // Lie about content-length, then drop before sending the full body.
                let partial_resp = b"HTTP/1.0 200 OK\r\nContent-Length: 10000\r\n\r\nhello";
                let _ = stream.write_all(partial_resp);
                // Drop `stream` → connection closes prematurely.
            }
        });

        let dir = tempfile::tempdir().expect("tempdir");
        let dest: PathBuf = dir.path().join("truncated.bin");
        let url = format!("http://127.0.0.1:{}/truncated", port);

        // This SHOULD fail (connection drop mid-body).
        let result = download_to(&url, &dest);
        // dest must not exist.
        assert!(
            !dest.exists(),
            "dest must be absent when download_to fails: {:?}",
            result
        );
        // .partial must not remain.
        let mut partial_path = dest.as_os_str().to_os_string();
        partial_path.push(".partial");
        assert!(
            !Path::new(&partial_path).exists(),
            ".partial must be cleaned up on failure"
        );
    }

    // ── download_via_mirrors: first 404, second 200 ──────────────────────────

    #[test]
    fn test_download_via_mirrors_fallback() {
        // Mirror 1: 404
        let (listener1, port1) = bind_local();
        serve_once(listener1, not_found_response());

        // Mirror 2: 200
        let (listener2, port2) = bind_local();
        let body = b"from mirror 2";
        serve_once(listener2, ok_response(body));

        let mirrors = vec![
            format!("http://127.0.0.1:{}", port1),
            format!("http://127.0.0.1:{}", port2),
        ];
        let result = download_via_mirrors(&mirrors, "/pkg.tar.zst")
            .expect("should succeed via second mirror");
        assert_eq!(result, body);
    }

    #[test]
    fn test_download_via_mirrors_all_fail() {
        let (listener1, port1) = bind_local();
        serve_once(listener1, not_found_response());

        let (listener2, port2) = bind_local();
        serve_once(listener2, not_found_response());

        let mirrors = vec![
            format!("http://127.0.0.1:{}", port1),
            format!("http://127.0.0.1:{}", port2),
        ];
        match download_via_mirrors(&mirrors, "/pkg.tar.zst") {
            Err(FetchError::NoMirrors) => {}
            other => panic!("expected NoMirrors, got {:?}", other),
        }
    }

    // ── head_content_length ───────────────────────────────────────────────────

    #[test]
    fn test_head_content_length() {
        let (listener, port) = bind_local();
        serve_once(listener, head_response(42));

        let url = format!("http://127.0.0.1:{}/index.zst", port);
        let len = head_content_length(&url).expect("head should succeed");
        assert_eq!(len, Some(42));
    }

    // ── Network tests (skipped unless JPKG_FETCH_TESTS=1) ────────────────────

    #[test]
    fn test_download_network_real() {
        if std::env::var("JPKG_FETCH_TESTS").as_deref() != Ok("1") {
            eprintln!("skipped (set JPKG_FETCH_TESTS=1 to run)");
            return;
        }
        // Hit a reliable public endpoint; body must be non-empty.
        let bytes = download("https://httpbin.org/get").expect("network GET");
        assert!(!bytes.is_empty());
    }

    // ── Transport policy ─────────────────────────────────────────────────────

    #[test]
    fn policy_accepts_https_and_loopback_http_only() {
        for ok in [
            "https://example.org/x",
            "http://127.0.0.1:8080/x",
            "http://127.8.9.10/x",
            "http://[::1]:9/x",
            "http://localhost/x",
            "http://LOCALHOST:1/x",
        ] {
            assert!(check_url_with(ok, false).is_ok(), "{ok}");
        }
        for refused in [
            "http://example.org/x",
            "http://localhost.example.org/x",
            "http://127.0.0.1.example.org/x",
            "http://10.0.0.1/x",
            "http://[::2]/x",
            "ftp://example.org/x",
            "file:///etc/passwd",
        ] {
            assert!(
                matches!(check_url_with(refused, false), Err(FetchError::Insecure(_)) | Err(FetchError::BadUrl(_))),
                "{refused} must be refused"
            );
        }
        assert!(matches!(check_url_with("http://example.org/x", false), Err(FetchError::Insecure(_))));
        assert!(matches!(check_url_with("", false), Err(FetchError::BadUrl(_))));
        assert!(matches!(check_url_with("not a url", false), Err(FetchError::BadUrl(_))));
        // JPKG_ALLOW_HTTP=1 opens plain http, nothing else.
        assert!(check_url_with("http://example.org/x", true).is_ok());
        assert!(check_url_with("ftp://example.org/x", true).is_err());
    }

    #[test]
    fn redirect_policy_never_leaves_https() {
        let u = |s: &str| Url::parse(s).unwrap();
        assert!(check_redirect(&u("https://a.example/x"), &u("https://b.example/y"), false).is_ok());
        for allow_http in [false, true] {
            assert!(matches!(
                check_redirect(&u("https://a.example/x"), &u("http://a.example/x"), allow_http),
                Err(FetchError::Insecure(_))
            ));
            assert!(matches!(
                check_redirect(&u("https://a.example/x"), &u("http://127.0.0.1/x"), allow_http),
                Err(FetchError::Insecure(_))
            ));
        }
        assert!(check_redirect(&u("http://127.0.0.1/x"), &u("http://127.0.0.1:81/y"), false).is_ok());
        assert!(check_redirect(&u("http://127.0.0.1/x"), &u("https://a.example/y"), false).is_ok());
        assert!(matches!(
            check_redirect(&u("http://127.0.0.1/x"), &u("http://a.example/y"), false),
            Err(FetchError::Insecure(_))
        ));
        assert!(check_redirect(&u("http://127.0.0.1/x"), &u("http://a.example/y"), true).is_ok());
    }

    #[test]
    fn plain_http_to_a_remote_host_is_refused_before_any_connection() {
        match download("http://example.invalid/INDEX.zst") {
            Err(FetchError::Insecure(msg)) => assert!(msg.contains("JPKG_ALLOW_HTTP"), "{msg}"),
            other => panic!("expected Insecure, got {other:?}"),
        }
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("x.jpkg");
        assert!(matches!(
            download_to("http://example.invalid/x.jpkg", &dest),
            Err(FetchError::Insecure(_))
        ));
        assert!(!dest.exists());
        assert!(matches!(head_content_length("ftp://example.invalid/x"), Err(FetchError::Insecure(_))));
    }

    fn redirect_response(location: &str) -> Vec<u8> {
        format!("HTTP/1.0 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\n\r\n").into_bytes()
    }

    #[test]
    fn redirect_between_loopback_servers_is_followed() {
        let (target, target_port) = bind_local();
        serve_once(target, ok_response(b"after redirect"));
        let (first, first_port) = bind_local();
        serve_once(first, redirect_response(&format!("http://127.0.0.1:{target_port}/real")));
        let body = download(&format!("http://127.0.0.1:{first_port}/start")).expect("redirect followed");
        assert_eq!(body, b"after redirect");
    }

    #[test]
    fn relative_redirect_is_resolved_against_the_current_url() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            for (i, stream) in listener.incoming().take(2).enumerate() {
                let Ok(mut stream) = stream else { continue };
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                if i == 0 {
                    let _ = stream.write_all(&redirect_response("/moved/here"));
                } else {
                    assert!(req.starts_with("GET /moved/here "), "{req}");
                    let _ = stream.write_all(&ok_response(b"relative ok"));
                }
            }
        });
        let body = download(&format!("http://127.0.0.1:{port}/a/b")).unwrap();
        assert_eq!(body, b"relative ok");
    }

    #[test]
    fn redirect_from_loopback_to_remote_http_is_refused() {
        let (first, port) = bind_local();
        serve_once(first, redirect_response("http://example.invalid/evil"));
        match download(&format!("http://127.0.0.1:{port}/start")) {
            Err(FetchError::Insecure(msg)) => assert!(msg.contains("example.invalid"), "{msg}"),
            other => panic!("expected Insecure, got {other:?}"),
        }
    }

    #[test]
    fn redirect_loop_stops_at_the_limit() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = hits.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let _ = stream.write_all(&redirect_response("/again"));
            }
        });
        match download(&format!("http://127.0.0.1:{port}/start")) {
            Err(FetchError::Transport(msg)) => assert!(msg.contains("redirects"), "{msg}"),
            other => panic!("expected a redirect-limit error, got {other:?}"),
        }
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), MAX_REDIRECTS + 1);
    }

    // ── Size limits ──────────────────────────────────────────────────────────

    #[test]
    fn announced_size_over_the_limit_is_refused() {
        let (listener, port) = bind_local();
        serve_once(listener, ok_response(&[b'x'; 65]));
        let url = format!("http://127.0.0.1:{port}/INDEX.zst.sig");
        match download_limited(&url, MAX_SIGNATURE_BYTES) {
            Err(FetchError::TooLarge { limit, .. }) => assert_eq!(limit, 64),
            other => panic!("expected TooLarge, got {other:?}"),
        }
    }

    #[test]
    fn body_at_the_limit_is_accepted() {
        let (listener, port) = bind_local();
        serve_once(listener, ok_response(&[b'x'; 64]));
        let body = download_limited(&format!("http://127.0.0.1:{port}/sig"), 64).unwrap();
        assert_eq!(body.len(), 64);
    }

    /// A body with no Content-Length that just keeps coming.
    fn endless_response() -> Vec<u8> {
        let mut r = b"HTTP/1.0 200 OK\r\n\r\n".to_vec();
        r.extend(std::iter::repeat(b'z').take(300_000));
        r
    }

    #[test]
    fn unannounced_body_is_cut_at_the_limit() {
        let (listener, port) = bind_local();
        serve_once(listener, endless_response());
        match download_limited(&format!("http://127.0.0.1:{port}/big"), 1000) {
            Err(FetchError::TooLarge { limit, .. }) => assert_eq!(limit, 1000),
            other => panic!("expected TooLarge, got {:?}", other.map(|b| b.len())),
        }
    }

    #[test]
    fn oversized_download_to_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("pkg.jpkg");
        fs::write(&dest, b"previous good copy").unwrap();
        let (listener, port) = bind_local();
        serve_once(listener, endless_response());
        let r = download_to_limited(&format!("http://127.0.0.1:{port}/big"), &dest, 100_000);
        assert!(matches!(r, Err(FetchError::TooLarge { .. })), "{r:?}");
        assert_eq!(fs::read(&dest).unwrap(), b"previous good copy");
        let names: Vec<_> = fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names.len(), 1, "partial file left behind: {names:?}");
    }

    #[test]
    fn download_to_does_not_write_through_a_planted_partial_link() {
        // 2.2.13 wrote to the fixed name <dest>.partial with File::create,
        // which follows a symlink planted there.
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("pkg.jpkg");
        let victim = dir.path().join("victim");
        fs::write(&victim, b"untouched").unwrap();
        let mut planted = dest.as_os_str().to_os_string();
        planted.push(".partial");
        std::os::unix::fs::symlink(&victim, &planted).unwrap();

        let (listener, port) = bind_local();
        serve_once(listener, ok_response(b"package bytes"));
        download_to(&format!("http://127.0.0.1:{port}/pkg.jpkg"), &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"package bytes");
        assert_eq!(fs::read(&victim).unwrap(), b"untouched");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&dest).unwrap().permissions().mode() & 0o777, 0o644);
    }

    // ── TLS trust ────────────────────────────────────────────────────────────

    fn spki_hash(a: &TrustAnchor<'_>) -> String {
        sha256_hex(a.subject_public_key_info.as_ref())
    }

    const G1_SPKI: &str = "cab0f2c8bbee0c4808d7842ca2a84b9c4c61d564f3b3db2d34c9b82b7d38530d";
    const G4_SPKI: &str = "0473e8b37badb625a49df264e42bf8acd87c02d469c81d595a3fa9b48eba8a48";

    #[test]
    fn fallback_is_the_112_root_set_without_the_distrusted_roots() {
        // The crate still ships emSign Root CA - G1 (this also pins the
        // hashing convention the denylist relies on) and has no G4.
        let upstream: Vec<String> = webpki_roots::TLS_SERVER_ROOTS.iter().map(spki_hash).collect();
        assert_eq!(upstream.iter().filter(|h| *h == G1_SPKI).count(), 1);
        assert!(!upstream.iter().any(|h| h == G4_SPKI));

        let roots = fallback_roots();
        assert_eq!(roots.len(), FALLBACK_ROOT_COUNT);
        assert_eq!(roots.len(), 112);
        let hashes: Vec<String> = roots.iter().map(spki_hash).collect();
        for d in DISTRUSTED_ROOTS {
            assert!(!hashes.iter().any(|h| h == d.spki_sha256), "{} is in the fallback", d.name);
        }
        assert_eq!(hashes.iter().filter(|h| *h == G4_SPKI).count(), 1, "DigiCert Trusted Root G4");
        let mut unique = hashes.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), hashes.len(), "duplicate anchors in the fallback");
    }

    #[test]
    fn embedded_g4_is_the_certificate_the_bundle_ships() {
        let der = CertificateDer::from_pem_slice(DIGICERT_TRUSTED_ROOT_G4_PEM.as_bytes()).unwrap();
        assert_eq!(
            sha256_hex(der.as_ref()),
            "552f7bdcf1a7af9e6ce672017f4f12abf77240c78e761ac203d1d9d20ac89988"
        );
    }

    #[test]
    fn missing_or_implausible_host_bundle_gives_the_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let (store, desc) = root_store_from(&dir.path().join("absent.crt"));
        assert_eq!(store.roots.len(), 112);
        assert!(desc.starts_with("compiled-in fallback (112 roots; "), "{desc}");

        // One valid certificate: parses, but is not a usable bundle.
        let one = dir.path().join("one.crt");
        fs::write(&one, DIGICERT_TRUSTED_ROOT_G4_PEM).unwrap();
        let (roots, report) = host_roots(&one).unwrap();
        assert_eq!((roots.len(), report.roots, report.skipped), (1, 1, 0));
        let (store, desc) = root_store_from(&one);
        assert_eq!(store.roots.len(), 112);
        assert!(desc.contains("yields 1 roots"), "{desc}");

        // Truncated in the middle of a certificate, empty, garbage, a directory.
        let cut = dir.path().join("cut.crt");
        fs::write(&cut, &DIGICERT_TRUSTED_ROOT_G4_PEM[..400]).unwrap();
        assert_eq!(root_store_from(&cut).0.roots.len(), 112);
        let empty = dir.path().join("empty.crt");
        fs::write(&empty, b"").unwrap();
        assert_eq!(root_store_from(&empty).0.roots.len(), 112);
        let garbage = dir.path().join("garbage.crt");
        fs::write(&garbage, [0xffu8; 4096]).unwrap();
        assert_eq!(root_store_from(&garbage).0.roots.len(), 112);
        assert!(host_roots(dir.path()).is_err());
        assert_eq!(root_store_from(dir.path()).0.roots.len(), 112);
    }

    /// emSign Root CA - G1 (certificate SHA-256 40f6af03...0367), from
    /// curl.se cacert-2026-12-03.pem: a distrusted root for the denylist
    /// tests, which must not depend on a bundle outside the crate.
    const EMSIGN_ROOT_CA_G1_PEM: &str = "\
-----BEGIN CERTIFICATE-----\n\
MIIDlDCCAnygAwIBAgIKMfXkYgxsWO3W2DANBgkqhkiG9w0BAQsFADBnMQswCQYDVQQGEwJJTjET\n\
MBEGA1UECxMKZW1TaWduIFBLSTElMCMGA1UEChMcZU11ZGhyYSBUZWNobm9sb2dpZXMgTGltaXRl\n\
ZDEcMBoGA1UEAxMTZW1TaWduIFJvb3QgQ0EgLSBHMTAeFw0xODAyMTgxODMwMDBaFw00MzAyMTgx\n\
ODMwMDBaMGcxCzAJBgNVBAYTAklOMRMwEQYDVQQLEwplbVNpZ24gUEtJMSUwIwYDVQQKExxlTXVk\n\
aHJhIFRlY2hub2xvZ2llcyBMaW1pdGVkMRwwGgYDVQQDExNlbVNpZ24gUm9vdCBDQSAtIEcxMIIB\n\
IjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAk0u76WaK7p1b1TST0Bsew+eeuGQzf2N4aLTN\n\
LnF115sgxk0pvLZoYIr3IZpWNVrzdr3YzZr/k1ZLpVkGoZM0Kd0WNHVO8oG0x5ZOrRkVUkr+PHB1\n\
cM2vK6sVmjM8qrOLqs1D/fXqcP/tzxE7lM5OMhbTI0Aqd7OvPAEsbO2ZLIvZTmmYsvePQbAyeGHW\n\
DV/D+qJAkh1cF+ZwPjXnorfCYuKrpDhMtTk1b+oDafo6VGiFbdbyL0NVHpENDtjVaqSW0RM8LHhQ\n\
6DqS0hdW5TUaQBw+jSztOd9C4INBdN+jzcKGYEho42kLVACL5HZpIQ15TjQIXhTCzLG3rdd8cIrH\n\
hQIDAQABo0IwQDAdBgNVHQ4EFgQU++8Nhp6w492pufEhF38+/PB3KxowDgYDVR0PAQH/BAQDAgEG\n\
MA8GA1UdEwEB/wQFMAMBAf8wDQYJKoZIhvcNAQELBQADggEBAFn/8oz1h31xPaOfG1vR2vjTnGs2\n\
vZupYeveFix0PZ7mddrXuqe8QhfnPZHr5X3dPpzxz5KsbEjMwiI/aTvFthUvozXGaCocV685743Q\n\
NcMYDHsAVhzNixl03r4PEuDQqqE/AjSxcM6dGNYIAwlG7mDgfrbESQRRfXBgvKqy/3lyeqYdPV8q\n\
+Mri/Tm3R7nrft8EI6/6nAYH6ftjk4BAtcZsCjEozgyfz7MjNYBBjWzEN3uBL4ChQEKF6dk4jeih\n\
U80Bv2noWgbyRQuQ+q7hv53yrlc8pa6yVvSLZUDp/TGBLPQ5Cdjua6e0ph0VpZj3AYHYhX3zUVxx\n\
iN66zB+Afko=\n\
-----END CERTIFICATE-----\n";

    /// The same certificate with one bit of its signature flipped: another
    /// certificate (other SHA-256) for the same key, as a re-issue or
    /// cross-signature would be.  Parsing does not check the signature.
    fn g1_variant_pem() -> String {
        use base64::Engine as _;
        let der = CertificateDer::from_pem_slice(EMSIGN_ROOT_CA_G1_PEM.as_bytes()).unwrap();
        let mut bytes = der.as_ref().to_vec();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let mut pem = String::from("-----BEGIN CERTIFICATE-----\n");
        for chunk in b64.as_bytes().chunks(64) {
            pem.push_str(std::str::from_utf8(chunk).unwrap());
            pem.push('\n');
        }
        pem.push_str("-----END CERTIFICATE-----\n");
        pem
    }

    #[test]
    fn a_distrusted_root_is_dropped_from_a_host_bundle_whichever_certificate_carries_its_key() {
        let g1 = CertificateDer::from_pem_slice(EMSIGN_ROOT_CA_G1_PEM.as_bytes()).unwrap();
        assert_eq!(sha256_hex(g1.as_ref()), DISTRUSTED_ROOTS[0].cert_sha256);
        let variant = g1_variant_pem();
        let v = CertificateDer::from_pem_slice(variant.as_bytes()).unwrap();
        assert_ne!(sha256_hex(v.as_ref()), DISTRUSTED_ROOTS[0].cert_sha256);

        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("bundle.crt");
        fs::write(&bundle, format!("{EMSIGN_ROOT_CA_G1_PEM}{variant}{DIGICERT_TRUSTED_ROOT_G4_PEM}")).unwrap();
        let (roots, report) = host_roots(&bundle).unwrap();
        assert_eq!(roots.len(), 1, "only DigiCert Trusted Root G4 is kept: {report:?}");
        assert_eq!(report.distrusted, vec!["emSign Root CA - G1", "emSign Root CA - G1"], "{report:?}");
        assert!(!roots.iter().any(|a| spki_hash(a) == G1_SPKI));
    }

    /// A real Mozilla bundle: JPKG_TEST_CA_BUNDLE, or the copy vendored in
    /// the jonerix tree around this crate.
    fn real_bundle() -> Option<PathBuf> {
        if let Ok(p) = std::env::var("JPKG_TEST_CA_BUNDLE") {
            return Some(PathBuf::from(p));
        }
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../sources/cacert-2026-12-03.pem");
        // A git-lfs pointer is a few hundred bytes of text, not a bundle.
        match fs::metadata(&p) {
            Ok(m) if m.len() > 100_000 => Some(p),
            _ => None,
        }
    }

    #[test]
    fn plausible_host_bundle_is_used_minus_the_distrusted_roots() {
        let Some(bundle) = real_bundle() else {
            eprintln!("skipped (set JPKG_TEST_CA_BUNDLE to curl.se cacert-2026-12-03.pem)");
            return;
        };
        let (roots, report) = host_roots(&bundle).unwrap();
        // Upstream's file has 113 certificates including emSign Root CA - G1;
        // the file the ca-certificates package installs already lacks it.
        assert_eq!(roots.len(), 112, "{report:?}");
        assert!(report.distrusted.len() <= 1, "{report:?}");
        let (store, desc) = root_store_from(&bundle);
        assert_eq!(store.roots.len(), 112);
        assert!(desc.starts_with("host bundle "), "{desc}");
        if !report.distrusted.is_empty() {
            assert!(desc.contains("dropped distrusted: emSign Root CA - G1"), "{desc}");
        }

        // The host bundle and the fallback are the same set of anchors.
        let mut host: Vec<String> = roots.iter().map(spki_hash).collect();
        let mut fallback: Vec<String> = fallback_roots().iter().map(spki_hash).collect();
        host.sort();
        fallback.sort();
        assert_eq!(host, fallback);
        assert!(!host.iter().any(|h| h == G1_SPKI));
    }
}
