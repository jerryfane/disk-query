use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::path::Path;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::format::{DELTA_MAGIC, DELTA_VERSION, FLAG_KIND_MASK, KIND_DIR, KIND_FILE};

/// Signed cumulative delta applied to an immutable base directory (propagated up to root).
#[derive(Debug, Clone, Copy, Default)]
pub struct DirDelta {
    pub d_alloc: i64,
    pub d_size: i64,
    pub d_files: i32,
    pub d_dirs: i32,
}

/// Unified reference to either a node in the immutable base `.dqi` or a node in the `.delta` overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeRef {
    Base(u32),
    Overlay(u32),
}

/// Compact per-directory patch (`DQD2`): stores ONLY the changed entries in a base directory,
/// never duplicating thousands of unchanged build artifacts (e.g. `target/debug/deps`).
#[derive(Debug, Clone, Default)]
pub struct DirPatch {
    /// Direct base child IDs in this directory that were deleted or superseded by an OverlayNode.
    pub removed_base: FxHashSet<u32>,
    /// Live OverlayNode IDs added (or replacing a modified base child) directly in this directory.
    pub added_overlay: Vec<u32>,
}

/// A newly created, modified, or subtree-grafted node living inside the tiny `.delta` sidecar.
#[derive(Debug, Clone)]
pub struct OverlayNode {
    pub parent: NodeRef,
    pub name: Vec<u8>,
    pub flags: u8,
    pub alloc: u64,
    pub size: u64,
    pub subtree_files: u32,
    pub subtree_dirs: u32,
    pub mtime_sec: i64,
    pub inode: u64,
    pub dev: u64,
    pub children: Vec<NodeRef>,
}

impl OverlayNode {
    #[inline]
    pub fn kind(&self) -> u8 {
        self.flags & FLAG_KIND_MASK
    }

    #[inline]
    pub fn is_dir(&self) -> bool {
        self.kind() == KIND_DIR
    }

    #[inline]
    pub fn is_file(&self) -> bool {
        self.kind() == KIND_FILE
    }
}

/// Compact sidecar delta overlay (`<index>.delta`, format `DQD2`).
/// Stores ONLY `+added / -removed` per-directory patches instead of full child lists,
/// keeping `.delta` tiny even during massive Rust/C++/monorepo builds.
#[derive(Debug, Clone)]
pub struct DeltaOverlay {
    pub base_built_at_unix: i64,
    pub base_node_count: u64,
    pub last_event_id: u64,
    pub updated_at_unix: i64,
    /// Cumulative deltas for base directories (and root).
    pub dir_deltas: FxHashMap<u32, DirDelta>,
    /// Compact per-directory `+added / -removed` patches keyed by base dir NodeId.
    pub dir_patches: FxHashMap<u32, DirPatch>,
    /// New / modified / grafted nodes referenced by `NodeRef::Overlay(idx)`.
    pub overlay_nodes: Vec<OverlayNode>,
    /// Base nodes that have been deleted or superseded by an `OverlayNode`.
    pub tombstoned_base: FxHashSet<u32>,
    /// Subset of `tombstoned_base` that are directories (for O(depth) subtree tombstoning).
    pub tombstoned_base_dirs: FxHashSet<u32>,
}

impl DeltaOverlay {
    pub fn new(base_built_at_unix: i64, base_node_count: u64, last_event_id: u64) -> Self {
        Self {
            base_built_at_unix,
            base_node_count,
            last_event_id,
            updated_at_unix: base_built_at_unix,
            dir_deltas: FxHashMap::default(),
            dir_patches: FxHashMap::default(),
            overlay_nodes: Vec::new(),
            tombstoned_base: FxHashSet::default(),
            tombstoned_base_dirs: FxHashSet::default(),
        }
    }

    pub fn should_compact(&self) -> bool {
        self.overlay_nodes.len() > 150_000 || self.dir_patches.len() > 40_000
    }

    /// Save atomically to `path` via temp file + `rename()`.
    pub fn save(&self, path: &Path) -> io::Result<u64> {
        let tmp = path.with_extension(format!("delta.tmp.{}", std::process::id()));
        let bytes = {
            let f = File::create(&tmp)?;
            let mut w = BufWriter::with_capacity(256 * 1024, f);
            let mut n = 0u64;

            w.write_all(&DELTA_MAGIC)?; n += 8;
            write_u32(&mut w, DELTA_VERSION)?; n += 4;
            write_i64(&mut w, self.base_built_at_unix)?; n += 8;
            write_u64(&mut w, self.base_node_count)?; n += 8;
            write_u64(&mut w, self.last_event_id)?; n += 8;
            write_i64(&mut w, self.updated_at_unix)?; n += 8;

            // dir_deltas
            write_u32(&mut w, self.dir_deltas.len() as u32)?; n += 4;
            for (&id, d) in &self.dir_deltas {
                write_u32(&mut w, id)?;
                write_i64(&mut w, d.d_alloc)?;
                write_i64(&mut w, d.d_size)?;
                write_i32(&mut w, d.d_files)?;
                write_i32(&mut w, d.d_dirs)?;
                n += 28;
            }

            // dir_patches (+added_overlay / -removed_base only!)
            write_u32(&mut w, self.dir_patches.len() as u32)?; n += 4;
            for (&dir_id, patch) in &self.dir_patches {
                write_u32(&mut w, dir_id)?;
                write_u32(&mut w, patch.removed_base.len() as u32)?;
                write_u32(&mut w, patch.added_overlay.len() as u32)?;
                n += 12;
                for &rem_id in &patch.removed_base {
                    write_u32(&mut w, rem_id)?;
                    n += 4;
                }
                for &add_oid in &patch.added_overlay {
                    write_u32(&mut w, add_oid)?;
                    n += 4;
                }
            }

            // overlay_nodes
            write_u32(&mut w, self.overlay_nodes.len() as u32)?; n += 4;
            for on in &self.overlay_nodes {
                write_noderef(&mut w, on.parent)?; n += 5;
                let nlen = on.name.len().min(u16::MAX as usize);
                write_u16(&mut w, nlen as u16)?; n += 2;
                w.write_all(&on.name[..nlen])?; n += nlen as u64;
                w.write_all(&[on.flags])?; n += 1;
                write_u64(&mut w, on.alloc)?;
                write_u64(&mut w, on.size)?;
                write_u32(&mut w, on.subtree_files)?;
                write_u32(&mut w, on.subtree_dirs)?;
                write_i64(&mut w, on.mtime_sec)?;
                write_u64(&mut w, on.inode)?;
                write_u64(&mut w, on.dev)?;
                n += 48;
                write_u32(&mut w, on.children.len() as u32)?; n += 4;
                for &c in &on.children {
                    write_noderef(&mut w, c)?;
                    n += 5;
                }
            }

            // tombstoned_base
            write_u32(&mut w, self.tombstoned_base.len() as u32)?; n += 4;
            for &id in &self.tombstoned_base {
                write_u32(&mut w, id)?;
                n += 4;
            }
            // tombstoned_base_dirs
            write_u32(&mut w, self.tombstoned_base_dirs.len() as u32)?; n += 4;
            for &id in &self.tombstoned_base_dirs {
                write_u32(&mut w, id)?;
                n += 4;
            }

            w.flush()?;
            n
        };
        std::fs::rename(&tmp, path)?;
        Ok(bytes)
    }

    /// Load a `.delta` sidecar if it exists and matches the base index (single read + slice parse).
    pub fn load(path: &Path, base_built_at_unix: i64, base_node_count: u64) -> io::Result<Option<Self>> {
        if !path.exists() {
            return Ok(None);
        }
        let buf = std::fs::read(path)?;
        let mut r: &[u8] = &buf;
        let mut magic = [0u8; 8];
        if r.read_exact(&mut magic).is_err() || magic != DELTA_MAGIC {
            return Ok(None);
        }
        let version = read_u32(&mut r)?;
        if version != DELTA_VERSION {
            return Ok(None);
        }
        let b_built = read_i64(&mut r)?;
        let b_nodes = read_u64(&mut r)?;
        if b_built != base_built_at_unix || b_nodes != base_node_count {
            return Ok(None);
        }
        let last_event_id = read_u64(&mut r)?;
        let updated_at_unix = read_i64(&mut r)?;

        let dd_len = read_u32(&mut r)? as usize;
        let mut dir_deltas = FxHashMap::with_capacity_and_hasher(dd_len, Default::default());
        for _ in 0..dd_len {
            let id = read_u32(&mut r)?;
            let d_alloc = read_i64(&mut r)?;
            let d_size = read_i64(&mut r)?;
            let d_files = read_i32(&mut r)?;
            let d_dirs = read_i32(&mut r)?;
            dir_deltas.insert(
                id,
                DirDelta {
                    d_alloc,
                    d_size,
                    d_files,
                    d_dirs,
                },
            );
        }

        let dp_len = read_u32(&mut r)? as usize;
        let mut dir_patches = FxHashMap::with_capacity_and_hasher(dp_len, Default::default());
        for _ in 0..dp_len {
            let dir_id = read_u32(&mut r)?;
            let rem_len = read_u32(&mut r)? as usize;
            let add_len = read_u32(&mut r)? as usize;
            let mut removed_base = FxHashSet::with_capacity_and_hasher(rem_len, Default::default());
            for _ in 0..rem_len {
                removed_base.insert(read_u32(&mut r)?);
            }
            let mut added_overlay = Vec::with_capacity(add_len);
            for _ in 0..add_len {
                added_overlay.push(read_u32(&mut r)?);
            }
            dir_patches.insert(
                dir_id,
                DirPatch {
                    removed_base,
                    added_overlay,
                },
            );
        }

        let on_len = read_u32(&mut r)? as usize;
        let mut overlay_nodes = Vec::with_capacity(on_len);
        for _ in 0..on_len {
            let parent = read_noderef(&mut r)?;
            let nlen = read_u16(&mut r)? as usize;
            let mut name = vec![0u8; nlen];
            r.read_exact(&mut name)?;
            let mut fb = [0u8; 1];
            r.read_exact(&mut fb)?;
            let alloc = read_u64(&mut r)?;
            let size = read_u64(&mut r)?;
            let subtree_files = read_u32(&mut r)?;
            let subtree_dirs = read_u32(&mut r)?;
            let mtime_sec = read_i64(&mut r)?;
            let inode = read_u64(&mut r)?;
            let dev = read_u64(&mut r)?;
            let clen = read_u32(&mut r)? as usize;
            let mut children = Vec::with_capacity(clen);
            for _ in 0..clen {
                children.push(read_noderef(&mut r)?);
            }
            overlay_nodes.push(OverlayNode {
                parent,
                name,
                flags: fb[0],
                alloc,
                size,
                subtree_files,
                subtree_dirs,
                mtime_sec,
                inode,
                dev,
                children,
            });
        }

        let tb_len = read_u32(&mut r)? as usize;
        let mut tombstoned_base = FxHashSet::with_capacity_and_hasher(tb_len, Default::default());
        for _ in 0..tb_len {
            tombstoned_base.insert(read_u32(&mut r)?);
        }
        let tbd_len = read_u32(&mut r)? as usize;
        let mut tombstoned_base_dirs =
            FxHashSet::with_capacity_and_hasher(tbd_len, Default::default());
        for _ in 0..tbd_len {
            tombstoned_base_dirs.insert(read_u32(&mut r)?);
        }

        Ok(Some(Self {
            base_built_at_unix: b_built,
            base_node_count: b_nodes,
            last_event_id,
            updated_at_unix,
            dir_deltas,
            dir_patches,
            overlay_nodes,
            tombstoned_base,
            tombstoned_base_dirs,
        }))
    }
}

#[inline]
fn write_u16<W: Write>(w: &mut W, v: u16) -> io::Result<()> {
    w.write_all(&v.to_le_bytes())
}
#[inline]
fn write_u32<W: Write>(w: &mut W, v: u32) -> io::Result<()> {
    w.write_all(&v.to_le_bytes())
}
#[inline]
fn write_i32<W: Write>(w: &mut W, v: i32) -> io::Result<()> {
    w.write_all(&v.to_le_bytes())
}
#[inline]
fn write_u64<W: Write>(w: &mut W, v: u64) -> io::Result<()> {
    w.write_all(&v.to_le_bytes())
}
#[inline]
fn write_i64<W: Write>(w: &mut W, v: i64) -> io::Result<()> {
    w.write_all(&v.to_le_bytes())
}
#[inline]
fn write_noderef<W: Write>(w: &mut W, r: NodeRef) -> io::Result<()> {
    match r {
        NodeRef::Base(id) => {
            w.write_all(&[0u8])?;
            write_u32(w, id)
        }
        NodeRef::Overlay(id) => {
            w.write_all(&[1u8])?;
            write_u32(w, id)
        }
    }
}

#[inline]
fn read_u16<R: Read>(r: &mut R) -> io::Result<u16> {
    let mut b = [0u8; 2];
    r.read_exact(&mut b)?;
    Ok(u16::from_le_bytes(b))
}
#[inline]
fn read_u32<R: Read>(r: &mut R) -> io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}
#[inline]
fn read_i32<R: Read>(r: &mut R) -> io::Result<i32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(i32::from_le_bytes(b))
}
#[inline]
fn read_u64<R: Read>(r: &mut R) -> io::Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}
#[inline]
fn read_i64<R: Read>(r: &mut R) -> io::Result<i64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(i64::from_le_bytes(b))
}
#[inline]
fn read_noderef<R: Read>(r: &mut R) -> io::Result<NodeRef> {
    let mut tag = [0u8; 1];
    r.read_exact(&mut tag)?;
    let id = read_u32(r)?;
    match tag[0] {
        0 => Ok(NodeRef::Base(id)),
        1 => Ok(NodeRef::Overlay(id)),
        _ => Err(io::Error::new(io::ErrorKind::InvalidData, "invalid NodeRef tag")),
    }
}
