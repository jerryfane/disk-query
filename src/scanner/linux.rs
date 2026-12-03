use std::io;
use std::mem::MaybeUninit;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr;

use io_uring::{opcode, types, IoUring};

use crate::format::{KIND_DIR, KIND_FILE, KIND_OTHER, KIND_SYMLINK};
use crate::scanner::DirEntryMeta;

pub struct OwnedFd(pub libc::c_int);

impl Drop for OwnedFd {
    fn drop(&mut self) {
        if self.0 >= 0 {
            unsafe {
                libc::close(self.0);
            }
        }
    }
}

pub fn set_worker_qos() {}

/// OpenZFS Linux `statfs.f_type` magic (`ZFS_SUPER_MAGIC`).
/// On OpenZFS, a directory's `st_size` equals its exact entry count + 2 (`.` and `..`),
/// allowing us to skip `getdents64` on empty dirs (`st_size == 2`) and skip the redundant
/// second EOF `getdents64` syscall on non-empty dirs.
pub const ZFS_SUPER_MAGIC: i64 = 0x2fc1_2fc1;

pub fn is_zfs_path(path: &Path) -> bool {
    let bytes = path.as_os_str().as_bytes();
    let mut stack_buf = MaybeUninit::<[u8; 4096]>::uninit();
    let heap_buf;
    let ptr = if bytes.len() < 4096 {
        let base = stack_buf.as_mut_ptr() as *mut u8;
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), base, bytes.len());
            *base.add(bytes.len()) = 0;
        }
        base as *const libc::c_char
    } else {
        let mut v = Vec::with_capacity(bytes.len() + 1);
        v.extend_from_slice(bytes);
        v.push(0);
        heap_buf = v;
        heap_buf.as_ptr() as *const libc::c_char
    };
    let mut sfs = MaybeUninit::<libc::statfs>::uninit();
    let rc = unsafe { libc::statfs(ptr, sfs.as_mut_ptr()) };
    if rc != 0 {
        return false;
    }
    let sfs = unsafe { sfs.assume_init() };
    (sfs.f_type as i64) == ZFS_SUPER_MAGIC
}

pub fn default_optimal_threads() -> usize {
    // 3x available CPUs (clamped 8..=64) keeps storage queues saturated across blocking
    // VFS `statx`/`getdents64` calls without spawning kernel `io-wq` thread storms.
    std::thread::available_parallelism()
        .map(|n| (n.get().saturating_mul(3)).clamp(8, 64))
        .unwrap_or(24)
}

#[derive(Clone, Copy)]
struct PendingStatx {
    d_ino: u64,
    name_off: u32,
    name_len: u16,
    d_type: u8,
}

const DEFAULT_URING_BATCH: usize = 128;

/// Per-worker reusable Linux I/O state:
/// - persistent per-thread `IoUring` (`SINGLE_ISSUER | COOP_TASKRUN`) for batched `IORING_OP_STATX`
/// - reusable `pending` & `statx_bufs` arenas (zero per-dir heap allocs, zero `memset`)
pub struct LinuxWorkerState {
    ring: Option<IoUring>,
    pending: Vec<PendingStatx>,
    statx_bufs: Vec<MaybeUninit<libc::statx>>,
    uring_batch: usize,
    sort_by_ino: bool,
}

impl LinuxWorkerState {
    pub fn new() -> Self {
        // Direct `statx` is default: under ZFS ARC eviction pressure, per-thread `io_uring`
        // `IORING_OP_STATX` spawns many `io-wq` threads that contend on `arc_wait_for_eviction`.
        // Opt in to batched `io_uring` via `SQ_IO_URING=1` when desired.
        let enable_uring = std::env::var_os("SQ_IO_URING").is_some()
            && std::env::var_os("SQ_NO_IO_URING").is_none();
        let sort_by_ino = std::env::var_os("SQ_NO_INO_SORT").is_none();
        let uring_batch = std::env::var("SQ_URING_BATCH")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .map(|n| n.clamp(4, 256))
            .unwrap_or(DEFAULT_URING_BATCH);

        let ring = if !enable_uring {
            None
        } else {
            let entries = (uring_batch as u32).next_power_of_two().max(64);
            IoUring::builder()
                .setup_single_issuer()
                .setup_coop_taskrun()
                .build(entries)
                .or_else(|_| IoUring::new(entries))
                .ok()
        };

        let mut statx_bufs = Vec::with_capacity(if ring.is_some() { uring_batch } else { 0 });
        if ring.is_some() {
            statx_bufs.resize_with(uring_batch, MaybeUninit::uninit);
        }

        Self {
            ring,
            pending: Vec::with_capacity(256),
            statx_bufs,
            uring_batch,
            sort_by_ino,
        }
    }
}

/// Fast `fstat(fd)` on an already-open directory fd: ZERO path lookup, ZERO `zpl_lookup`/`zap_lookup`.
/// Returns `(mtime_sec, inode, dev, st_size)`.
#[inline]
pub fn fstat_dir_fd(fd: libc::c_int) -> io::Result<(i64, u64, u64, i64)> {
    let mut st = MaybeUninit::<libc::stat>::uninit();
    let rc = unsafe { libc::fstat(fd, st.as_mut_ptr()) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    let st = unsafe { st.assume_init() };
    Ok((st.st_mtime as i64, st.st_ino as u64, st.st_dev as u64, st.st_size as i64))
}

/// Zero-heap-allocation, zero-memset directory open (`openat` when `parent_fd` is `Some`, else `open`).
/// Prefers `O_NOATIME`, gracefully falling back on EPERM.
#[inline]
pub fn open_dir_fd(parent_fd: Option<libc::c_int>, name_or_path: &[u8]) -> io::Result<OwnedFd> {
    let base_flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW;
    let mut stack_buf = MaybeUninit::<[u8; 4096]>::uninit();
    let heap_buf;
    let ptr = if name_or_path.len() < 4096 {
        let base = stack_buf.as_mut_ptr() as *mut u8;
        unsafe {
            ptr::copy_nonoverlapping(name_or_path.as_ptr(), base, name_or_path.len());
            *base.add(name_or_path.len()) = 0;
        }
        base as *const libc::c_char
    } else {
        let mut v = Vec::with_capacity(name_or_path.len() + 1);
        v.extend_from_slice(name_or_path);
        v.push(0);
        heap_buf = v;
        heap_buf.as_ptr() as *const libc::c_char
    };

    let mut fd = match parent_fd {
        Some(pfd) => unsafe { libc::openat(pfd, ptr, base_flags | libc::O_NOATIME) },
        None => unsafe { libc::open(ptr, base_flags | libc::O_NOATIME) },
    };
    if fd < 0 {
        fd = match parent_fd {
            Some(pfd) => unsafe { libc::openat(pfd, ptr, base_flags) },
            None => unsafe { libc::open(ptr, base_flags) },
        };
    }
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(OwnedFd(fd))
}

#[inline]
fn emit_statx_result<F>(
    name: &[u8],
    d_ino: u64,
    d_type: u8,
    rc: i32,
    stx: &libc::statx,
    visit: &mut F,
) where
    F: FnMut(&[u8], u8, u64, u64, i64, u64, u64, u32, u32),
{
    if rc == 0 {
        let mode_type = (stx.stx_mode as u32) & (libc::S_IFMT as u32);
        let kind = match mode_type {
            x if x == libc::S_IFREG as u32 => KIND_FILE,
            x if x == libc::S_IFDIR as u32 => KIND_DIR,
            x if x == libc::S_IFLNK as u32 => KIND_SYMLINK,
            _ => KIND_OTHER,
        };
        let dev = libc::makedev(stx.stx_dev_major, stx.stx_dev_minor) as u64;
        let alloc = stx.stx_blocks.saturating_mul(512);
        let size = stx.stx_size;
        let sa = if kind == KIND_FILE { alloc } else { 0 };
        let ss = if kind == KIND_FILE { size } else { 0 };
        visit(
            name,
            kind,
            sa,
            ss,
            stx.stx_mtime.tv_sec,
            stx.stx_ino,
            dev,
            stx.stx_nlink,
            u32::MAX,
        );
    } else {
        let kind = match d_type {
            libc::DT_REG => KIND_FILE,
            libc::DT_DIR => KIND_DIR,
            libc::DT_LNK => KIND_SYMLINK,
            _ => KIND_OTHER,
        };
        visit(name, kind, 0, 0, 0, d_ino, 0, 1, u32::MAX);
    }
}

/// High-speed Linux directory visitor:
/// - `getdents64(2)` (128 KiB buffer)
/// - Skips `statx()` completely for `DT_DIR` (resolved via `fstat(child_fd)` after `openat`),
///   `DT_LNK`, and special files (FIFOs/sockets/devices) when `skip_non_reg_statx == true`
/// - Sorts regular files by `d_ino` to access ZFS dnodes / ext4/XFS inode blocks sequentially
/// - Batches up to 128 `IORING_OP_STATX` ops per single `io_uring_enter` syscall (slashing
///   syscall/SRSO overhead and pipelining parallel NVMe/HDD reads) with automatic fallback.
pub fn read_dir_fd_visit<F>(
    fd: libc::c_int,
    parent_dev: u64,
    expected_entries: u32,
    skip_non_reg_statx: bool,
    scratch: &mut Vec<u8>,
    state: &mut LinuxWorkerState,
    mut visit: F,
) -> io::Result<()>
where
    F: FnMut(&[u8], u8, u64, u64, i64, u64, u64, u32, u32),
{
    if expected_entries == 0 {
        return Ok(());
    }
    if scratch.len() < 128 * 1024 {
        scratch.resize(128 * 1024, 0);
    }

    let statx_flags = libc::AT_SYMLINK_NOFOLLOW | libc::AT_STATX_DONT_SYNC;
    let statx_mask = libc::STATX_TYPE
        | libc::STATX_INO
        | libc::STATX_NLINK
        | libc::STATX_SIZE
        | libc::STATX_BLOCKS
        | libc::STATX_MTIME;

    let mut seen_entries: u32 = 0;

    loop {
        let nread = unsafe {
            libc::syscall(
                libc::SYS_getdents64,
                fd,
                scratch.as_mut_ptr(),
                scratch.len(),
            )
        };
        if nread < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(err);
        }
        if nread == 0 {
            break;
        }

        let buf = &scratch[..nread as usize];
        state.pending.clear();
        let mut pos = 0usize;

        while pos + 19 <= buf.len() {
            let d_ino = unsafe { ptr::read_unaligned(buf.as_ptr().add(pos) as *const u64) };
            let d_reclen =
                unsafe { ptr::read_unaligned(buf.as_ptr().add(pos + 16) as *const u16) } as usize;
            let d_type = buf[pos + 18];
            if d_reclen < 19 || pos + d_reclen > buf.len() {
                break;
            }

            let name_off = pos + 19;
            let max_name = d_reclen - 19;
            let raw_name = &buf[name_off..name_off + max_name];
            let nul = raw_name.iter().position(|&b| b == 0).unwrap_or(raw_name.len());
            let name = &raw_name[..nul];

            if !name.is_empty() && name != b"." && name != b".." {
                seen_entries = seen_entries.saturating_add(1);
                if skip_non_reg_statx {
                    match d_type {
                        libc::DT_DIR => {
                            // Zero-statx dir fast path: exact mtime/dev resolved via fstat(child_fd) after openat!
                            visit(name, KIND_DIR, 0, 0, 0, d_ino, parent_dev, 2, u32::MAX);
                        }
                        libc::DT_LNK => {
                            visit(name, KIND_SYMLINK, 0, 0, 0, d_ino, parent_dev, 1, u32::MAX);
                        }
                        libc::DT_FIFO | libc::DT_SOCK | libc::DT_CHR | libc::DT_BLK => {
                            visit(name, KIND_OTHER, 0, 0, 0, d_ino, parent_dev, 1, u32::MAX);
                        }
                        _ => {
                            // DT_REG or DT_UNKNOWN -> needs statx
                            state.pending.push(PendingStatx {
                                d_ino,
                                name_off: name_off as u32,
                                name_len: nul as u16,
                                d_type,
                            });
                        }
                    }
                } else {
                    state.pending.push(PendingStatx {
                        d_ino,
                        name_off: name_off as u32,
                        name_len: nul as u16,
                        d_type,
                    });
                }
            }

            pos += d_reclen;
        }

        if state.pending.is_empty() {
            if expected_entries != u32::MAX && seen_entries >= expected_entries {
                break;
            }
            continue;
        }

        // Sort by d_ino so ZFS dnodes (32 per 16 KiB block) & ext4/XFS inodes are read sequentially!
        if state.sort_by_ino && state.pending.len() > 2 {
            state.pending.sort_unstable_by_key(|e| e.d_ino);
        }

        let batch_cap = state.uring_batch;
        let total = state.pending.len();
        let mut start = 0usize;

        while start < total {
            let end = (start + batch_cap).min(total);
            let count = end - start;

            // Use batched io_uring IORING_OP_STATX for >= 4 entries; direct statx for tiny dirs (1-3 files)
            if count >= 4 && state.ring.is_some() {
                let ring = state.ring.as_mut().unwrap();
                let mut submitted = 0usize;
                {
                    let mut sq = ring.submission();
                    for i in 0..count {
                        let ent = state.pending[start + i];
                        let name_ptr =
                            unsafe { buf.as_ptr().add(ent.name_off as usize) as *const libc::c_char };
                        let stx_ptr =
                            state.statx_bufs[i].as_mut_ptr() as *mut io_uring::types::statx;
                        let sqe = opcode::Statx::new(types::Fd(fd), name_ptr, stx_ptr)
                            .flags(statx_flags)
                            .mask(statx_mask)
                            .build()
                            .user_data(i as u64);
                        if unsafe { sq.push(&sqe) }.is_err() {
                            break;
                        }
                        submitted += 1;
                    }
                }

                if submitted > 0 && ring.submit_and_wait(submitted).is_ok() {
                    let mut cq = ring.completion();
                    let mut completed = 0usize;
                    while completed < submitted {
                        if let Some(cqe) = cq.next() {
                            let i = cqe.user_data() as usize;
                            let ent = state.pending[start + i];
                            let name = &buf
                                [ent.name_off as usize..ent.name_off as usize + ent.name_len as usize];
                            let stx = unsafe { state.statx_bufs[i].assume_init_ref() };
                            emit_statx_result(
                                name,
                                ent.d_ino,
                                ent.d_type,
                                cqe.result(),
                                stx,
                                &mut visit,
                            );
                            completed += 1;
                        } else {
                            drop(cq);
                            let _ = ring.submit_and_wait(submitted - completed);
                            cq = ring.completion();
                        }
                    }
                    start += submitted;
                    continue;
                }
            }

            // Direct synchronous statx fallback (zero-memset MaybeUninit)
            let mut stx_uninit = MaybeUninit::<libc::statx>::uninit();
            for i in 0..count {
                let ent = state.pending[start + i];
                let name_ptr =
                    unsafe { buf.as_ptr().add(ent.name_off as usize) as *const libc::c_char };
                let name = &buf
                    [ent.name_off as usize..ent.name_off as usize + ent.name_len as usize];
                let rc = unsafe {
                    libc::statx(
                        fd,
                        name_ptr,
                        statx_flags,
                        statx_mask,
                        stx_uninit.as_mut_ptr(),
                    )
                };
                let stx = unsafe { stx_uninit.assume_init_ref() };
                emit_statx_result(name, ent.d_ino, ent.d_type, rc, stx, &mut visit);
            }
            start = end;
        }

        // OpenZFS fast path: skip redundant 2nd EOF `getdents64` syscall once all entries are read!
        if expected_entries != u32::MAX && seen_entries >= expected_entries {
            break;
        }
    }

    Ok(())
}

pub fn read_dir_fast(path: &Path, scratch: &mut Vec<u8>) -> io::Result<Vec<DirEntryMeta>> {
    let fd = open_dir_fd(None, path.as_os_str().as_bytes())?;
    let mut state = LinuxWorkerState::new();
    let mut entries = Vec::with_capacity(64);
    read_dir_fd_visit(
        fd.0,
        0,
        u32::MAX,
        false, // updater needs full statx including dir mtime
        scratch,
        &mut state,
        |name, kind, self_alloc, self_size, mtime_sec, inode, dev, nlink, _ec| {
            entries.push(DirEntryMeta {
                name: name.to_vec(),
                kind,
                self_alloc,
                self_size,
                mtime_sec,
                inode,
                dev,
                nlink,
            });
        },
    )?;
    Ok(entries)
}
