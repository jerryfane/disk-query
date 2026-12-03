use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use rustc_hash::FxHashSet;

use crate::updater::DirtyEvent;

const ZFS_SNAP_NAME: &str = "sq-last";

/// Incremental ZFS change discovery via `zfs diff -H <dataset>@sq-last`.
/// Runs in milliseconds even on multi-terabyte ZFS datasets with tens of millions of files,
/// then rolls the bookmark snapshot forward cleanly.
pub fn zfs_diff_dirty_dirs(dataset: &str) -> io::Result<Option<Vec<DirtyEvent>>> {
    let prev_snap = format!("{dataset}@{ZFS_SNAP_NAME}");
    let tmp_snap = format!("{dataset}@{ZFS_SNAP_NAME}-next");

    // Check if baseline snapshot exists; if not, create it and fall back to full scan once.
    let exists = Command::new("zfs")
        .args(["list", "-H", "-t", "snapshot", &prev_snap])
        .output();
    match exists {
        Ok(out) if out.status.success() => {}
        _ => {
            let _ = Command::new("zfs").args(["snapshot", &prev_snap]).status();
            return Ok(None);
        }
    }

    let _ = Command::new("zfs").args(["destroy", &tmp_snap]).status();
    let mk = Command::new("zfs").args(["snapshot", &tmp_snap]).status()?;
    if !mk.success() {
        return Ok(None);
    }

    let diff_out = Command::new("zfs")
        .args(["diff", "-H", &prev_snap, &tmp_snap])
        .output()?;
    if !diff_out.status.success() {
        let _ = Command::new("zfs").args(["destroy", &tmp_snap]).status();
        return Ok(None);
    }

    let mut dirty_dirs: FxHashSet<PathBuf> = FxHashSet::default();
    let stdout = String::from_utf8_lossy(&diff_out.stdout);
    for line in stdout.lines() {
        // Format: <change>\t<path>[\t<new_path>]
        let mut parts = line.split('\t');
        let Some(_kind) = parts.next() else { continue };
        for raw_path in parts {
            let p = Path::new(raw_path);
            if let Some(parent) = p.parent() {
                dirty_dirs.insert(parent.to_path_buf());
            } else {
                dirty_dirs.insert(p.to_path_buf());
            }
        }
    }

    // Rotate snapshot forward: destroy old, rename next -> last
    let _ = Command::new("zfs").args(["destroy", &prev_snap]).status();
    let _ = Command::new("zfs")
        .args(["rename", &tmp_snap, &prev_snap])
        .status();

    let events = dirty_dirs
        .into_iter()
        .map(|path| DirtyEvent {
            path,
            rescan_subtree: false,
        })
        .collect();
    Ok(Some(events))
}

/// Start a whole-filesystem `fanotify` watcher using `FAN_MARK_FILESYSTEM` (Linux 4.20+,
/// requires CAP_SYS_ADMIN / root). Uses 1 single fd for the entire mount with zero watch limits.
pub fn try_start_fanotify(
    root: &Path,
    pending: Arc<Mutex<Vec<DirtyEvent>>>,
    stop: Arc<AtomicBool>,
) -> io::Result<thread::JoinHandle<()>> {
    let fan_fd = unsafe {
        libc::fanotify_init(
            libc::FAN_CLASS_NOTIF | libc::FAN_CLOEXEC | libc::FAN_NONBLOCK,
            (libc::O_RDONLY | libc::O_LARGEFILE | libc::O_CLOEXEC) as libc::c_uint,
        )
    };
    if fan_fd < 0 {
        return Err(io::Error::last_os_error());
    }

    let cpath = CString::new(root.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "interior NUL in path"))?;

    let mask: u64 = libc::FAN_CLOSE_WRITE | libc::FAN_MODIFY | libc::FAN_ONDIR;

    let rc = unsafe {
        libc::fanotify_mark(
            fan_fd,
            libc::FAN_MARK_ADD | libc::FAN_MARK_FILESYSTEM,
            mask,
            libc::AT_FDCWD,
            cpath.as_ptr(),
        )
    };
    if rc < 0 {
        let err = io::Error::last_os_error();
        unsafe { libc::close(fan_fd) };
        return Err(err);
    }

    let root_owned = root.to_path_buf();
    let handle = thread::spawn(move || {
        let mut buf = vec![0u8; 64 * 1024];
        let mut fd_link_buf = [0u8; 4096];

        while !stop.load(Ordering::Relaxed) {
            let mut pfd = libc::pollfd {
                fd: fan_fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let prc = unsafe { libc::poll(&mut pfd, 1, 500) };
            if prc <= 0 {
                continue;
            }
            let nread = unsafe {
                libc::read(
                    fan_fd,
                    buf.as_mut_ptr() as *mut libc::c_void,
                    buf.len(),
                )
            };
            if nread <= 0 {
                continue;
            }

            let mut offset = 0usize;
            let nread = nread as usize;
            let mut local = Vec::new();
            let meta_sz = std::mem::size_of::<libc::fanotify_event_metadata>();

            while offset + meta_sz <= nread {
                let meta = unsafe {
                    std::ptr::read_unaligned(
                        buf.as_ptr().add(offset) as *const libc::fanotify_event_metadata
                    )
                };
                if meta.event_len < meta_sz as u32 {
                    break;
                }
                if (meta.mask & libc::FAN_Q_OVERFLOW) != 0 {
                    local.push(DirtyEvent {
                        path: root_owned.clone(),
                        rescan_subtree: true,
                    });
                } else if meta.fd >= 0 {
                    let proc_fd = format!("/proc/self/fd/{}\0", meta.fd);
                    let len = unsafe {
                        libc::readlink(
                            proc_fd.as_ptr() as *const libc::c_char,
                            fd_link_buf.as_mut_ptr() as *mut libc::c_char,
                            fd_link_buf.len(),
                        )
                    };
                    unsafe { libc::close(meta.fd) };
                    if len > 0 {
                        let p = PathBuf::from(std::ffi::OsStr::from_bytes(
                            &fd_link_buf[..len as usize],
                        ));
                        if p.starts_with(&root_owned) {
                            let dir = if (meta.mask & libc::FAN_ONDIR) != 0 {
                                p
                            } else {
                                p.parent().unwrap_or(&root_owned).to_path_buf()
                            };
                            local.push(DirtyEvent {
                                path: dir,
                                rescan_subtree: false,
                            });
                        }
                    }
                }
                offset += meta.event_len as usize;
            }

            if !local.is_empty() {
                pending.lock().unwrap().extend(local);
            }
        }
        unsafe { libc::close(fan_fd) };
    });

    Ok(handle)
}
