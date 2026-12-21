use std::fs;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;

use crate::proto::{CARP_DFLTINTV, CARP_KEY_LEN};

/// The passphrase in the configuration file the package ships. Everyone who
/// has the package knows it, so a configuration that still carries it is
/// refused.
pub const PLACEHOLDER_PASSPHRASE: &str = "change-me";

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MacMode {
    Virtual,
    Interface,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LinkMode {
    Parent,
    MacvlanBridge,
    MacvlanPrivate,
    IpvlanL2,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct VipAddr {
    pub addr: Ipv4Addr,
    pub prefix_len: u8,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Vip6Addr {
    pub addr: Ipv6Addr,
    pub prefix_len: u8,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum BalancingMode {
    None,
    Ip,
    IpStealth,
    IpUnicast,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LoadFilterMode {
    Auto,
    Nft,
    Off,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CarpNodeConfig {
    pub vhid: u8,
    pub advskew: u8,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Config {
    pub interface: String,
    pub link_mode: LinkMode,
    pub link_name: Option<String>,
    pub link_parent: Option<String>,
    pub vhid: u8,
    pub advbase: u8,
    pub advskew: u8,
    pub demote: u8,
    pub preempt: bool,
    pub peer: Option<Ipv4Addr>,
    pub peer6: Option<Ipv6Addr>,
    pub vips: Vec<Ipv4Addr>,
    pub vip_addrs: Vec<VipAddr>,
    pub vip6s: Vec<Ipv6Addr>,
    pub vip6_addrs: Vec<Vip6Addr>,
    pub key: [u8; CARP_KEY_LEN],
    pub manage_vip: bool,
    pub announce: bool,
    pub mac_mode: MacMode,
    pub balancing: BalancingMode,
    pub load_filter: LoadFilterMode,
    pub nodes: Vec<CarpNodeConfig>,
}

impl Config {
    pub fn load(path: &Path) -> io::Result<Self> {
        Self::load_with_warnings(path).map(|(cfg, _)| cfg)
    }

    /// Loads the configuration and also returns what the administrator
    /// should be told about it: a file other users can read, a passphrase
    /// that is not used in full.
    pub fn load_with_warnings(path: &Path) -> io::Result<(Self, Vec<String>)> {
        let raw = fs::read_to_string(path)?;
        let (cfg, mut warnings) = parse_config_with_warnings(&raw)?;
        if let Some(mode) = mode_open_to_others(path) {
            warnings.insert(
                0,
                format!(
                    "the file holds the passphrase and other users can read or change it \
                     (mode {mode:04o}); chmod 600 it"
                ),
            );
        }
        Ok((cfg, warnings))
    }

    pub fn effective_interface(&self) -> &str {
        if self.link_mode == LinkMode::Parent {
            &self.interface
        } else {
            self.link_name.as_deref().unwrap_or(&self.interface)
        }
    }

    pub fn parent_interface(&self) -> &str {
        if self.link_mode == LinkMode::Parent {
            &self.interface
        } else {
            self.link_parent.as_deref().unwrap_or(&self.interface)
        }
    }

    pub fn link_mode_uses_child(&self) -> bool {
        self.link_mode != LinkMode::Parent
    }
}

#[cfg(unix)]
fn mode_open_to_others(path: &Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;

    let mode = fs::metadata(path).ok()?.permissions().mode() & 0o7777;
    (mode & 0o077 != 0).then_some(mode)
}

#[cfg(not(unix))]
fn mode_open_to_others(_path: &Path) -> Option<u32> {
    None
}

pub fn parse_config(raw: &str) -> io::Result<Config> {
    parse_config_with_warnings(raw).map(|(cfg, _)| cfg)
}

pub fn parse_config_with_warnings(raw: &str) -> io::Result<(Config, Vec<String>)> {
    let mut warnings = Vec::new();
    let mut interface = None;
    let mut link_mode = LinkMode::Parent;
    let mut link_name = None;
    let mut link_parent = None;
    let mut vhid = None;
    let mut advbase = CARP_DFLTINTV;
    let mut advskew = 0u8;
    let mut demote = 0u8;
    let mut preempt = false;
    let mut peer = None;
    let mut peer6 = None;
    let mut vips = Vec::new();
    let mut vip_addrs = Vec::new();
    let mut vip6s = Vec::new();
    let mut vip6_addrs = Vec::new();
    let mut passphrase = None;
    let mut manage_vip = true;
    let mut announce = true;
    let mut mac_mode = None;
    let mut balancing = BalancingMode::None;
    let mut load_filter = LoadFilterMode::Auto;
    let mut nodes = Vec::new();

    for (idx, line) in raw.lines().enumerate() {
        // A '#' written straight after the value, without a blank between.
        let cut_at_hash = line
            .split_once('#')
            .is_some_and(|(before, _)| !before.ends_with(char::is_whitespace));
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return invalid(idx, "expected key=value");
        };
        let key = key.trim();
        let value = value.trim();
        match key {
            "interface" => interface = Some(value.to_string()),
            "link_mode" => link_mode = parse_link_mode(idx, value)?,
            "link_name" => link_name = Some(value.to_string()),
            "link_parent" => link_parent = Some(value.to_string()),
            "vhid" => vhid = Some(parse_u8(idx, value)?),
            "advbase" => advbase = parse_u8(idx, value)?,
            "advskew" => advskew = parse_u8(idx, value)?,
            "demote" => demote = parse_u8(idx, value)?,
            "preempt" => preempt = parse_bool(idx, value)?,
            "peer" => peer = Some(parse_ipv4(idx, value)?),
            "peer6" => peer6 = Some(parse_ipv6(idx, value)?),
            "vip" => {
                add_vip(
                    idx,
                    value,
                    &mut vips,
                    &mut vip_addrs,
                    &mut vip6s,
                    &mut vip6_addrs,
                )?;
            }
            "vip4" => {
                let vip = parse_vip4(idx, value)?;
                vips.push(vip.addr);
                vip_addrs.push(vip);
            }
            "vip6" => {
                let vip = parse_vip6(idx, value)?;
                vip6s.push(vip.addr);
                vip6_addrs.push(vip);
            }
            "passphrase" => {
                passphrase = Some(check_passphrase(idx, value, cut_at_hash, &mut warnings)?)
            }
            "manage_vip" => manage_vip = parse_bool(idx, value)?,
            "announce" => announce = parse_bool(idx, value)?,
            "mac" | "mac_mode" => mac_mode = Some((idx, parse_mac_mode(idx, value)?)),
            "balancing" => balancing = parse_balancing_mode(idx, value)?,
            "load_filter" | "dataplane" => load_filter = parse_load_filter_mode(idx, value)?,
            "carpnode" | "node" => nodes.push(parse_carpnode(idx, value)?),
            _ => return invalid(idx, "unknown key"),
        }
    }

    let interface = interface
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing interface"))?;
    if nodes.is_empty() {
        let vhid =
            vhid.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing vhid"))?;
        nodes.push(CarpNodeConfig { vhid, advskew });
    }
    validate_carpnodes(&nodes)?;
    if nodes.len() > 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{} carpnode lines: several virtual hosts on one interface serve load balancing, \
                 which is not supported in this version; configure one vhid",
                nodes.len()
            ),
        ));
    }
    let primary = nodes[0];
    let vhid = primary.vhid;
    let advskew = primary.advskew;
    if link_mode != LinkMode::Parent && link_name.is_none() {
        link_name = Some(format!("jcarp{vhid}"));
    }
    // An ipvlan link has the MAC of its parent, and the kernel refuses to
    // change it (EOPNOTSUPP), so the virtual MAC cannot go there.
    let mac_mode = match (link_mode, mac_mode) {
        (LinkMode::IpvlanL2, Some((idx, MacMode::Virtual))) => {
            return invalid(
                idx,
                "mac=virtual cannot be used with link_mode=ipvlan-l2: an ipvlan link keeps \
                 the MAC of its parent and cannot take the CARP virtual MAC; use \
                 mac=interface, or link_mode=macvlan-bridge for the virtual MAC",
            );
        }
        (LinkMode::IpvlanL2, None) => MacMode::Interface,
        (_, Some((_, mode))) => mode,
        (_, None) => MacMode::Virtual,
    };
    if vips.is_empty() && vip6s.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "at least one vip is required",
        ));
    }
    let passphrase = passphrase
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing passphrase"))?;

    let config = Config {
        interface,
        link_mode,
        link_name,
        link_parent,
        vhid,
        advbase,
        advskew,
        demote,
        preempt,
        peer,
        peer6,
        vips,
        vip_addrs,
        vip6s,
        vip6_addrs,
        key: crate::proto::passphrase_to_key(&passphrase),
        manage_vip,
        announce,
        mac_mode,
        balancing,
        load_filter,
        nodes,
    };
    Ok((config, warnings))
}

/// OpenBSD's ifconfig copies the passphrase into a 20-byte buffer that keeps
/// a final NUL, so 19 bytes of it take part in the key.
const PASSPHRASE_BYTES_USED: usize = CARP_KEY_LEN - 1;

fn check_passphrase(
    line: usize,
    value: &str,
    cut_at_hash: bool,
    warnings: &mut Vec<String>,
) -> io::Result<String> {
    // Quotes are kept as part of the value, but quoting does not make the
    // placeholder or an empty passphrase any better.
    let quoted = unquoted(value);
    let bare = quoted.unwrap_or(value).trim();
    if bare.is_empty() {
        return invalid(line, "passphrase is empty");
    }
    if bare.eq_ignore_ascii_case(PLACEHOLDER_PASSPHRASE) {
        return invalid(
            line,
            "passphrase is still the placeholder 'change-me' of the default configuration; \
             set a passphrase of your own, the same on every node",
        );
    }
    if quoted.is_some() {
        warnings.push(format!(
            "line {}: the quotes around the passphrase are part of it, since jcarp does not \
             remove quotes; leave them out unless every node has them too",
            line + 1
        ));
    }
    if cut_at_hash {
        // "passphrase=se#cret" and "passphrase=secret # note" both end the
        // value at the '#'; the first may not be what was meant.
        warnings.push(format!(
            "line {}: the passphrase ends at the '#', which starts a comment anywhere on a \
             line; if the '#' was meant as part of it, choose a passphrase without one",
            line + 1
        ));
    }
    if value.len() > PASSPHRASE_BYTES_USED {
        warnings.push(format!(
            "line {}: the passphrase is {} bytes long and only the first {} bytes are used, \
             as with OpenBSD's ifconfig",
            line + 1,
            value.len(),
            PASSPHRASE_BYTES_USED
        ));
    }
    Ok(value.to_string())
}

/// The value inside one pair of matching quotes, if it has them.
fn unquoted(value: &str) -> Option<&str> {
    ['"', '\'']
        .into_iter()
        .find_map(|q| value.strip_prefix(q).and_then(|rest| rest.strip_suffix(q)))
}

fn parse_u8(line: usize, value: &str) -> io::Result<u8> {
    value.parse::<u8>().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("line {}: expected integer 0..255", line + 1),
        )
    })
}

fn parse_bool(line: usize, value: &str) -> io::Result<bool> {
    match value {
        "true" | "yes" | "1" => Ok(true),
        "false" | "no" | "0" => Ok(false),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("line {}: expected true/false", line + 1),
        )),
    }
}

fn parse_ipv4(line: usize, value: &str) -> io::Result<Ipv4Addr> {
    value.parse::<Ipv4Addr>().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("line {}: expected IPv4 address", line + 1),
        )
    })
}

fn add_vip(
    line: usize,
    value: &str,
    vips: &mut Vec<Ipv4Addr>,
    vip_addrs: &mut Vec<VipAddr>,
    vip6s: &mut Vec<Ipv6Addr>,
    vip6_addrs: &mut Vec<Vip6Addr>,
) -> io::Result<()> {
    let (addr, prefix) = value.split_once('/').unwrap_or((value, ""));
    match addr.parse::<IpAddr>() {
        Ok(IpAddr::V4(_)) => {
            let vip = parse_vip4(line, value)?;
            vips.push(vip.addr);
            vip_addrs.push(vip);
            Ok(())
        }
        Ok(IpAddr::V6(_)) => {
            let vip = parse_vip6(line, value)?;
            vip6s.push(vip.addr);
            vip6_addrs.push(vip);
            Ok(())
        }
        Err(_) if !prefix.is_empty() => parse_ipv4(line, addr).map(|_| ()),
        Err(_) => invalid(line, "expected IPv4 or IPv6 address"),
    }
}

fn parse_vip4(line: usize, value: &str) -> io::Result<VipAddr> {
    let (addr, prefix_len) = match value.split_once('/') {
        Some((addr, prefix)) => (parse_ipv4(line, addr)?, parse_prefix_len(line, prefix, 32)?),
        None => (parse_ipv4(line, value)?, 32),
    };
    Ok(VipAddr { addr, prefix_len })
}

fn parse_vip6(line: usize, value: &str) -> io::Result<Vip6Addr> {
    let (addr, prefix_len) = match value.rsplit_once('/') {
        Some((addr, prefix)) => (
            parse_ipv6(line, addr)?,
            parse_prefix_len(line, prefix, 128)?,
        ),
        None => (parse_ipv6(line, value)?, 128),
    };
    Ok(Vip6Addr { addr, prefix_len })
}

fn parse_prefix_len(line: usize, value: &str, max: u8) -> io::Result<u8> {
    let prefix = parse_u8(line, value)?;
    if prefix > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("line {}: expected prefix length 0..{max}", line + 1),
        ));
    }
    Ok(prefix)
}

fn parse_ipv6(line: usize, value: &str) -> io::Result<Ipv6Addr> {
    value.parse::<Ipv6Addr>().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("line {}: expected IPv6 address", line + 1),
        )
    })
}

fn parse_mac_mode(line: usize, value: &str) -> io::Result<MacMode> {
    match value {
        "virtual" => Ok(MacMode::Virtual),
        "interface" | "real" => Ok(MacMode::Interface),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("line {}: expected mac=virtual or mac=interface", line + 1),
        )),
    }
}

fn parse_link_mode(line: usize, value: &str) -> io::Result<LinkMode> {
    match value {
        "parent" => Ok(LinkMode::Parent),
        "macvlan-bridge" => Ok(LinkMode::MacvlanBridge),
        "macvlan-private" => Ok(LinkMode::MacvlanPrivate),
        "ipvlan-l2" => Ok(LinkMode::IpvlanL2),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "line {}: expected link_mode=parent|macvlan-bridge|macvlan-private|ipvlan-l2",
                line + 1
            ),
        )),
    }
}

fn parse_balancing_mode(line: usize, value: &str) -> io::Result<BalancingMode> {
    match value {
        "none" | "off" => Ok(BalancingMode::None),
        // OpenBSD's modes. The daemon has the control plane for them, but
        // the packet filter rule that would drop the flows of the other
        // nodes is not one the firewall accepts, so they are refused here
        // and never reach the daemon.
        "ip" | "ip-stealth" | "ip-unicast" => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "line {}: balancing={value}: load balancing is not supported in this version, \
                 only failover; remove the line or set balancing=none",
                line + 1
            ),
        )),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("line {}: expected balancing=none", line + 1),
        )),
    }
}

fn parse_load_filter_mode(line: usize, value: &str) -> io::Result<LoadFilterMode> {
    match value {
        "auto" => Ok(LoadFilterMode::Auto),
        "nft" | "stormwall" => Ok(LoadFilterMode::Nft),
        "off" | "none" => Ok(LoadFilterMode::Off),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("line {}: expected load_filter=auto|nft|off", line + 1),
        )),
    }
}

fn parse_carpnode(line: usize, value: &str) -> io::Result<CarpNodeConfig> {
    let Some((vhid, advskew)) = value.split_once(':') else {
        return invalid(line, "expected carpnode=vhid:advskew");
    };
    Ok(CarpNodeConfig {
        vhid: parse_u8(line, vhid)?,
        advskew: parse_u8(line, advskew)?,
    })
}

fn validate_carpnodes(nodes: &[CarpNodeConfig]) -> io::Result<()> {
    if nodes.len() > 32 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "CARP supports at most 32 carpnodes",
        ));
    }
    let mut seen = [false; 256];
    for node in nodes {
        if node.vhid == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "vhid must be 1..255",
            ));
        }
        if seen[node.vhid as usize] {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "duplicate carpnodes vhid",
            ));
        }
        seen[node.vhid as usize] = true;
    }
    Ok(())
}

fn invalid<T>(line: usize, msg: &str) -> io::Result<T> {
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("line {}: {msg}", line + 1),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default_shape() {
        let cfg = parse_config(
            "interface=eth1\nvhid=7\nadvbase=1\nadvskew=100\ndemote=0\npreempt=true\npeer=224.0.0.18\nvip=192.168.1.1\npassphrase=test\n",
        )
        .unwrap();
        assert_eq!(cfg.interface, "eth1");
        assert_eq!(cfg.link_mode, LinkMode::Parent);
        assert_eq!(cfg.link_name, None);
        assert_eq!(cfg.link_parent, None);
        assert_eq!(cfg.effective_interface(), "eth1");
        assert_eq!(cfg.parent_interface(), "eth1");
        assert!(!cfg.link_mode_uses_child());
        assert_eq!(cfg.vhid, 7);
        assert_eq!(cfg.peer6, None);
        assert_eq!(cfg.vips, vec![Ipv4Addr::new(192, 168, 1, 1)]);
        assert_eq!(
            cfg.vip_addrs,
            vec![VipAddr {
                addr: Ipv4Addr::new(192, 168, 1, 1),
                prefix_len: 32,
            }]
        );
        assert!(cfg.vip6s.is_empty());
        assert!(cfg.preempt);
        assert!(cfg.manage_vip);
        assert!(cfg.announce);
        assert_eq!(cfg.mac_mode, MacMode::Virtual);
        assert_eq!(cfg.balancing, BalancingMode::None);
        assert_eq!(cfg.load_filter, LoadFilterMode::Auto);
        assert_eq!(
            cfg.nodes,
            vec![CarpNodeConfig {
                vhid: 7,
                advskew: 100
            }]
        );
    }

    #[test]
    fn parses_runtime_options() {
        let cfg = parse_config(
            "interface=eth1\nlink_mode=macvlan-private\nlink_name=carp42\nlink_parent=bond0\ncarpnode=42:100\nbalancing=none\nload_filter=nft\nvip=192.168.1.1/24\nvip=2001:db8::1/64\npeer6=ff02::12\npassphrase=test\nmanage_vip=false\nannounce=no\nmac=interface\n",
        )
        .unwrap();
        assert_eq!(cfg.link_mode, LinkMode::MacvlanPrivate);
        assert_eq!(cfg.link_name.as_deref(), Some("carp42"));
        assert_eq!(cfg.link_parent.as_deref(), Some("bond0"));
        assert_eq!(cfg.effective_interface(), "carp42");
        assert_eq!(cfg.parent_interface(), "bond0");
        assert!(cfg.link_mode_uses_child());
        assert_eq!(cfg.vhid, 42);
        assert_eq!(cfg.advskew, 100);
        assert_eq!(
            cfg.vip_addrs,
            vec![VipAddr {
                addr: Ipv4Addr::new(192, 168, 1, 1),
                prefix_len: 24,
            }]
        );
        assert_eq!(cfg.vip6s, vec!["2001:db8::1".parse::<Ipv6Addr>().unwrap()]);
        assert_eq!(
            cfg.vip6_addrs,
            vec![Vip6Addr {
                addr: "2001:db8::1".parse::<Ipv6Addr>().unwrap(),
                prefix_len: 64,
            }]
        );
        assert_eq!(cfg.peer6, Some("ff02::12".parse::<Ipv6Addr>().unwrap()));
        assert!(!cfg.manage_vip);
        assert!(!cfg.announce);
        assert_eq!(cfg.mac_mode, MacMode::Interface);
        assert_eq!(cfg.balancing, BalancingMode::None);
        assert_eq!(cfg.load_filter, LoadFilterMode::Nft);
        assert_eq!(
            cfg.nodes,
            vec![CarpNodeConfig {
                vhid: 42,
                advskew: 100,
            }]
        );
    }

    #[test]
    fn load_balancing_is_refused() {
        for mode in ["ip", "ip-stealth", "ip-unicast"] {
            let err = error_of(&format!("{BASE}passphrase=test\nbalancing={mode}\n"));
            assert!(err.contains("line 5"), "{mode}: {err}");
            assert!(
                err.contains("load balancing is not supported"),
                "{mode}: {err}"
            );
        }
        for mode in ["none", "off"] {
            let cfg = parse_config(&format!("{BASE}passphrase=test\nbalancing={mode}\n")).unwrap();
            assert_eq!(cfg.balancing, BalancingMode::None);
        }
        let err = error_of(&format!("{BASE}passphrase=test\nbalancing=arp\n"));
        assert!(err.contains("expected balancing=none"), "{err}");
    }

    #[test]
    fn more_than_one_virtual_host_is_refused() {
        let err = error_of(
            "interface=eth1\ncarpnode=42:0\ncarpnode=43:100\nvip=192.168.1.1\npassphrase=test\n",
        );
        assert!(err.contains("2 carpnode lines"), "{err}");
        assert!(err.contains("load balancing"), "{err}");

        let cfg =
            parse_config("interface=eth1\ncarpnode=42:50\nvip=192.168.1.1\npassphrase=test\n")
                .unwrap();
        assert_eq!(
            cfg.nodes,
            vec![CarpNodeConfig {
                vhid: 42,
                advskew: 50
            }]
        );
        assert_eq!((cfg.vhid, cfg.advskew), (42, 50));
    }

    const BASE: &str = "interface=eth1\nvhid=7\nvip=192.168.1.1\n";

    fn error_of(raw: &str) -> String {
        parse_config(raw).unwrap_err().to_string()
    }

    #[test]
    fn placeholder_passphrase_is_refused() {
        let err = error_of(&format!("{BASE}passphrase=change-me\n"));
        assert!(err.contains("line 4"), "{err}");
        assert!(err.contains("placeholder"), "{err}");
        // What the package ships must be refused as it stands.
        assert_eq!(PLACEHOLDER_PASSPHRASE, "change-me");
        // A comment after it changes nothing.
        let err = error_of(&format!("{BASE}passphrase=change-me # edit this\n"));
        assert!(err.contains("placeholder"), "{err}");
        // Nor do quotes or another letter case.
        for value in [
            "\"change-me\"",
            "'change-me'",
            "\" change-me \"",
            "CHANGE-ME",
            "Change-Me",
            "\"CHANGE-me\"",
        ] {
            let err = error_of(&format!("{BASE}passphrase={value}\n"));
            assert!(err.contains("placeholder"), "{value}: {err}");
        }
        // A passphrase that only contains the placeholder is not refused.
        assert!(parse_config(&format!("{BASE}passphrase=change-me-now\n")).is_ok());
    }

    #[test]
    fn empty_passphrase_is_refused() {
        for line in [
            "passphrase=",
            "passphrase=   ",
            "passphrase=#secret",
            "passphrase=\"\"",
            "passphrase=''",
            "passphrase=\"  \"",
        ] {
            let err = error_of(&format!("{BASE}{line}\n"));
            assert!(err.contains("passphrase is empty"), "{line}: {err}");
        }
    }

    #[test]
    fn quotes_stay_part_of_the_passphrase_and_are_reported() {
        let (cfg, warnings) =
            parse_config_with_warnings(&format!("{BASE}passphrase=\"interop-pass\"\n")).unwrap();
        assert_eq!(cfg.key, crate::proto::passphrase_to_key("\"interop-pass\""));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("line 4"), "{warnings:?}");
        assert!(warnings[0].contains("quotes"), "{warnings:?}");
        // One quote, or quotes that do not match, are just characters.
        for value in ["\"interop", "'interop\"", "inter\"op\""] {
            let (_, warnings) =
                parse_config_with_warnings(&format!("{BASE}passphrase={value}\n")).unwrap();
            assert!(warnings.is_empty(), "{value}: {warnings:?}");
        }
    }

    /// The kernel refuses to change the MAC of an ipvlan link (EOPNOTSUPP),
    /// which stopped the daemon the moment it became MASTER: with ipvlan-l2
    /// the MAC of the interface is used unless the file asks for the virtual
    /// one, and then it is refused when the file is read.
    #[test]
    fn ipvlan_child_link_keeps_the_mac_of_its_parent() {
        let base =
            "interface=eth1\nlink_mode=ipvlan-l2\nvhid=7\nvip=192.168.1.1\npassphrase=test\n";
        assert_eq!(parse_config(base).unwrap().mac_mode, MacMode::Interface);
        let cfg = parse_config(&format!("{base}mac=interface\n")).unwrap();
        assert_eq!(cfg.mac_mode, MacMode::Interface);

        let err = error_of(&format!("{base}mac=virtual\n"));
        assert!(err.contains("line 6"), "{err}");
        assert!(err.contains("ipvlan"), "{err}");
        assert!(err.contains("mac=interface"), "{err}");
        // Whichever line comes first.
        let err = error_of(&format!("mac=virtual\n{base}"));
        assert!(err.contains("line 1"), "{err}");

        // The other modes keep the virtual MAC as the default.
        for mode in ["parent", "macvlan-bridge", "macvlan-private"] {
            let cfg = parse_config(&format!(
                "interface=eth1\nlink_mode={mode}\nvhid=7\nvip=192.168.1.1\npassphrase=test\n"
            ))
            .unwrap();
            assert_eq!(cfg.mac_mode, MacMode::Virtual, "{mode}");
            let cfg = parse_config(&format!(
                "interface=eth1\nlink_mode={mode}\nmac=virtual\nvhid=7\nvip=192.168.1.1\npassphrase=test\n"
            ))
            .unwrap();
            assert_eq!(cfg.mac_mode, MacMode::Virtual, "{mode}");
        }
    }

    #[test]
    fn sound_passphrase_gives_no_warning() {
        let (cfg, warnings) =
            parse_config_with_warnings(&format!("{BASE}passphrase=interop-pass # note\n")).unwrap();
        assert_eq!(cfg.key, crate::proto::passphrase_to_key("interop-pass"));
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn long_passphrase_is_cut_as_openbsd_does_and_reported() {
        let (cfg, warnings) =
            parse_config_with_warnings(&format!("{BASE}passphrase=1234567890123456789012345\n"))
                .unwrap();
        assert_eq!(&cfg.key, b"1234567890123456789\0");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("line 4"), "{warnings:?}");
        assert!(warnings[0].contains("first 19 bytes"), "{warnings:?}");

        // Nineteen bytes fit.
        let (_, warnings) =
            parse_config_with_warnings(&format!("{BASE}passphrase=1234567890123456789\n")).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn passphrase_cut_at_a_hash_sign_is_reported() {
        let (cfg, warnings) =
            parse_config_with_warnings(&format!("{BASE}passphrase=se#cret\n")).unwrap();
        assert_eq!(cfg.key, crate::proto::passphrase_to_key("se"));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("line 4"), "{warnings:?}");
        assert!(warnings[0].contains("'#'"), "{warnings:?}");
    }

    #[cfg(unix)]
    #[test]
    fn config_file_readable_by_others_is_reported() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("jcarp-config-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("jcarp.conf");
        fs::write(&path, format!("{BASE}passphrase=interop-pass\n")).unwrap();

        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let (_, warnings) = Config::load_with_warnings(&path).unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("mode 0644"), "{warnings:?}");
        assert!(warnings[0].contains("chmod 600"), "{warnings:?}");

        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let (_, warnings) = Config::load_with_warnings(&path).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn child_link_mode_gets_stable_default_link_name() {
        let cfg = parse_config(
            "interface=eth1\nlink_mode=macvlan-bridge\nvhid=42\nvip=192.168.1.1\npassphrase=test\n",
        )
        .unwrap();

        assert_eq!(cfg.link_name.as_deref(), Some("jcarp42"));
        assert_eq!(cfg.effective_interface(), "jcarp42");
        assert_eq!(cfg.parent_interface(), "eth1");
    }
}
