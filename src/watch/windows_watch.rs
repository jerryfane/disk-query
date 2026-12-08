use std::ffi::c_void;
use std::io;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use rustc_hash::FxHashSet;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetFinalPathNameByHandleW, OpenFileById, ReadDirectoryChangesW,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_DIR_NAME,
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
    FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0, FileIdType, OPEN_EXISTING,
};
use windows_sys::Win32::System::Ioctl::{FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL};
use windows_sys::Win32::System::IO::DeviceIoControl;

use crate::platform::canonicalize_clean;
use crate::updater::DirtyEvent;

#[repr(C)]
#[derive(Default)]
struct UsnJournalDataV0 {
    usn_journal_id: u64,
    first_usn: i64,
    next_usn: i64,
    lowest_valid_usn: i64,
    max_usn: i64,
    maximum_size: u64,
    allocation_delta: u64,
}

#[repr(C)]
struct ReadUsnJournalDataV0 {
    start_usn: i64,
    reason_mask: u32,
    return_only_on_close: u32,
    timeout: u64,
    bytes_to_wait_for: u64,
    usn_journal_id: u64,
}

#[repr(C)]
struct UsnRecordV2 {
    record_length: u32,
    major_version: u16,
    minor_version: u16,
    file_reference_number: u64,
    parent_file_reference_number: u64,
    usn: i64,
    time_stamp: i64,
    reason: u32,
    source_info: u32,
    security_id: u32,
    file_attributes: u32,
    file_name_length: u16,
    file_name_offset: u16,
}

#[repr(C)]
struct FileNotifyInformation {
    next_entry_offset: u32,
    action: u32,
    file_name_length: u32,
    file_name: [u16; 1],
}

struct HandleGuard(HANDLE);
impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

fn drive_letter_of(path: &Path) -> Option<char> {
    let clean = canonicalize_clean(path);
    let s = clean.to_str()?;
    let b = s.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        Some((b[0] as char).to_ascii_uppercase())
    } else {
        None
    }
}

fn open_volume_handle(drive: char) -> Option<HandleGuard> {
    let w: Vec<u16> = format!("\\\\.\\{drive}:\0").encode_utf16().collect();
    let h = unsafe {
        CreateFileW(
            w.as_ptr(),
            FILE_READ_DATA | FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null(),
            OPEN_EXISTING,
            0,
            ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE || h.is_null() {
        None
    } else {
        Some(HandleGuard(h))
    }
}

fn query_usn_journal(vol: HANDLE) -> Option<UsnJournalDataV0> {
    let mut data = UsnJournalDataV0::default();
    let mut ret: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            vol,
            FSCTL_QUERY_USN_JOURNAL,
            ptr::null(),
            0,
            &mut data as *mut _ as *mut c_void,
            std::mem::size_of::<UsnJournalDataV0>() as u32,
            &mut ret,
            ptr::null_mut(),
        )
    };
    if ok != 0 {
        Some(data)
    } else {
        None
    }
}

/// Capture the current NTFS USN Change Journal `NextUsn` cursor for `root`'s volume.
/// Returns `0` if running without volume privileges or on non-NTFS volumes.
pub fn current_usn_cursor(root: &Path) -> u64 {
    let Some(drive) = drive_letter_of(root) else {
        return 0;
    };
    let Some(vol) = open_volume_handle(drive) else {
        return 0;
    };
    query_usn_journal(vol.0)
        .map(|d| d.next_usn.max(0) as u64)
        .unwrap_or(0)
}

fn resolve_frn_to_path(vol: HANDLE, frn: u64) -> Option<PathBuf> {
    let desc = FILE_ID_DESCRIPTOR {
        dwSize: std::mem::size_of::<FILE_ID_DESCRIPTOR>() as u32,
        Type: FileIdType,
        Anonymous: FILE_ID_DESCRIPTOR_0 { FileId: frn as i64 },
    };
    let h = unsafe {
        OpenFileById(
            vol,
            &desc,
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null(),
            FILE_FLAG_BACKUP_SEMANTICS,
        )
    };
    if h == INVALID_HANDLE_VALUE || h.is_null() {
        return None;
    }
    let _g = HandleGuard(h);
    let mut buf = vec![0u16; 1024];
    let len = unsafe { GetFinalPathNameByHandleW(h, buf.as_mut_ptr(), buf.len() as u32, 0) };
    if len == 0 || (len as usize) >= buf.len() {
        return None;
    }
    let s = String::from_utf16_lossy(&buf[..len as usize]);
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
    Some(PathBuf::from(stripped))
}

/// One-shot NTFS USN Change Journal replay since `since_usn` (exact Windows equivalent of macOS FSEvents replay).
/// Returns `Ok(Some((dirty_events, new_usn)))`, or `Ok(None)` if USN journal is unavailable/wrapped.
pub fn replay_usn_since(root: &Path, since_usn: u64) -> io::Result<Option<(Vec<DirtyEvent>, u64)>> {
    if since_usn == 0 {
        return Ok(None);
    }
    let canonical_root = canonicalize_clean(root);
    let Some(drive) = drive_letter_of(&canonical_root) else {
        return Ok(None);
    };
    let Some(vol) = open_volume_handle(drive) else {
        return Ok(None);
    };
    let Some(jdata) = query_usn_journal(vol.0) else {
        return Ok(None);
    };
    if (since_usn as i64) < jdata.first_usn {
        // Journal wrapped past our checkpoint -> caller falls back to full scan
        return Ok(None);
    }
    if (since_usn as i64) >= jdata.next_usn {
        return Ok(Some((Vec::new(), jdata.next_usn.max(0) as u64)));
    }

    let mut parent_frns: FxHashSet<u64> = FxHashSet::default();
    let mut cur_usn = since_usn as i64;
    let mut buf = vec![0u8; 64 * 1024];
    let mut iterations = 0usize;

    while cur_usn < jdata.next_usn && iterations < 4096 {
        iterations += 1;
        let req = ReadUsnJournalDataV0 {
            start_usn: cur_usn,
            reason_mask: 0xFFFF_FFFF,
            return_only_on_close: 0,
            timeout: 0,
            bytes_to_wait_for: 0,
            usn_journal_id: jdata.usn_journal_id,
        };
        let mut ret: u32 = 0;
        let ok = unsafe {
            DeviceIoControl(
                vol.0,
                FSCTL_READ_USN_JOURNAL,
                &req as *const _ as *const c_void,
                std::mem::size_of::<ReadUsnJournalDataV0>() as u32,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() as u32,
                &mut ret,
                ptr::null_mut(),
            )
        };
        if ok == 0 || ret < 8 {
            break;
        }
        let next_usn = i64::from_le_bytes(buf[0..8].try_into().unwrap());
        let mut off = 8usize;
        let valid = ret as usize;
        while off + std::mem::size_of::<UsnRecordV2>() <= valid {
            let rec = unsafe { &*(buf.as_ptr().add(off) as *const UsnRecordV2) };
            let rlen = rec.record_length as usize;
            if rlen < std::mem::size_of::<UsnRecordV2>() || off + rlen > valid {
                break;
            }
            if rec.major_version == 2 {
                parent_frns.insert(rec.parent_file_reference_number);
            }
            off += rlen;
        }
        if next_usn <= cur_usn {
            break;
        }
        cur_usn = next_usn;
        if parent_frns.len() > 25_000 {
            // Too many distinct directories changed -> faster to full MFT rescan!
            return Ok(None);
        }
    }

    let mut events = Vec::with_capacity(parent_frns.len());
    for frn in parent_frns {
        if let Some(p) = resolve_frn_to_path(vol.0, frn) {
            if p.starts_with(&canonical_root) {
                events.push(DirtyEvent {
                    path: p,
                    rescan_subtree: false,
                });
            }
        }
    }
    Ok(Some((events, cur_usn.max(0) as u64)))
}

/// Start a persistent live Windows directory watcher using `ReadDirectoryChangesW` (works with
/// or without Administrator privileges on NTFS, ReFS, FAT32, exFAT, and SMB shares).
pub fn start_live_watcher(
    root: &Path,
    pending: Arc<Mutex<Vec<DirtyEvent>>>,
    stop: Arc<AtomicBool>,
) -> io::Result<thread::JoinHandle<()>> {
    let canonical_root = canonicalize_clean(root);
    let root_w: Vec<u16> = format!("\\\\?\\{}\0", canonical_root.display())
        .encode_utf16()
        .collect();
    let h = unsafe {
        CreateFileW(
            root_w.as_ptr(),
            FILE_LIST_DIRECTORY,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE || h.is_null() {
        return Err(io::Error::last_os_error());
    }
    let handle_usize = h as usize;

    Ok(thread::spawn(move || {
        crate::scanner::set_current_thread_background();
        let _guard = HandleGuard(handle_usize as HANDLE);
        let mut buf = vec![0u8; 256 * 1024];
        let notify_filter = FILE_NOTIFY_CHANGE_FILE_NAME
            | FILE_NOTIFY_CHANGE_DIR_NAME
            | FILE_NOTIFY_CHANGE_SIZE
            | FILE_NOTIFY_CHANGE_LAST_WRITE;

        while !stop.load(Ordering::Relaxed) {
            let mut bytes_returned: u32 = 0;
            let ok = unsafe {
                ReadDirectoryChangesW(
                    handle_usize as HANDLE,
                    buf.as_mut_ptr() as *mut c_void,
                    buf.len() as u32,
                    1, // bWatchSubtree = TRUE
                    notify_filter,
                    &mut bytes_returned,
                    ptr::null_mut(),
                    None,
                )
            };
            if ok == 0 {
                // Buffer overflow or transient error -> mark root for rescan (cooldown-guarded)
                pending.lock().unwrap().push(DirtyEvent {
                    path: canonical_root.clone(),
                    rescan_subtree: true,
                });
                thread::sleep(std::time::Duration::from_millis(500));
                continue;
            }
            if bytes_returned == 0 {
                pending.lock().unwrap().push(DirtyEvent {
                    path: canonical_root.clone(),
                    rescan_subtree: true,
                });
                continue;
            }

            let mut local = Vec::new();
            let valid = (bytes_returned as usize).min(buf.len());
            let mut off = 0usize;
            let hdr_min = std::mem::offset_of!(FileNotifyInformation, file_name);
            while off + hdr_min <= valid {
                let info = unsafe { &*(buf.as_ptr().add(off) as *const FileNotifyInformation) };
                let nbytes = info.file_name_length as usize;
                let nu16 = nbytes / 2;
                if off + hdr_min + nbytes <= valid && nu16 > 0 {
                    let slice = unsafe {
                        std::slice::from_raw_parts(
                            buf.as_ptr().add(off + hdr_min) as *const u16,
                            nu16,
                        )
                    };
                    let rel = String::from_utf16_lossy(slice);
                    let full = canonical_root.join(&rel);
                    let dirty_dir = full
                        .parent()
                        .map(|p| p.to_path_buf())
                        .unwrap_or_else(|| canonical_root.clone());
                    local.push(DirtyEvent {
                        path: dirty_dir,
                        rescan_subtree: false,
                    });
                }
                if info.next_entry_offset == 0 {
                    break;
                }
                off += info.next_entry_offset as usize;
            }

            if !local.is_empty() {
                pending.lock().unwrap().extend(local);
            }
        }
    }))
}
