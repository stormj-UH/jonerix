//! CPU topology as lscpu reports it, gathered from /proc/cpuinfo and
//! /sys/devices/system under a given system root. Reading through a root
//! lets `lscpu --sysroot` inspect another Linux instance, and lets the
//! tests run against trees that describe machines they do not run on.
//!
//! Sources: procfs(5), sysfs(5), the kernel's
//! Documentation/ABI/stable/sysfs-devices-system-cpu and
//! Documentation/admin-guide/cputopology.rst, lscpu(1).

use crate::{proc, sysfs};
use std::fs;
use std::io;

/// One logical CPU.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cpu {
    pub id: u32,
    pub online: bool,
    /// Logical numbers assigned here, in order of first appearance
    /// (lscpu(1), --physical). None when the kernel gives no topology,
    /// as for a CPU that is offline.
    pub core: Option<u32>,
    pub socket: Option<u32>,
    pub node: Option<u32>,
    /// One number per entry of [`Machine::cache_names`]: the kernel's
    /// cache ID when it gives one, else a logical number in order of
    /// first appearance.
    pub caches: Vec<Option<u32>>,
    pub max_mhz: Option<f64>,
    pub min_mhz: Option<f64>,
}

/// Everything lscpu prints about a machine.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Machine {
    pub cpus: Vec<Cpu>,
    /// Cache names in the order of the kernel's index directories, for
    /// example ["L1d", "L1i", "L2", "L3"].
    pub cache_names: Vec<String>,
    /// For each cache name: size text of one cache as the kernel gives it.
    pub cache_sizes: Vec<String>,
    /// For each cache name: how many separate caches the CPUs use.
    pub cache_instances: Vec<usize>,
    /// NUMA nodes: number and CPU list as the kernel gives it.
    pub nodes: Vec<(u32, String)>,
    /// The first record of /proc/cpuinfo.
    pub cpuinfo: Vec<(String, String)>,
    /// Files of /sys/devices/system/cpu/vulnerabilities: name, content.
    pub vulnerabilities: Vec<(String, String)>,
    /// cpufreq/boost: whether frequency boost is on, if the kernel says.
    pub boost: Option<bool>,
}

/// The logical number of `key` among the keys seen so far.
fn rank<K: PartialEq>(seen: &mut Vec<K>, key: K) -> u32 {
    match seen.iter().position(|k| *k == key) {
        Some(i) => i as u32,
        None => {
            seen.push(key);
            (seen.len() - 1) as u32
        }
    }
}

fn mhz(path: String) -> Option<f64> {
    sysfs::try_line(path)?.parse::<u64>().ok().map(|khz| khz as f64 / 1000.0)
}

impl Machine {
    /// Read the machine below `root` ("" for the running system).
    pub fn read(root: &str) -> io::Result<Machine> {
        let root = root.trim_end_matches('/');
        let cpu_dir = format!("{}/sys/devices/system/cpu", root);
        // Which CPUs exist: the kernel's list of present CPUs, or of
        // possible ones, or failing both the cpuN directories.
        let listed = ["present", "possible"].iter().find_map(|f| sysfs::try_line(format!("{}/{}", cpu_dir, f)));
        let ids = match listed {
            Some(list) => sysfs::parse_cpulist(&list),
            None => {
                if fs::metadata(&cpu_dir).is_err() {
                    return Err(io::Error::new(io::ErrorKind::NotFound, format!("failed to determine number of CPUs: {}: No such file or directory", cpu_dir)));
                }
                sysfs::enum_numeric(&cpu_dir, "cpu")
            }
        };
        if ids.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("failed to determine number of CPUs: {} lists none", cpu_dir)));
        }
        // Which of them run: the kernel's online list; without one, all.
        let online = sysfs::try_line(format!("{}/online", cpu_dir)).map(|l| sysfs::parse_cpulist(&l));

        let mut m = Machine::default();
        let mut sockets: Vec<String> = Vec::new();
        let mut cores: Vec<(String, String)> = Vec::new();
        let mut shared: Vec<Vec<String>> = Vec::new();
        for id in ids {
            let base = format!("{}/cpu{}", cpu_dir, id);
            let mut cpu = Cpu { id, online: online.as_ref().is_none_or(|o| o.contains(&id)), ..Cpu::default() };
            // A socket ID of -1 means the kernel does not know.
            let pkg = sysfs::try_line(format!("{}/topology/physical_package_id", base)).filter(|p| !p.starts_with('-'));
            if let Some(core) = sysfs::try_line(format!("{}/topology/core_id", base)) {
                // Core IDs repeat across sockets: a core is the pair.
                cpu.core = Some(rank(&mut cores, (pkg.clone().unwrap_or_default(), core)));
            }
            cpu.socket = pkg.map(|p| rank(&mut sockets, p));
            cpu.max_mhz = mhz(format!("{}/cpufreq/cpuinfo_max_freq", base));
            cpu.min_mhz = mhz(format!("{}/cpufreq/cpuinfo_min_freq", base));
            for index in sysfs::enum_numeric(&format!("{}/cache", base), "index") {
                let dir = format!("{}/cache/index{}", base, index);
                let (Some(level), Some(kind)) = (sysfs::try_line(format!("{}/level", dir)), sysfs::try_line(format!("{}/type", dir))) else {
                    continue;
                };
                let name = match kind.as_str() {
                    "Data" => format!("L{}d", level),
                    "Instruction" => format!("L{}i", level),
                    _ => format!("L{}", level),
                };
                let slot = match m.cache_names.iter().position(|n| *n == name) {
                    Some(i) => i,
                    None => {
                        m.cache_names.push(name);
                        m.cache_sizes.push(sysfs::try_line(format!("{}/size", dir)).unwrap_or_default());
                        shared.push(Vec::new());
                        m.cache_names.len() - 1
                    }
                };
                // CPUs that name the same sharing list share one cache.
                let key = sysfs::try_line(format!("{}/shared_cpu_list", dir)).unwrap_or_else(|| id.to_string());
                if cpu.caches.len() <= slot {
                    cpu.caches.resize(slot + 1, None);
                }
                let logical = rank(&mut shared[slot], key);
                // The cache ID (sysfs-devices-system-cpu: unique among
                // caches of one level and type) names the cache when
                // the kernel gives it.
                let kernel_id = sysfs::try_line(format!("{}/id", dir)).and_then(|t| t.parse::<u32>().ok());
                cpu.caches[slot] = Some(kernel_id.unwrap_or(logical));
            }
            m.cpus.push(cpu);
        }
        for cpu in &mut m.cpus {
            cpu.caches.resize(m.cache_names.len(), None);
        }
        m.cache_instances = shared.iter().map(Vec::len).collect();

        let node_dir = format!("{}/sys/devices/system/node", root);
        for n in sysfs::enum_numeric(&node_dir, "node") {
            let Some(list) = sysfs::try_line(format!("{}/node{}/cpulist", node_dir, n)) else {
                continue;
            };
            // A CPU that several nodes list (as with emulated NUMA nodes)
            // belongs to the first of them.
            for id in sysfs::parse_cpulist(&list) {
                if let Some(cpu) = m.cpus.iter_mut().find(|c| c.id == id && c.node.is_none()) {
                    cpu.node = Some(n);
                }
            }
            m.nodes.push((n, list));
        }

        m.boost = sysfs::try_line(format!("{}/cpufreq/boost", cpu_dir)).and_then(|t| t.parse::<u32>().ok()).map(|b| b != 0);

        let text = fs::read_to_string(format!("{}/proc/cpuinfo", root)).unwrap_or_default();
        m.cpuinfo = proc::parse_cpuinfo(&text).into_iter().next().unwrap_or_default();

        if let Ok(dir) = fs::read_dir(format!("{}/vulnerabilities", cpu_dir)) {
            for e in dir.flatten() {
                if let (Ok(name), Some(text)) = (e.file_name().into_string(), sysfs::try_line(e.path())) {
                    m.vulnerabilities.push((name, text));
                }
            }
            m.vulnerabilities.sort();
        }
        Ok(m)
    }

    pub fn field(&self, key: &str) -> Option<&str> {
        self.cpuinfo.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    pub fn online(&self) -> Vec<u32> {
        self.cpus.iter().filter(|c| c.online).map(|c| c.id).collect()
    }

    pub fn offline(&self) -> Vec<u32> {
        self.cpus.iter().filter(|c| !c.online).map(|c| c.id).collect()
    }
}

/// "0-3,7,9,10" for [0,1,2,3,7,9,10]: a range for three or more CPUs in
/// a row, as the reference prints its lists.
pub fn cpulist(ids: &[u32]) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < ids.len() {
        let mut j = i;
        while j + 1 < ids.len() && ids[j + 1] == ids[j] + 1 {
            j += 1;
        }
        if j - i >= 2 {
            out.push(format!("{}-{}", ids[i], ids[j]));
        } else {
            out.extend(ids[i..=j].iter().map(u32::to_string));
        }
        i = j + 1;
    }
    out.join(",")
}

/// Bytes of a kernel cache size such as "32K" or "2M".
pub fn size_bytes(text: &str) -> Option<u64> {
    let t = text.trim();
    let (digits, unit) = match t.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((i, _)) => t.split_at(i),
        None => (t, ""),
    };
    let n: u64 = digits.parse().ok()?;
    let scale = match unit {
        "" => 1,
        "K" => 1 << 10,
        "M" => 1 << 20,
        "G" => 1 << 30,
        _ => return None,
    };
    n.checked_mul(scale)
}

/// "128 KiB", "7.5 MiB": the largest binary unit that leaves at least 1.
pub fn human_size(bytes: u64) -> String {
    let (value, unit) = match bytes {
        b if b >= 1 << 30 => (b as f64 / (1u64 << 30) as f64, "GiB"),
        b if b >= 1 << 20 => (b as f64 / (1u64 << 20) as f64, "MiB"),
        b if b >= 1 << 10 => (b as f64 / 1024.0, "KiB"),
        b => return format!("{} B", b),
    };
    let text = format!("{:.2}", value);
    format!("{} {}", text.trim_end_matches('0').trim_end_matches('.'), unit)
}

/// The hexadecimal mask with one bit per listed CPU ("ff" for 0-7).
pub fn cpumask(ids: &[u32]) -> String {
    let top = ids.iter().copied().max().map_or(0, |m| m as usize / 4);
    let mut digits = vec![0u8; top + 1];
    for id in ids {
        digits[*id as usize / 4] |= 1 << (id % 4);
    }
    digits.iter().rev().map(|d| char::from_digit(*d as u32, 16).unwrap_or('0')).collect()
}

/// Name of an Arm "CPU implementer" code (the MIDR_EL1 implementer field
/// as listed in the Arm Architecture Reference Manual).
pub fn arm_implementer(code: u32) -> Option<&'static str> {
    Some(match code {
        0x41 => "ARM",
        0x42 => "Broadcom",
        0x43 => "Cavium",
        0x46 => "Fujitsu",
        0x48 => "HiSilicon",
        0x4e => "NVIDIA",
        0x50 => "APM",
        0x51 => "Qualcomm",
        0x53 => "Samsung",
        0x61 => "Apple",
        0xc0 => "Ampere",
        _ => return None,
    })
}

/// Name of an Arm Ltd. "CPU part" number (the MIDR_EL1 part number given
/// in each core's Technical Reference Manual).
pub fn arm_part(code: u32) -> Option<&'static str> {
    Some(match code {
        0xd03 => "Cortex-A53",
        0xd04 => "Cortex-A35",
        0xd05 => "Cortex-A55",
        0xd07 => "Cortex-A57",
        0xd08 => "Cortex-A72",
        0xd09 => "Cortex-A73",
        0xd0a => "Cortex-A75",
        0xd0b => "Cortex-A76",
        0xd0c => "Neoverse-N1",
        0xd0d => "Cortex-A77",
        0xd40 => "Neoverse-V1",
        0xd41 => "Cortex-A78",
        0xd44 => "Cortex-X1",
        0xd46 => "Cortex-A510",
        0xd47 => "Cortex-A710",
        0xd48 => "Cortex-X2",
        0xd49 => "Neoverse-N2",
        0xd4a => "Neoverse-E1",
        _ => return None,
    })
}

/// Parse "0x41" or "65".
pub fn number(s: &str) -> Option<u32> {
    match s.trim().strip_prefix("0x") {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => s.trim().parse().ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_and_masks() {
        assert_eq!(cpulist(&[]), "");
        assert_eq!(cpulist(&[0]), "0");
        assert_eq!(cpulist(&[0, 1, 2, 3]), "0-3");
        assert_eq!(cpulist(&[0, 1, 2, 3, 7, 9, 10]), "0-3,7,9,10");
        // As the reference prints the same sets.
        assert_eq!(cpulist(&[0, 1, 2, 3, 4, 5, 7]), "0-5,7");
        assert_eq!(cpulist(&[0, 1, 4, 5]), "0,1,4,5");
        assert_eq!(cpulist(&[2, 3, 7]), "2,3,7");
        assert_eq!(cpumask(&[0, 1, 2, 3, 4, 5, 7]), "bf");
        assert_eq!(cpumask(&[6]), "40");
        assert_eq!(cpumask(&[0, 1, 2, 3, 4, 5]), "3f"); // the reference prints 3f for 0-5
        assert_eq!(cpumask(&[0, 1, 2, 3, 4, 5, 6, 7]), "ff");
        assert_eq!(cpumask(&[0]), "1");
        assert_eq!(cpumask(&[4]), "10");
        assert_eq!(cpumask(&[0, 2, 33]), "200000005");
        assert_eq!(cpumask(&[]), "0");
    }

    #[test]
    fn cache_sizes() {
        assert_eq!(size_bytes("32K"), Some(32 * 1024));
        assert_eq!(size_bytes("2M"), Some(2 << 20));
        assert_eq!(size_bytes("512"), Some(512));
        assert_eq!(size_bytes("12X"), None);
        assert_eq!(size_bytes(""), None);
        // Totals the reference prints: 4 x 32K, 4 x 1024K, 2 x 22528K.
        assert_eq!(human_size(4 * 32 * 1024), "128 KiB");
        assert_eq!(human_size(4 * 1024 * 1024), "4 MiB");
        assert_eq!(human_size(2 * 22528 * 1024), "44 MiB");
        assert_eq!(human_size(6 * 1280 * 1024), "7.5 MiB");
        assert_eq!(human_size(5 * 256 * 1024), "1.25 MiB");
        assert_eq!(human_size(100), "100 B");
        assert_eq!(human_size(3 << 30), "3 GiB");
    }

    #[test]
    fn arm_identification() {
        assert_eq!(number("0x41"), Some(0x41));
        assert_eq!(number("0xd0b"), Some(0xd0b));
        assert_eq!(number("3"), Some(3));
        assert_eq!(number("zz"), None);
        assert_eq!(arm_implementer(0x41), Some("ARM"));
        assert_eq!(arm_implementer(0x61), Some("Apple"));
        assert_eq!(arm_implementer(0x99), None);
        assert_eq!(arm_part(0xd0b), Some("Cortex-A76"));
        assert_eq!(arm_part(0xd08), Some("Cortex-A72"));
        assert_eq!(arm_part(0xfff), None);
    }

    #[test]
    fn ranks_follow_first_appearance() {
        let mut seen = Vec::new();
        assert_eq!(rank(&mut seen, "b"), 0);
        assert_eq!(rank(&mut seen, "a"), 1);
        assert_eq!(rank(&mut seen, "b"), 0);
        assert_eq!(rank(&mut seen, "c"), 2);
    }
}
