//! ext4-rescue — reset a corrupted ext4 inode's extent header in-place.
//!
//! When an ext4 inode's extent header gets garbage in it (wrong magic
//! number — we saw 0x204F where 0xF30A was expected), the kernel errors
//! on every access to that inode:
//!
//!     EXT4-fs error (device X): ext4_find_extent:944: inode #N:
//!     comm Y: pblk 0 bad header/extent: invalid magic - magic 204f, ...
//!
//! Even `rm` fails (err -117 EUCLEAN).
//!
//! This tool locates the named inode on disk and writes a fresh EMPTY
//! extent header (magic=0xF30A, entries=0, max_entries=4, depth=0) into
//! i_block, zeroing the rest of i_block, the size and the block count,
//! and recomputing the inode checksum when the file system has
//! metadata_csum. After that the file exists but has no content — rm
//! succeeds.
//!
//! Usage:
//!     ext4-rescue [-n|--dry-run] <device> <inode_num>
//!
//! The file system must not be mounted, not even read-only: the kernel
//! keeps its own copy of the inode and may write it back. A mounted
//! target, and a journal that still needs recovery, are refused.
//!
//! Scope is deliberately narrow:
//!   - Only regular files that use extents, with a bad extent header.
//!   - Refuses reserved inodes and inode numbers the file system does
//!     not have.
//!   - Refuses file systems with meta_bg (the group descriptors are
//!     not where this tool looks for them).
//!   - Does NOT free the data blocks the file held (they stay marked
//!     in use until an fsck frees them) and does NOT remove directory
//!     entries.
//!
//! The layout facts used here are those of the kernel's ext4
//! documentation (Documentation/filesystems/ext4).
//!
//! License: MIT. Copyright (c) 2026 jonerix contributors.

use std::env;
use std::fs::OpenOptions;
use std::os::unix::fs::FileExt;
use std::process::ExitCode;

const VERSION: &str = "0.2.0";

const SUPERBLOCK_OFFSET: u64 = 1024;
const EXT4_SUPER_MAGIC: u16 = 0xEF53;
const EXT4_EXT_MAGIC: u16 = 0xF30A;

/// i_flags bit: i_block holds an extent tree.
const EXT4_EXTENTS_FL: u32 = 0x0008_0000;

const INCOMPAT_RECOVER: u32 = 0x0004;
const INCOMPAT_META_BG: u32 = 0x0010;
const INCOMPAT_64BIT: u32 = 0x0080;
const INCOMPAT_CSUM_SEED: u32 = 0x2000;
const RO_COMPAT_METADATA_CSUM: u32 = 0x0400;

fn le16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}
fn le32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}
fn put_le16(b: &mut [u8], off: usize, v: u16) {
    b[off..off + 2].copy_from_slice(&v.to_le_bytes());
}
fn put_le32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

// ---------------------------------------------------------------------------
// crc32c (Castagnoli), as ext4 uses it: reflected polynomial 0x82F63B78,
// the caller supplies the running value and no final inversion is applied.
// ---------------------------------------------------------------------------

fn crc32c(mut crc: u32, data: &[u8]) -> u32 {
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0x82F6_3B78 } else { crc >> 1 };
        }
    }
    crc
}

// ---------------------------------------------------------------------------
// Superblock (fields we actually need)
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct Superblock {
    inodes_count: u32,
    blocks_count: u64,
    first_data_block: u64,
    blocks_per_group: u64,
    inodes_per_group: u32,
    block_size: u64,
    inode_size: usize,
    first_ino: u32,
    desc_size: usize,
    feature_64bit: bool,
    metadata_csum: bool,
    /// Seed of every metadata checksum (meaningful with metadata_csum).
    csum_seed: u32,
}

impl Superblock {
    fn parse(buf: &[u8]) -> Result<Self, String> {
        if le16(buf, 0x38) != EXT4_SUPER_MAGIC {
            return Err(format!(
                "bad ext4 superblock magic: got 0x{:04x}, want 0x{:04x}",
                le16(buf, 0x38),
                EXT4_SUPER_MAGIC
            ));
        }
        let log_block_size = le32(buf, 0x18);
        if log_block_size > 6 {
            return Err(format!("superblock: impossible block size (log {log_block_size})"));
        }
        let block_size = 1024u64 << log_block_size;
        let incompat = le32(buf, 0x60);
        let ro_compat = le32(buf, 0x64);
        let rev = le32(buf, 0x4c);
        if incompat & INCOMPAT_META_BG != 0 {
            return Err("this file system has meta_bg; its group descriptors are laid out \
                        differently and this tool does not handle that. Nothing was written".into());
        }
        if incompat & INCOMPAT_RECOVER != 0 {
            return Err("the journal needs recovery; replaying it later could overwrite the \
                        repair. Recover the journal first (mount and unmount once, or e2fsck). \
                        Nothing was written".into());
        }
        let inodes_count = le32(buf, 0x00);
        let inodes_per_group = le32(buf, 0x28);
        let blocks_per_group = le32(buf, 0x20) as u64;
        if inodes_per_group == 0 || blocks_per_group == 0 || inodes_count == 0 {
            return Err("superblock: zero inodes or blocks per group".into());
        }
        let feature_64bit = incompat & INCOMPAT_64BIT != 0;
        let blocks_count = le32(buf, 0x04) as u64
            | if feature_64bit { (le32(buf, 0x150) as u64) << 32 } else { 0 };
        let first_data_block = le32(buf, 0x14) as u64;
        if blocks_count <= first_data_block {
            return Err("superblock: no blocks".into());
        }
        let (inode_size, first_ino) = if rev == 0 {
            (128usize, 11u32)
        } else {
            (le16(buf, 0x58) as usize, le32(buf, 0x54))
        };
        if inode_size < 128 || !inode_size.is_power_of_two() || inode_size as u64 > block_size {
            return Err(format!("superblock: impossible inode size {inode_size}"));
        }
        let desc_size = if feature_64bit {
            match le16(buf, 0xfe) as usize {
                0 => 64,
                d if d >= 64 && d.is_power_of_two() && d as u64 <= block_size => d,
                d => return Err(format!("superblock: impossible group descriptor size {d}")),
            }
        } else {
            32
        };
        let metadata_csum = ro_compat & RO_COMPAT_METADATA_CSUM != 0;
        if metadata_csum && buf[0x175] != 1 {
            return Err(format!(
                "unknown metadata checksum algorithm {}; nothing was written",
                buf[0x175]
            ));
        }
        let csum_seed = if incompat & INCOMPAT_CSUM_SEED != 0 {
            le32(buf, 0x270)
        } else {
            crc32c(!0, &buf[0x68..0x78])
        };
        Ok(Superblock {
            inodes_count,
            blocks_count,
            first_data_block,
            blocks_per_group,
            inodes_per_group,
            block_size,
            inode_size,
            first_ino,
            desc_size,
            feature_64bit,
            metadata_csum,
            csum_seed,
        })
    }

    fn group_count(&self) -> u64 {
        (self.blocks_count - self.first_data_block).div_ceil(self.blocks_per_group)
    }

    /// Reserved inodes, and numbers the file system does not have,
    /// are refused.
    fn check_inode_number(&self, ino: u32) -> Result<(), String> {
        let first = self.first_ino.max(11);
        if ino < first {
            return Err(format!("refusing to touch reserved inode {ino} (below {first})"));
        }
        if ino > self.inodes_count {
            return Err(format!(
                "inode {ino} is out of range: the file system has {} inodes",
                self.inodes_count
            ));
        }
        if ((ino - 1) / self.inodes_per_group) as u64 >= self.group_count() {
            return Err(format!("inode {ino} lies beyond the last block group"));
        }
        Ok(())
    }
}

/// Where group `bgid`'s inode table begins. Without meta_bg the
/// descriptors follow the primary superblock.
fn read_inode_table_block(file: &std::fs::File, sb: &Superblock, bgid: u32) -> Result<u64, String> {
    let gdt_block = sb.first_data_block + 1;
    let desc_offset = gdt_block * sb.block_size + (bgid as u64) * (sb.desc_size as u64);

    let mut desc = vec![0u8; sb.desc_size];
    file.read_exact_at(&mut desc, desc_offset)
        .map_err(|e| format!("read group descriptor {bgid}: {e}"))?;

    let lo = le32(&desc, 0x08);
    let hi = if sb.feature_64bit && sb.desc_size >= 0x2c { le32(&desc, 0x28) } else { 0 };
    let block = ((hi as u64) << 32) | (lo as u64);
    let table_blocks = (sb.inodes_per_group as u64 * sb.inode_size as u64).div_ceil(sb.block_size);
    if block <= sb.first_data_block || block + table_blocks > sb.blocks_count {
        return Err(format!(
            "group {bgid}: inode table at block {block} lies outside the file system"
        ));
    }
    Ok(block)
}

// ---------------------------------------------------------------------------
// The fix: reset the extent header in the inode
// ---------------------------------------------------------------------------

const BLOCK_OFFSET_IN_INODE: usize = 0x28;
const BLOCK_ARRAY_LEN: usize = 60; // 15 u32s
const I_MODE_OFFSET: usize = 0x00;
const I_SIZE_LO_OFFSET: usize = 0x04;
const I_BLOCKS_LO_OFFSET: usize = 0x1c;
const I_FLAGS_OFFSET: usize = 0x20;
const I_GENERATION_OFFSET: usize = 0x64;
const I_SIZE_HI_OFFSET: usize = 0x6c;
const I_BLOCKS_HI_OFFSET: usize = 0x74;
const I_CHECKSUM_LO_OFFSET: usize = 0x7c;
const I_EXTRA_ISIZE_OFFSET: usize = 0x80;
const I_CHECKSUM_HI_OFFSET: usize = 0x82;

/// Does this inode carry the high half of the checksum?
fn has_checksum_hi(inode: &[u8]) -> bool {
    inode.len() > 128 && le16(inode, I_EXTRA_ISIZE_OFFSET) >= 4
}

/// The inode checksum of a metadata_csum file system: crc32c over the
/// inode number, the generation and the whole on-disk inode with its
/// checksum fields taken as zero, seeded with the file system seed.
fn inode_checksum(seed: u32, ino: u32, inode: &[u8]) -> u32 {
    let mut copy = inode.to_vec();
    put_le16(&mut copy, I_CHECKSUM_LO_OFFSET, 0);
    if has_checksum_hi(inode) {
        put_le16(&mut copy, I_CHECKSUM_HI_OFFSET, 0);
    }
    let c = crc32c(seed, &ino.to_le_bytes());
    let c = crc32c(c, &inode[I_GENERATION_OFFSET..I_GENERATION_OFFSET + 4]);
    crc32c(c, &copy)
}

fn stamp_inode_checksum(seed: u32, ino: u32, inode: &mut [u8]) {
    let c = inode_checksum(seed, ino, inode);
    put_le16(inode, I_CHECKSUM_LO_OFFSET, c as u16);
    if has_checksum_hi(inode) {
        put_le16(inode, I_CHECKSUM_HI_OFFSET, (c >> 16) as u16);
    }
}

fn reset_inode_extent_header(
    inode_buf: &mut [u8],
    inode_num: u32,
    sb: &Superblock,
    dry_run: bool,
) -> Result<(), String> {
    let mode = le16(inode_buf, I_MODE_OFFSET);
    let filetype = mode & 0xf000;
    let flags = le32(inode_buf, I_FLAGS_OFFSET);

    println!("  mode     = 0o{:06o} (type=0x{:04x})", mode, filetype);
    println!("  flags    = 0x{:08x}", flags);

    if filetype != 0x8000 {
        return Err(format!(
            "inode is not a regular file (type=0x{:04x}); refusing",
            filetype
        ));
    }
    if flags & EXT4_EXTENTS_FL == 0 {
        return Err("inode does not use extents (EXT4_EXTENTS_FL clear); wrong tool".into());
    }

    let eh_magic = le16(inode_buf, BLOCK_OFFSET_IN_INODE);
    let eh_entries = le16(inode_buf, BLOCK_OFFSET_IN_INODE + 2);
    let eh_max = le16(inode_buf, BLOCK_OFFSET_IN_INODE + 4);
    let eh_depth = le16(inode_buf, BLOCK_OFFSET_IN_INODE + 6);
    println!(
        "  extent header: magic=0x{:04x} entries={} max={} depth={}",
        eh_magic, eh_entries, eh_max, eh_depth
    );

    if eh_magic == EXT4_EXT_MAGIC && eh_entries <= eh_max && eh_depth < 5 {
        return Err("extent header looks valid — nothing to fix".into());
    }

    if dry_run {
        println!("  [dry-run] would reset extent header to empty");
        return Ok(());
    }

    for b in &mut inode_buf[BLOCK_OFFSET_IN_INODE..BLOCK_OFFSET_IN_INODE + BLOCK_ARRAY_LEN] {
        *b = 0;
    }
    // An empty extent header: no entries, room for the four that fit
    // in i_block, depth 0.
    put_le16(inode_buf, BLOCK_OFFSET_IN_INODE, EXT4_EXT_MAGIC);
    put_le16(inode_buf, BLOCK_OFFSET_IN_INODE + 2, 0);
    put_le16(inode_buf, BLOCK_OFFSET_IN_INODE + 4, 4);
    put_le16(inode_buf, BLOCK_OFFSET_IN_INODE + 6, 0);

    // No size and no blocks. The data blocks stay marked in use in the
    // block bitmap; an fsck frees them.
    put_le32(inode_buf, I_SIZE_LO_OFFSET, 0);
    put_le32(inode_buf, I_SIZE_HI_OFFSET, 0);
    put_le32(inode_buf, I_BLOCKS_LO_OFFSET, 0);
    put_le16(inode_buf, I_BLOCKS_HI_OFFSET, 0);

    if sb.metadata_csum {
        stamp_inode_checksum(sb.csum_seed, inode_num, inode_buf);
        println!("  -> wrote empty extent header, zeroed size/blocks, new inode checksum");
    } else {
        println!("  -> wrote empty extent header + zeroed size/blocks");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Is the target in use?
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NodeId {
    dev: u64,
    ino: u64,
    /// For a block device node: the device it names.
    rdev: Option<u64>,
}

fn node_id(path: &str) -> Option<NodeId> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let md = std::fs::metadata(path).ok()?;
    let rdev = if md.file_type().is_block_device() { Some(md.rdev()) } else { None };
    Some(NodeId { dev: md.dev(), ino: md.ino(), rdev })
}

/// Undo the octal escapes (`\040` for a space) of /proc/mounts.
fn unescape_mount_field(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 4 <= b.len() {
            let d = &b[i + 1..i + 4];
            if d.iter().all(|c| (b'0'..=b'7').contains(c)) {
                let v = ((d[0] - b'0') as u32) * 64 + ((d[1] - b'0') as u32) * 8 + (d[2] - b'0') as u32;
                out.push(v as u8);
                i += 4;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Where `target` is mounted according to the text of /proc/mounts,
/// if anywhere. A block device is matched by its device number, both
/// against the mount source and against the device the mount point
/// lives on (which also covers sources spelled /dev/root); a regular
/// file is matched against the backing file of mounted loop devices.
fn mounted_on(
    target: NodeId,
    mounts: &str,
    stat: &dyn Fn(&str) -> Option<NodeId>,
    loop_backing: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    for line in mounts.lines() {
        let mut f = line.split_ascii_whitespace();
        let (Some(src), Some(mnt)) = (f.next(), f.next()) else { continue };
        let src = unescape_mount_field(src);
        let mnt = unescape_mount_field(mnt);
        if let Some(rdev) = target.rdev {
            if src.starts_with('/') {
                if let Some(s) = stat(&src) {
                    if s.rdev == Some(rdev) {
                        return Some(mnt);
                    }
                }
            }
            if let Some(m) = stat(&mnt) {
                if m.dev == rdev {
                    return Some(mnt);
                }
            }
        } else if src.starts_with("/dev/") {
            let name = src.rsplit('/').next().unwrap_or("");
            if let Some(back) = loop_backing(name) {
                if let Some(b) = stat(&back) {
                    if b.dev == target.dev && b.ino == target.ino {
                        return Some(mnt);
                    }
                }
            }
        }
    }
    None
}

fn ensure_not_mounted(path: &str) -> Result<(), String> {
    let Some(target) = node_id(path) else { return Ok(()) };
    let mounts = std::fs::read_to_string("/proc/self/mounts")
        .or_else(|_| std::fs::read_to_string("/proc/mounts"))
        .unwrap_or_default();
    let loop_backing = |name: &str| {
        std::fs::read_to_string(format!("/sys/block/{name}/loop/backing_file"))
            .ok()
            .map(|s| s.trim_end_matches('\n').to_string())
    };
    match mounted_on(target, &mounts, &node_id, &loop_backing) {
        Some(mnt) => Err(format!(
            "{path} is mounted on {mnt}; unmount it first. Nothing was written"
        )),
        None => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// main
// ---------------------------------------------------------------------------

const USAGE: &str = "usage: ext4-rescue [-n|--dry-run] <device> <inode_num>

Resets a corrupted extent header of a regular file's inode to empty so
the file can be removed, and recomputes the inode checksum on file
systems with metadata_csum. The blocks the file held stay marked in use
until an fsck frees them.

The file system must not be mounted. Refused: mounted targets, a journal
that needs recovery, meta_bg file systems, reserved inodes and inode
numbers the file system does not have.

  -n, --dry-run   show what would be done, write nothing
  -h, --help      this text
  -V, --version   version";

enum Cmd {
    Help,
    Version,
    Run { device: String, inode: u32, dry_run: bool },
}

fn parse_args(args: &[String]) -> Result<Cmd, String> {
    let mut dry_run = false;
    let mut operands: Vec<&String> = Vec::new();
    let mut options_done = false;
    for a in args {
        if options_done || !a.starts_with('-') || a == "-" {
            operands.push(a);
            continue;
        }
        match a.as_str() {
            "--" => options_done = true,
            "-n" | "--dry-run" => dry_run = true,
            "-h" | "--help" => return Ok(Cmd::Help),
            "-V" | "--version" => return Ok(Cmd::Version),
            _ => return Err(format!("unknown option {a}")),
        }
    }
    if operands.len() != 2 {
        return Err("expected a device and an inode number".into());
    }
    let inode: u32 = operands[1]
        .parse()
        .map_err(|_| format!("invalid inode number '{}'", operands[1]))?;
    Ok(Cmd::Run { device: operands[0].clone(), inode, dry_run })
}

fn run(device_path: &str, inode_num: u32, dry_run: bool) -> Result<(), String> {
    if !dry_run {
        ensure_not_mounted(device_path)?;
    }
    let mut oo = OpenOptions::new();
    oo.read(true).write(!dry_run);
    #[cfg(target_os = "linux")]
    if !dry_run && node_id(device_path).and_then(|n| n.rdev).is_some() {
        // O_EXCL on a block device fails with EBUSY while the kernel
        // or another exclusive opener holds it.
        use std::os::unix::fs::OpenOptionsExt;
        oo.custom_flags(0o200);
    }
    let file = oo.open(device_path).map_err(|e| {
        if e.raw_os_error() == Some(16) {
            format!("{device_path} is busy (mounted or in use); nothing was written")
        } else {
            format!("open {device_path}: {e}")
        }
    })?;

    // --- 1. Read superblock ---
    let mut sb_buf = vec![0u8; 1024];
    file.read_exact_at(&mut sb_buf, SUPERBLOCK_OFFSET)
        .map_err(|e| format!("read superblock: {e}"))?;
    let sb = Superblock::parse(&sb_buf)?;
    println!("superblock:");
    println!("  block_size       = {}", sb.block_size);
    println!("  inodes_per_group = {}", sb.inodes_per_group);
    println!("  inodes_count     = {}", sb.inodes_count);
    println!("  inode_size       = {}", sb.inode_size);
    println!("  desc_size        = {}", sb.desc_size);
    println!("  64-bit feature   = {}", sb.feature_64bit);
    println!("  metadata_csum    = {}", sb.metadata_csum);

    // --- 2. Locate the target inode ---
    sb.check_inode_number(inode_num)?;
    let bgid = (inode_num - 1) / sb.inodes_per_group;
    let index_in_bg = (inode_num - 1) % sb.inodes_per_group;
    println!("inode #{inode_num}: group={bgid}, index_in_group={index_in_bg}");

    let inode_table_block = read_inode_table_block(&file, &sb, bgid)?;
    let inode_byte_offset =
        inode_table_block * sb.block_size + (index_in_bg as u64) * (sb.inode_size as u64);
    println!("  inode_table_block = {inode_table_block} (0x{inode_table_block:x})");
    println!("  inode_disk_offset = {inode_byte_offset} (0x{inode_byte_offset:x})");

    // --- 3. Read the inode ---
    let mut inode_buf = vec![0u8; sb.inode_size];
    file.read_exact_at(&mut inode_buf, inode_byte_offset)
        .map_err(|e| format!("read inode: {e}"))?;

    // --- 4. Fix the extent header ---
    reset_inode_extent_header(&mut inode_buf, inode_num, &sb, dry_run)?;

    // --- 5. Write back (unless dry-run) ---
    if !dry_run {
        file.write_all_at(&inode_buf, inode_byte_offset)
            .map_err(|e| format!("write inode: {e}"))?;
        file.sync_all().map_err(|e| format!("sync: {e}"))?;
        println!("done. you can now `rm` the file; run an fsck to free its old blocks.");
    } else {
        println!("done (dry-run — no writes).");
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match parse_args(&args) {
        Ok(Cmd::Help) => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        Ok(Cmd::Version) => {
            println!("ext4-rescue {VERSION}");
            ExitCode::SUCCESS
        }
        Ok(Cmd::Run { device, inode, dry_run }) => match run(&device, inode, dry_run) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("ext4-rescue: {e}");
                ExitCode::FAILURE
            }
        },
        Err(e) => {
            eprintln!("ext4-rescue: {e}\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32c_known_answer() {
        // The standard check value is the inverted result of an
        // all-ones start over "123456789".
        assert_eq!(!crc32c(!0, b"123456789"), 0xE306_9283);
        assert_eq!(crc32c(0x1234_5678, b""), 0x1234_5678);
    }

    fn superblock() -> Vec<u8> {
        let mut b = vec![0u8; 1024];
        put_le32(&mut b, 0x00, 4096); // inodes
        put_le32(&mut b, 0x04, 16384); // blocks
        put_le32(&mut b, 0x14, 1); // first data block
        put_le32(&mut b, 0x18, 0); // 1 KiB blocks
        put_le32(&mut b, 0x20, 8192); // blocks per group
        put_le32(&mut b, 0x28, 2048); // inodes per group
        put_le16(&mut b, 0x38, EXT4_SUPER_MAGIC);
        put_le32(&mut b, 0x4c, 1); // dynamic revision
        put_le32(&mut b, 0x54, 11); // first inode
        put_le16(&mut b, 0x58, 256); // inode size
        b
    }

    #[test]
    fn superblock_sanity() {
        let sb = Superblock::parse(&superblock()).unwrap();
        assert_eq!(sb.group_count(), 2);
        assert_eq!(sb.desc_size, 32);
        assert!(!sb.metadata_csum);

        let mut b = superblock();
        put_le32(&mut b, 0x28, 0);
        assert!(Superblock::parse(&b).is_err(), "zero inodes per group");
        let mut b = superblock();
        put_le32(&mut b, 0x18, 40);
        assert!(Superblock::parse(&b).is_err(), "absurd block size");
        let mut b = superblock();
        put_le16(&mut b, 0x58, 100);
        assert!(Superblock::parse(&b).is_err(), "bad inode size");
        let mut b = superblock();
        put_le16(&mut b, 0x38, 0);
        assert!(Superblock::parse(&b).is_err(), "bad magic");
    }

    #[test]
    fn meta_bg_and_dirty_journal_are_refused() {
        let mut b = superblock();
        put_le32(&mut b, 0x60, INCOMPAT_META_BG);
        assert!(Superblock::parse(&b).unwrap_err().contains("meta_bg"));
        let mut b = superblock();
        put_le32(&mut b, 0x60, INCOMPAT_RECOVER);
        assert!(Superblock::parse(&b).unwrap_err().contains("journal"));
    }

    #[test]
    fn inode_numbers_out_of_range_are_refused() {
        let sb = Superblock::parse(&superblock()).unwrap();
        assert!(sb.check_inode_number(0).is_err());
        assert!(sb.check_inode_number(2).is_err());
        assert!(sb.check_inode_number(10).is_err());
        assert!(sb.check_inode_number(11).is_ok());
        assert!(sb.check_inode_number(4096).is_ok());
        assert!(sb.check_inode_number(4097).is_err());
        assert!(sb.check_inode_number(u32::MAX).is_err());
    }

    #[test]
    fn checksum_seed_comes_from_uuid_or_superblock() {
        let mut b = superblock();
        put_le32(&mut b, 0x64, RO_COMPAT_METADATA_CSUM);
        b[0x175] = 1;
        for (i, x) in b[0x68..0x78].iter_mut().enumerate() {
            *x = i as u8;
        }
        let from_uuid = Superblock::parse(&b).unwrap().csum_seed;
        assert_eq!(from_uuid, crc32c(!0, &(0u8..16).collect::<Vec<u8>>()));
        put_le32(&mut b, 0x60, INCOMPAT_CSUM_SEED);
        put_le32(&mut b, 0x270, 0xDEAD_BEEF);
        assert_eq!(Superblock::parse(&b).unwrap().csum_seed, 0xDEAD_BEEF);
        b[0x175] = 9;
        assert!(Superblock::parse(&b).is_err(), "unknown checksum algorithm");
    }

    #[test]
    fn reset_writes_an_empty_header_and_a_matching_checksum() {
        let mut b = superblock();
        put_le32(&mut b, 0x64, RO_COMPAT_METADATA_CSUM);
        b[0x175] = 1;
        let sb = Superblock::parse(&b).unwrap();

        let mut inode = vec![0xAAu8; 256];
        put_le16(&mut inode, I_MODE_OFFSET, 0x81a4);
        put_le32(&mut inode, I_FLAGS_OFFSET, EXT4_EXTENTS_FL);
        put_le16(&mut inode, I_EXTRA_ISIZE_OFFSET, 32);
        put_le16(&mut inode, BLOCK_OFFSET_IN_INODE, 0x204f);
        reset_inode_extent_header(&mut inode, 12, &sb, false).unwrap();

        assert_eq!(le16(&inode, BLOCK_OFFSET_IN_INODE), EXT4_EXT_MAGIC);
        assert_eq!(le16(&inode, BLOCK_OFFSET_IN_INODE + 2), 0);
        assert_eq!(le16(&inode, BLOCK_OFFSET_IN_INODE + 4), 4);
        assert!(inode[BLOCK_OFFSET_IN_INODE + 6..BLOCK_OFFSET_IN_INODE + 60].iter().all(|&x| x == 0));
        assert_eq!(le32(&inode, I_SIZE_LO_OFFSET), 0);
        assert_eq!(le32(&inode, I_SIZE_HI_OFFSET), 0);
        assert_eq!(le32(&inode, I_BLOCKS_LO_OFFSET), 0);
        assert_eq!(le16(&inode, I_BLOCKS_HI_OFFSET), 0);
        let c = inode_checksum(sb.csum_seed, 12, &inode);
        assert_eq!(le16(&inode, I_CHECKSUM_LO_OFFSET), c as u16);
        assert_eq!(le16(&inode, I_CHECKSUM_HI_OFFSET), (c >> 16) as u16);
        // The checksum depends on the inode number.
        assert_ne!(c, inode_checksum(sb.csum_seed, 13, &inode));
    }

    #[test]
    fn reset_refuses_what_it_should_not_touch() {
        let sb = Superblock::parse(&superblock()).unwrap();
        let mut dir = vec![0u8; 256];
        put_le16(&mut dir, I_MODE_OFFSET, 0x41ed);
        put_le32(&mut dir, I_FLAGS_OFFSET, EXT4_EXTENTS_FL);
        assert!(reset_inode_extent_header(&mut dir, 12, &sb, false).is_err());

        let mut mapped = vec![0u8; 256];
        put_le16(&mut mapped, I_MODE_OFFSET, 0x81a4);
        assert!(reset_inode_extent_header(&mut mapped, 12, &sb, false).is_err());

        let mut good = vec![0u8; 256];
        put_le16(&mut good, I_MODE_OFFSET, 0x81a4);
        put_le32(&mut good, I_FLAGS_OFFSET, EXT4_EXTENTS_FL);
        put_le16(&mut good, BLOCK_OFFSET_IN_INODE, EXT4_EXT_MAGIC);
        put_le16(&mut good, BLOCK_OFFSET_IN_INODE + 4, 4);
        let before = good.clone();
        assert!(reset_inode_extent_header(&mut good, 12, &sb, false).is_err());
        assert_eq!(good, before);

        let mut bad = good.clone();
        put_le16(&mut bad, BLOCK_OFFSET_IN_INODE, 0x204f);
        let before = bad.clone();
        reset_inode_extent_header(&mut bad, 12, &sb, true).unwrap();
        assert_eq!(bad, before, "a dry run changes nothing");
    }

    const MOUNTS: &str = "\
/dev/root / ext4 rw,relatime 0 0
proc /proc proc rw 0 0
/dev/mmcblk0p1 /boot vfat ro 0 0
/dev/loop3 /mnt/with\\040space ext4 rw 0 0
";

    fn stat(p: &str) -> Option<NodeId> {
        match p {
            "/" => Some(NodeId { dev: 0xb302, ino: 2, rdev: None }),
            "/boot" => Some(NodeId { dev: 0xb301, ino: 1, rdev: None }),
            "/dev/mmcblk0p1" => Some(NodeId { dev: 5, ino: 10, rdev: Some(0xb301) }),
            "/mnt/with space" => Some(NodeId { dev: 0x703, ino: 2, rdev: None }),
            "/dev/loop3" => Some(NodeId { dev: 5, ino: 11, rdev: Some(0x703) }),
            "/srv/disk.img" => Some(NodeId { dev: 0xb302, ino: 777, rdev: None }),
            _ => None,
        }
    }
    fn backing(name: &str) -> Option<String> {
        (name == "loop3").then(|| "/srv/disk.img".to_string())
    }

    #[test]
    fn mounted_targets_are_found() {
        let blk = |rdev| NodeId { dev: 5, ino: 99, rdev: Some(rdev) };
        // Named in the mount table, even read-only.
        assert_eq!(mounted_on(blk(0xb301), MOUNTS, &stat, &backing).as_deref(), Some("/boot"));
        // The root device, spelled /dev/root in the table.
        assert_eq!(mounted_on(blk(0xb302), MOUNTS, &stat, &backing).as_deref(), Some("/"));
        // An image file mounted through a loop device.
        let img = NodeId { dev: 0xb302, ino: 777, rdev: None };
        assert_eq!(mounted_on(img, MOUNTS, &stat, &backing).as_deref(), Some("/mnt/with space"));
        // Not in use.
        assert_eq!(mounted_on(blk(0x800), MOUNTS, &stat, &backing), None);
        let other = NodeId { dev: 0xb302, ino: 778, rdev: None };
        assert_eq!(mounted_on(other, MOUNTS, &stat, &backing), None);
    }

    #[test]
    fn arguments() {
        let p = |a: &[&str]| parse_args(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert!(matches!(p(&["img", "12"]), Ok(Cmd::Run { inode: 12, dry_run: false, .. })));
        assert!(matches!(p(&["-n", "img", "12"]), Ok(Cmd::Run { dry_run: true, .. })));
        assert!(matches!(p(&["img", "12", "--dry-run"]), Ok(Cmd::Run { dry_run: true, .. })));
        assert!(matches!(p(&["--help"]), Ok(Cmd::Help)));
        assert!(matches!(p(&["-V"]), Ok(Cmd::Version)));
        assert!(p(&["-x", "img", "12"]).is_err());
        assert!(p(&["img"]).is_err());
        assert!(p(&["img", "twelve"]).is_err());
        assert!(p(&["img", "-5"]).is_err());
        assert!(p(&["img", "12", "13"]).is_err());
    }
}
