use std::mem::{align_of, size_of};
use std::path::{Path, PathBuf};

pub const MAGIC: [u8; 8] = *b"DQI2\0\0\0\0";
pub const VERSION: u32 = 2;
pub const DELTA_MAGIC: [u8; 8] = *b"DQD2\0\0\0\0";
pub const DELTA_VERSION: u32 = 2;
pub const NO_NODE: u32 = u32::MAX;

pub const FLAG_KIND_MASK: u8 = 0x07;
pub const KIND_FILE: u8 = 0;
pub const KIND_DIR: u8 = 1;
pub const KIND_SYMLINK: u8 = 2;
pub const KIND_OTHER: u8 = 3;

pub const FLAG_HARDLINK_DEDUP: u8 = 1 << 3;
pub const FLAG_READ_ERROR: u8 = 1 << 4;
pub const FLAG_DIR_UNSORTED: u8 = 1 << 5;
pub const FLAG_MULTI_LINK: u8 = 1 << 6;
pub const FLAG_COW_SHARED: u8 = 1 << 7;

pub const HEADER_FLAG_ONE_FS: u32 = 1 << 0;
pub const HEADER_FLAG_NUL_DELIM_NAMES: u32 = 1 << 1;
pub const HEADER_FLAG_HAS_MULTILINK: u32 = 1 << 2;
pub const HEADER_FLAG_FMASK_V2: u32 = 1 << 3;
pub const HEADER_FLAG_HAS_COW_BIT: u32 = 1 << 4;

const NAME_OFF_MASK: u64 = (1u64 << 40) - 1;
const NAME_LEN_SHIFT: u32 = 40;
const FLAGS_SHIFT: u32 = 56;

/// Fixed 128-byte aligned header at offset 0 of every `.dqi` v2 index file.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FileHeader {
    pub magic: [u8; 8],
    pub version: u32,
    pub flags: u32,
    pub node_count: u64,
    pub dir_count: u64,
    pub root_path_offset: u64,
    pub root_path_len: u64,
    pub nodes_offset: u64,
    pub dirs_offset: u64,
    pub names_offset: u64,
    pub names_len: u64,
    pub built_at_unix: i64,
    /// Platform journal checkpoint (macOS FSEvents EventId, or monotonic generation).
    pub last_event_id: u64,
    pub root_dev: u64,
    pub scan_duration_ms: u64,
    pub _reserved: [u64; 2],
}

const _: () = assert!(size_of::<FileHeader>() == 128);
const _: () = assert!(align_of::<FileHeader>() <= 64);

/// Ultra-compact 32-byte hot node record (2 nodes per 64-byte CPU cache line!).
/// - For files: `dir_idx == NO_NODE`, `alloc == self_alloc`, `size == self_size`.
/// - For dirs:  `dir_idx` indexes `dirs[]`, `alloc == subtree_alloc`, `size == subtree_size`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct NodeRecord {
    pub parent: u32,
    pub dir_idx: u32,
    /// Packed: bits 0..40 = name_offset (up to 1 TiB), bits 40..56 = name_len, bits 56..64 = flags.
    pub name_meta: u64,
    pub alloc: u64,
    pub size: u64,
}

const _: () = assert!(size_of::<NodeRecord>() == 32);
const _: () = assert!(align_of::<NodeRecord>() <= 32);

impl NodeRecord {
    #[inline]
    pub const fn pack_name_meta(name_offset: u64, name_len: u16, flags: u8) -> u64 {
        (name_offset & NAME_OFF_MASK)
            | ((name_len as u64) << NAME_LEN_SHIFT)
            | ((flags as u64) << FLAGS_SHIFT)
    }

    #[inline]
    pub const fn name_offset(&self) -> u64 {
        self.name_meta & NAME_OFF_MASK
    }

    #[inline]
    pub const fn name_len(&self) -> u16 {
        ((self.name_meta >> NAME_LEN_SHIFT) & 0xFFFF) as u16
    }

    #[inline]
    pub const fn flags(&self) -> u8 {
        (self.name_meta >> FLAGS_SHIFT) as u8
    }

    #[inline]
    pub fn set_flags(&mut self, flags: u8) {
        self.name_meta = (self.name_meta & !(0xFFu64 << FLAGS_SHIFT)) | ((flags as u64) << FLAGS_SHIFT);
    }

    #[inline]
    pub const fn kind(&self) -> u8 {
        self.flags() & FLAG_KIND_MASK
    }

    #[inline]
    pub const fn is_dir(&self) -> bool {
        self.kind() == KIND_DIR
    }

    #[inline]
    pub const fn is_file(&self) -> bool {
        self.kind() == KIND_FILE
    }

    #[inline]
    pub const fn is_symlink(&self) -> bool {
        self.kind() == KIND_SYMLINK
    }

    #[inline]
    pub const fn is_hardlink_dedup(&self) -> bool {
        (self.flags() & FLAG_HARDLINK_DEDUP) != 0
    }

    #[inline]
    pub const fn is_dir_unsorted(&self) -> bool {
        (self.flags() & FLAG_DIR_UNSORTED) != 0
    }

    #[inline]
    pub const fn is_multi_link(&self) -> bool {
        (self.flags() & FLAG_MULTI_LINK) != 0
    }

    #[inline]
    pub const fn is_cow_shared(&self) -> bool {
        (self.flags() & FLAG_COW_SHARED) != 0
    }
}

/// Directory-only extension record (16 bytes, allocated ONLY for ~10% of nodes that are dirs).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct DirRecord {
    pub first_child: u32,
    pub child_count: u32,
    pub subtree_files: u32,
    pub subtree_dirs: u32,
}

const _: () = assert!(size_of::<DirRecord>() == 16);
const _: () = assert!(align_of::<DirRecord>() <= 16);

/// Cold per-node metadata stored in a separate sidecar `<index>.meta` file so hot queries
/// (`top`, `tree`, `find`) never map or touch cold inode/mtime arrays.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct MetaRecord {
    pub mtime_sec: i64,
    pub inode: u64,
    pub dev: u64,
}

const _: () = assert!(size_of::<MetaRecord>() == 24);

pub fn meta_path_for(index_path: &Path) -> PathBuf {
    let mut os = index_path.as_os_str().to_os_string();
    os.push(".meta");
    PathBuf::from(os)
}

pub fn delta_path_for(index_path: &Path) -> PathBuf {
    let mut os = index_path.as_os_str().to_os_string();
    os.push(".delta");
    PathBuf::from(os)
}

pub fn fmask_path_for(index_path: &Path) -> PathBuf {
    let mut os = index_path.as_os_str().to_os_string();
    os.push(".fmask");
    PathBuf::from(os)
}

pub fn trigram_path_for(index_path: &Path) -> PathBuf {
    let mut os = index_path.as_os_str().to_os_string();
    os.push(".trigram");
    PathBuf::from(os)
}

pub fn prev_path_for(index_path: &Path) -> PathBuf {
    let mut os = index_path.as_os_str().to_os_string();
    os.push(".prev");
    PathBuf::from(os)
}

pub fn history_path_for(index_path: &Path) -> PathBuf {
    let mut os = index_path.as_os_str().to_os_string();
    os.push(".history");
    PathBuf::from(os)
}

#[inline]
pub const fn align_up_64(n: u64) -> u64 {
    (n + 63) & !63
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut val = bytes as f64;
    let mut idx = 0;
    while val >= 1024.0 && idx + 1 < UNITS.len() {
        val /= 1024.0;
        idx += 1;
    }
    if val >= 100.0 {
        format!("{val:.1} {}", UNITS[idx])
    } else {
        format!("{val:.2} {}", UNITS[idx])
    }
}

pub fn parse_size(s: &str) -> Result<u64, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("empty size".into());
    }
    let split = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(s.len());
    let num: f64 = s[..split]
        .parse()
        .map_err(|_| format!("invalid size number: '{s}'"))?;
    let unit = s[split..].trim().to_ascii_lowercase();
    let mult: f64 = match unit.as_str() {
        "" | "b" => 1.0,
        "k" | "kb" | "kib" => 1024.0,
        "m" | "mb" | "mib" => 1024.0 * 1024.0,
        "g" | "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        "t" | "tb" | "tib" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return Err(format!("unknown size unit '{unit}' in '{s}'")),
    };
    Ok((num * mult) as u64)
}
