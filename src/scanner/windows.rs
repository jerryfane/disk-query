use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr;
use std::sync::atomic::Ordering;
use std::time::Instant;

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetFileAttributesExW, GetFileInformationByHandle, GetVolumeInformationW,
    ReadFile, SetFilePointerEx, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_BEGIN, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_SEQUENTIAL_SCAN, FILE_LIST_DIRECTORY,
    FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    GetFileExInfoStandard, OPEN_EXISTING, WIN32_FILE_ATTRIBUTE_DATA,
};
use windows_sys::Win32::System::Ioctl::FSCTL_GET_NTFS_VOLUME_DATA;
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
};

use crate::format::{FLAG_HARDLINK_DEDUP, FLAG_MULTI_LINK, KIND_DIR, KIND_FILE, KIND_SYMLINK};
use crate::platform::canonicalize_clean;
use crate::scanner::{
    is_private_dir_name, pack_ref, DirEntryMeta, RawNode, RootMeta, ScanOptions, ScanResult,
    WorkerSlab, ROOT_REF,
};

const FILE_ID_FULL_DIRECTORY_INFORMATION_CLASS: u32 = 38;
const FILE_OPEN: u32 = 1;
const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x0000_0020;
const FILE_OPEN_FOR_BACKUP_INTENT: u32 = 0x0000_4000;
const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const SYNCHRONIZE: u32 = 0x0010_0000;
const OBJ_CASE_INSENSITIVE: u32 = 0x0000_0040;
const STATUS_NO_MORE_FILES: i32 = 0x8000_0006u32 as i32;
const STATUS_NO_SUCH_FILE: i32 = 0xC000_000Fu32 as i32;

/// Seconds between Windows FILETIME epoch (1601-01-01) and Unix epoch (1970-01-01).
const WINDOWS_TO_UNIX_EPOCH_SECS: i64 = 11_644_473_600;

#[inline]
pub(crate) fn filetime_to_unix_secs(ft: i64) -> i64 {
    if ft <= 0 {
        return 0;
    }
    (ft / 10_000_000) - WINDOWS_TO_UNIX_EPOCH_SECS
}

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *mut u16,
}

#[repr(C)]
struct ObjectAttributes {
    length: u32,
    root_directory: HANDLE,
    object_name: *mut UnicodeString,
    attributes: u32,
    security_descriptor: *mut c_void,
    security_quality_of_service: *mut c_void,
}

#[repr(C)]
struct IoStatusBlock {
    status: i32,
    _pad: u32,
    information: usize,
}

#[repr(C)]
struct FileIdFullDirInformation {
    next_entry_offset: u32,
    file_index: u32,
    creation_time: i64,
    last_access_time: i64,
    last_write_time: i64,
    change_time: i64,
    end_of_file: i64,
    allocation_size: i64,
    file_attributes: u32,
    file_name_length: u32,
    ea_size: u32,
    file_id: i64,
    file_name: [u16; 1],
}

#[link(name = "ntdll")]
extern "system" {
    fn NtQueryDirectoryFile(
        file_handle: HANDLE,
        event: HANDLE,
        apc_routine: *mut c_void,
        apc_context: *mut c_void,
        io_status_block: *mut IoStatusBlock,
        file_information: *mut c_void,
        length: u32,
        file_information_class: u32,
        return_single_entry: u8,
        file_name: *mut UnicodeString,
        restart_scan: u8,
    ) -> i32;

    fn NtCreateFile(
        file_handle: *mut HANDLE,
        desired_access: u32,
        object_attributes: *mut ObjectAttributes,
        io_status_block: *mut IoStatusBlock,
        allocation_size: *mut i64,
        file_attributes: u32,
        share_access: u32,
        create_disposition: u32,
        create_options: u32,
        ea_buffer: *mut c_void,
        ea_length: u32,
    ) -> i32;
}

pub struct DirHandle(pub HANDLE);

impl Drop for DirHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

pub fn set_worker_qos(background: bool) {
    if background {
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN as i32);
        }
    }
}

pub fn default_optimal_threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get().clamp(4, 16))
        .unwrap_or(8)
}

fn to_wide_verbatim(path: &Path) -> Vec<u16> {
    let s = path.as_os_str();
    let mut wide: Vec<u16> = Vec::with_capacity(s.len() + 8);
    let raw: Vec<u16> = s.encode_wide().collect();
    let already_prefixed = raw.len() >= 4
        && raw[0] == b'\\' as u16
        && raw[1] == b'\\' as u16
        && (raw[2] == b'?' as u16 || raw[2] == b'.' as u16)
        && raw[3] == b'\\' as u16;
    if !already_prefixed {
        if raw.len() >= 2 && raw[0] == b'\\' as u16 && raw[1] == b'\\' as u16 {
            // UNC path \\server\share -> \\?\UNC\server\share
            for &b in b"\\\\?\\UNC\\" {
                wide.push(b as u16);
            }
            wide.extend_from_slice(&raw[2..]);
        } else {
            for &b in b"\\\\?\\" {
                wide.push(b as u16);
            }
            wide.extend_from_slice(&raw);
        }
    } else {
        wide.extend_from_slice(&raw);
    }
    wide.push(0);
    wide
}

/// Open an absolute directory path with Win32 `CreateFileW` (handles >260 char paths via `\\?\`).
pub fn open_dir_handle_abs(path: &Path) -> io::Result<DirHandle> {
    let wide = to_wide_verbatim(path);
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_LIST_DIRECTORY | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        Err(io::Error::last_os_error())
    } else {
        Ok(DirHandle(handle))
    }
}

/// Open a direct child directory relative to `parent_handle` via `NtCreateFile`
/// (exact Windows kernel equivalent of Unix `openat(dirfd, name)` — zero full-path parsing!).
pub fn open_dir_handle_rel(parent: HANDLE, child_utf8: &[u8]) -> io::Result<DirHandle> {
    let s = std::str::from_utf8(child_utf8)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "non-utf8 child name"))?;
    let mut wide: Vec<u16> = s.encode_utf16().collect();
    if wide.is_empty() || wide.len() * 2 > u16::MAX as usize {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid child name"));
    }
    let byte_len = (wide.len() * 2) as u16;
    let mut us = UnicodeString {
        length: byte_len,
        maximum_length: byte_len,
        buffer: wide.as_mut_ptr(),
    };
    let mut oa = ObjectAttributes {
        length: std::mem::size_of::<ObjectAttributes>() as u32,
        root_directory: parent,
        object_name: &mut us,
        attributes: OBJ_CASE_INSENSITIVE,
        security_descriptor: ptr::null_mut(),
        security_quality_of_service: ptr::null_mut(),
    };
    let mut iosb = IoStatusBlock {
        status: 0,
        _pad: 0,
        information: 0,
    };
    let mut handle: HANDLE = ptr::null_mut();
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            FILE_LIST_DIRECTORY | SYNCHRONIZE,
            &mut oa,
            &mut iosb,
            ptr::null_mut(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            FILE_DIRECTORY_FILE
                | FILE_SYNCHRONOUS_IO_NONALERT
                | FILE_OPEN_FOR_BACKUP_INTENT
                | FILE_OPEN_REPARSE_POINT,
            ptr::null_mut(),
            0,
        )
    };
    if status < 0 || handle.is_null() {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("NtCreateFile failed: 0x{:08x}", status as u32),
        ))
    } else {
        Ok(DirHandle(handle))
    }
}

/// Zero-allocation streaming reader using `ntdll!NtQueryDirectoryFile(FileIdFullDirectoryInformation)`.
/// Returns `name_utf8, kind, alloc, size, mtime_sec, inode` in a single kernel call per 128 KiB batch!
pub fn read_dir_handle_visit<F>(
    handle: HANDLE,
    scratch: &mut Vec<u8>,
    mut on_entry: F,
) -> io::Result<()>
where
    F: FnMut(&[u8], u8, u64, u64, i64, u64),
{
    if scratch.len() < 128 * 1024 {
        scratch.resize(128 * 1024, 0);
    }
    let mut name_utf8 = String::with_capacity(256);
    let mut restart: u8 = 1;

    loop {
        let mut iosb = IoStatusBlock {
            status: 0,
            _pad: 0,
            information: 0,
        };
        let status = unsafe {
            NtQueryDirectoryFile(
                handle,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut iosb,
                scratch.as_mut_ptr() as *mut c_void,
                scratch.len() as u32,
                FILE_ID_FULL_DIRECTORY_INFORMATION_CLASS,
                0,
                ptr::null_mut(),
                restart,
            )
        };
        restart = 0;

        if status == STATUS_NO_MORE_FILES || status == STATUS_NO_SUCH_FILE {
            break;
        }
        if status < 0 {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                format!("NtQueryDirectoryFile failed: 0x{:08x}", status as u32),
            ));
        }

        let valid_bytes = iosb.information.min(scratch.len());
        let mut offset = 0usize;
        let hdr_min = std::mem::offset_of!(FileIdFullDirInformation, file_name);
        while offset + hdr_min <= valid_bytes {
            let entry = unsafe { &*(scratch.as_ptr().add(offset) as *const FileIdFullDirInformation) };
            let name_bytes_len = entry.file_name_length as usize;
            let name_u16_len = name_bytes_len / 2;
            let name_ptr = unsafe { scratch.as_ptr().add(offset + hdr_min) as *const u16 };
            if offset + hdr_min + name_bytes_len <= valid_bytes && name_u16_len > 0 {
                let name_u16 = unsafe { std::slice::from_raw_parts(name_ptr, name_u16_len) };
                let is_dot = name_u16 == [b'.' as u16]
                    || name_u16 == [b'.' as u16, b'.' as u16];
                if !is_dot {
                    name_utf8.clear();
                    for ch in std::char::decode_utf16(name_u16.iter().copied()) {
                        name_utf8.push(ch.unwrap_or(std::char::REPLACEMENT_CHARACTER));
                    }
                    let attrs = entry.file_attributes;
                    let is_reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
                    let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0;
                    let kind = if is_reparse {
                        KIND_SYMLINK
                    } else if is_dir {
                        KIND_DIR
                    } else {
                        KIND_FILE
                    };
                    let size = entry.end_of_file.max(0) as u64;
                    let alloc = entry.allocation_size.max(0) as u64;
                    let mtime = filetime_to_unix_secs(entry.last_write_time);
                    let inode = entry.file_id as u64;
                    on_entry(
                        name_utf8.as_bytes(),
                        kind,
                        if kind == KIND_FILE { alloc } else { 0 },
                        if kind == KIND_FILE { size } else { 0 },
                        mtime,
                        inode,
                    );
                }
            }
            if entry.next_entry_offset == 0 {
                break;
            }
            offset += entry.next_entry_offset as usize;
        }
    }
    Ok(())
}

/// Single-directory reader for incremental delta updates on Windows.
pub fn read_dir_bulk_win(path: &Path, scratch: &mut Vec<u8>) -> io::Result<Vec<DirEntryMeta>> {
    let dir = open_dir_handle_abs(path)?;
    let dev = volume_serial_of_handle(dir.0);
    let mut out = Vec::new();
    read_dir_handle_visit(dir.0, scratch, |name, kind, alloc, size, mtime, inode| {
        out.push(DirEntryMeta {
            name: name.to_vec(),
            kind,
            self_alloc: alloc,
            self_size: size,
            mtime_sec: mtime,
            inode,
            dev,
            nlink: 1,
        });
    })?;
    Ok(out)
}

pub fn volume_serial_of_handle(handle: HANDLE) -> u64 {
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(handle, &mut info) };
    if ok != 0 {
        info.dwVolumeSerialNumber as u64
    } else {
        0
    }
}

pub fn stat_path_win(path: &Path) -> io::Result<RootMeta> {
    let wide = to_wide_verbatim(path);
    let mut data: WIN32_FILE_ATTRIBUTE_DATA = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        GetFileAttributesExW(
            wide.as_ptr(),
            GetFileExInfoStandard,
            &mut data as *mut _ as *mut c_void,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let attrs = data.dwFileAttributes;
    let is_reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
    let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0;
    let kind = if is_dir {
        KIND_DIR
    } else if is_reparse {
        KIND_SYMLINK
    } else {
        KIND_FILE
    };
    let size = ((data.nFileSizeHigh as u64) << 32) | (data.nFileSizeLow as u64);
    let ft = ((data.ftLastWriteTime.dwHighDateTime as i64) << 32)
        | (data.ftLastWriteTime.dwLowDateTime as i64);
    let mtime_sec = filetime_to_unix_secs(ft);

    let (dev, inode) = if let Ok(h) = open_dir_handle_abs(path) {
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(h.0, &mut info) } != 0 {
            let ino = ((info.nFileIndexHigh as u64) << 32) | (info.nFileIndexLow as u64);
            (info.dwVolumeSerialNumber as u64, ino)
        } else {
            (0, 0)
        }
    } else {
        (0, 0)
    };

    Ok(RootMeta {
        kind,
        self_alloc: if kind == KIND_FILE { size } else { 0 },
        self_size: if kind == KIND_FILE { size } else { 0 },
        mtime_sec,
        inode,
        dev,
    })
}

// ============================================================================
// Engine 1: Direct NTFS `$MFT` Raw Volume Reader (Admin fast path — WizTree speed!)
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy)]
struct NtfsVolumeDataBuffer {
    volume_serial_number: i64,
    number_sectors: i64,
    total_clusters: i64,
    free_clusters: i64,
    total_reserved: i64,
    bytes_per_sector: u32,
    bytes_per_cluster: u32,
    bytes_per_file_record_segment: u32,
    clusters_per_file_record_segment: u32,
    mft_valid_data_length: i64,
    mft_start_lcn: i64,
    mft2_start_lcn: i64,
    mft_zone_start: i64,
    mft_zone_end: i64,
}

/// Detect if `path` is a Windows drive root like `C:\` and return the uppercase drive letter.
pub fn drive_letter_if_volume_root(path: &Path) -> Option<char> {
    let s = path.to_str()?;
    let bytes = s.as_bytes();
    if bytes.len() == 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\' {
        Some((bytes[0] as char).to_ascii_uppercase())
    } else if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        Some((bytes[0] as char).to_ascii_uppercase())
    } else {
        None
    }
}

fn is_ntfs_volume(drive: char) -> bool {
    let root_w: Vec<u16> = format!("{drive}:\\\0").encode_utf16().collect();
    let mut fs_name = [0u16; 32];
    let ok = unsafe {
        GetVolumeInformationW(
            root_w.as_ptr(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            fs_name.as_mut_ptr(),
            fs_name.len() as u32,
        )
    };
    if ok == 0 {
        return false;
    }
    let len = fs_name.iter().position(|&c| c == 0).unwrap_or(fs_name.len());
    String::from_utf16_lossy(&fs_name[..len]).eq_ignore_ascii_case("NTFS")
}

#[inline]
fn read_u16_le(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

#[inline]
fn read_u32_le(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[inline]
fn read_u64_le(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}

/// Apply NTFS Update Sequence Array (USA) fixup in place on a single FILE record.
#[inline]
fn apply_usa_fixup(rec: &mut [u8], sector_size: usize) -> bool {
    if rec.len() < 48 || &rec[0..4] != b"FILE" {
        return false;
    }
    let usa_off = read_u16_le(rec, 4) as usize;
    let usa_cnt = read_u16_le(rec, 6) as usize;
    if usa_cnt < 2 || usa_off + usa_cnt * 2 > rec.len() {
        return false;
    }
    let usn0 = rec[usa_off];
    let usn1 = rec[usa_off + 1];
    let sectors = usa_cnt - 1;
    if sectors * sector_size > rec.len() {
        return false;
    }
    for s in 0..sectors {
        let end_off = (s + 1) * sector_size - 2;
        if rec[end_off] != usn0 || rec[end_off + 1] != usn1 {
            return false;
        }
        let fix_off = usa_off + (s + 1) * 2;
        rec[end_off] = rec[fix_off];
        rec[end_off + 1] = rec[fix_off + 1];
    }
    true
}

/// Decode NTFS non-resident data runs into `(disk_byte_offset, byte_len)` extents.
fn parse_data_runs(run_bytes: &[u8], cluster_size: u64) -> Option<Vec<(u64, u64)>> {
    let mut extents = Vec::new();
    let mut i = 0usize;
    let mut cur_lcn: i64 = 0;

    while i < run_bytes.len() {
        let hdr = run_bytes[i];
        if hdr == 0 {
            break;
        }
        i += 1;
        let len_sz = (hdr & 0x0F) as usize;
        let off_sz = ((hdr >> 4) & 0x0F) as usize;
        if len_sz == 0 || len_sz > 8 || off_sz > 8 || i + len_sz + off_sz > run_bytes.len() {
            return None;
        }
        let mut run_len: u64 = 0;
        for b in 0..len_sz {
            run_len |= (run_bytes[i + b] as u64) << (b * 8);
        }
        i += len_sz;

        let mut delta: i64 = 0;
        if off_sz > 0 {
            for b in 0..off_sz {
                delta |= (run_bytes[i + b] as i64) << (b * 8);
            }
            // Sign-extend negative relative LCN offset
            if off_sz < 8 && (run_bytes[i + off_sz - 1] & 0x80) != 0 {
                delta |= !0i64 << (off_sz * 8);
            }
            i += off_sz;
            cur_lcn = cur_lcn.checked_add(delta)?;
            if cur_lcn < 0 {
                return None;
            }
            extents.push((cur_lcn as u64 * cluster_size, run_len * cluster_size));
        } else {
            // Sparse run inside $MFT — skip
            return None;
        }
    }
    Some(extents)
}

fn read_exact_at(handle: HANDLE, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    let mut new_pos: i64 = 0;
    let ok = unsafe { SetFilePointerEx(handle, offset as i64, &mut new_pos, FILE_BEGIN) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut total = 0usize;
    while total < buf.len() {
        let mut read_now: u32 = 0;
        let chunk = (buf.len() - total).min(16 * 1024 * 1024) as u32;
        let ok = unsafe {
            ReadFile(
                handle,
                buf.as_mut_ptr().add(total),
                chunk,
                &mut read_now,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::from_raw_os_error(unsafe { GetLastError() as i32 }));
        }
        if read_now == 0 {
            break;
        }
        total += read_now as usize;
    }
    Ok(total)
}

struct MftParsedEntry {
    rec_no: u32,
    base_rec: u32, // 0 if base record, else parent base record #
    is_dir: bool,
    is_reparse: bool,
    mtime_sec: i64,
    alloc: u64,
    size: u64,
    /// `(parent_rec_no, name_utf8)` — multiple entries = NTFS hardlinks
    links: Vec<(u32, Vec<u8>)>,
}

fn parse_mft_record(rec_no: u32, rec: &mut [u8], sector_size: usize) -> Option<MftParsedEntry> {
    if !apply_usa_fixup(rec, sector_size) {
        return None;
    }
    let flags = read_u16_le(rec, 22);
    if (flags & 0x0001) == 0 {
        return None; // Not in use
    }
    let is_dir = (flags & 0x0002) != 0;
    let base_ref = read_u64_le(rec, 32) & 0x0000_FFFF_FFFF_FFFF;
    let base_rec = if base_ref == 0 {
        0
    } else if base_ref <= u32::MAX as u64 {
        base_ref as u32
    } else {
        return None;
    };

    let mut off = read_u16_le(rec, 20) as usize;
    let mut mtime_sec: i64 = 0;
    let mut alloc: u64 = 0;
    let mut size: u64 = 0;
    let mut is_reparse = false;
    let mut links: Vec<(u32, Vec<u8>)> = Vec::new();
    let mut dos_fallback: Option<(u32, Vec<u8>)> = None;

    while off + 16 <= rec.len() {
        let attr_type = read_u32_le(rec, off);
        if attr_type == 0xFFFF_FFFF {
            break;
        }
        let attr_len = read_u32_le(rec, off + 4) as usize;
        if attr_len < 16 || off + attr_len > rec.len() {
            break;
        }
        let non_resident = rec[off + 8];
        let name_len = rec[off + 9];

        match attr_type {
            0x10 if non_resident == 0 => {
                // $STANDARD_INFORMATION
                let val_off = read_u16_le(rec, off + 20) as usize;
                let val_len = read_u32_le(rec, off + 16) as usize;
                if val_len >= 16 && off + val_off + 16 <= off + attr_len {
                    let ft = read_u64_le(rec, off + val_off + 8) as i64;
                    mtime_sec = filetime_to_unix_secs(ft);
                }
            }
            0x30 if non_resident == 0 => {
                // $FILE_NAME
                let val_off = read_u16_le(rec, off + 20) as usize;
                let val_len = read_u32_le(rec, off + 16) as usize;
                if val_len >= 66 && off + val_off + 66 <= off + attr_len {
                    let body = &rec[off + val_off..off + val_off + val_len];
                    let parent_ref = read_u64_le(body, 0) & 0x0000_FFFF_FFFF_FFFF;
                    let fn_len = body[64] as usize;
                    let namespace = body[65];
                    if parent_ref <= u32::MAX as u64 && 66 + fn_len * 2 <= body.len() {
                        let mut u16s = Vec::with_capacity(fn_len);
                        for k in 0..fn_len {
                            u16s.push(read_u16_le(body, 66 + k * 2));
                        }
                        let name_str = String::from_utf16_lossy(&u16s);
                        if namespace == 2 {
                            // DOS 8.3 short name — only keep if no Win32/POSIX name exists
                            if dos_fallback.is_none() {
                                dos_fallback = Some((parent_ref as u32, name_str.into_bytes()));
                            }
                        } else {
                            // POSIX (0), Win32 (1), or Win32&DOS (3)
                            links.push((parent_ref as u32, name_str.into_bytes()));
                        }
                    }
                }
            }
            0x80 => {
                // $DATA (count unnamed + ADS streams)
                if non_resident == 0 {
                    let val_len = read_u32_le(rec, off + 16) as u64;
                    size = size.saturating_add(val_len);
                    // Resident data lives inside the 1024-byte MFT record (0 extra cluster alloc)
                } else if attr_len >= 64 {
                    let lowest_vcn = read_u64_le(rec, off + 16);
                    if lowest_vcn == 0 {
                        let comp_unit = read_u16_le(rec, off + 34);
                        let attr_flags = read_u16_le(rec, off + 12);
                        let is_compressed_or_sparse = comp_unit > 0 || (attr_flags & 0x8001) != 0;
                        let a = if is_compressed_or_sparse && attr_len >= 72 {
                            read_u64_le(rec, off + 64)
                        } else {
                            read_u64_le(rec, off + 40)
                        };
                        let s = read_u64_le(rec, off + 48);
                        alloc = alloc.saturating_add(a);
                        size = size.saturating_add(s);
                    }
                }
                let _ = name_len;
            }
            0xC0 => {
                // $REPARSE_POINT (symlink / junction / mount point)
                is_reparse = true;
            }
            _ => {}
        }

        off += attr_len;
    }

    if links.is_empty() {
        if let Some(fb) = dos_fallback {
            links.push(fb);
        }
    }

    Some(MftParsedEntry {
        rec_no,
        base_rec,
        is_dir,
        is_reparse,
        mtime_sec,
        alloc,
        size,
        links,
    })
}

/// Attempt WizTree-class direct raw NTFS `$MFT` sequential volume scan.
/// Returns `Ok(Some(ScanResult))` when running with volume read privileges on an NTFS volume root,
/// or `Ok(None)` to transparently fall back to the parallel `NtQueryDirectoryFile` engine.
pub fn try_scan_ntfs_mft(root: &Path, options: &ScanOptions) -> io::Result<Option<ScanResult>> {
    let canonical_root = canonicalize_clean(root);
    let Some(drive) = drive_letter_if_volume_root(&canonical_root) else {
        return Ok(None);
    };
    if !is_ntfs_volume(drive) {
        return Ok(None);
    }

    let start = Instant::now();
    let vol_path: Vec<u16> = format!("\\\\.\\{drive}:\0").encode_utf16().collect();
    let handle = unsafe {
        CreateFileW(
            vol_path.as_ptr(),
            FILE_READ_DATA | FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_SEQUENTIAL_SCAN,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        // Not Administrator / no raw volume permission -> silently fall back to NtQueryDirectoryFile!
        return Ok(None);
    }
    let _vol_guard = DirHandle(handle);

    let mut vol_data: NtfsVolumeDataBuffer = unsafe { std::mem::zeroed() };
    let mut returned: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_GET_NTFS_VOLUME_DATA,
            ptr::null(),
            0,
            &mut vol_data as *mut _ as *mut c_void,
            std::mem::size_of::<NtfsVolumeDataBuffer>() as u32,
            &mut returned,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Ok(None);
    }

    let sector_size = (vol_data.bytes_per_sector as usize).max(512);
    let cluster_size = vol_data.bytes_per_cluster as u64;
    let rec_size = vol_data.bytes_per_file_record_segment as usize;
    let mft_valid_len = vol_data.mft_valid_data_length.max(0) as u64;
    if rec_size < 512 || cluster_size == 0 || mft_valid_len < rec_size as u64 {
        return Ok(None);
    }

    // Read MFT Record 0 directly from `mft_start_lcn * cluster_size` to locate all $MFT extents.
    let mft0_off = (vol_data.mft_start_lcn as u64) * cluster_size;
    let read_sz = rec_size.max(sector_size).next_multiple_of(sector_size);
    let mut mft0_buf = vec![0u8; read_sz];
    if read_exact_at(handle, mft0_off, &mut mft0_buf)? < rec_size {
        return Ok(None);
    }
    if !apply_usa_fixup(&mut mft0_buf[..rec_size], sector_size) {
        return Ok(None);
    }

    // Extract $DATA (0x80) runlist from Record 0 (bail to Engine 2 if Record 0 uses $ATTRIBUTE_LIST)
    let mut off = read_u16_le(&mft0_buf, 20) as usize;
    let mut mft_extents: Option<Vec<(u64, u64)>> = None;
    while off + 16 <= rec_size {
        let attr_type = read_u32_le(&mft0_buf, off);
        if attr_type == 0xFFFF_FFFF {
            break;
        }
        let attr_len = read_u32_le(&mft0_buf, off + 4) as usize;
        if attr_len < 16 || off + attr_len > rec_size {
            break;
        }
        if attr_type == 0x20 {
            // Extremely fragmented $MFT with $ATTRIBUTE_LIST -> safely use Engine 2
            return Ok(None);
        }
        if attr_type == 0x80 && mft0_buf[off + 8] != 0 && mft0_buf[off + 9] == 0 {
            let runs_off = read_u16_le(&mft0_buf, off + 32) as usize;
            if runs_off < attr_len {
                mft_extents = parse_data_runs(&mft0_buf[off + runs_off..off + attr_len], cluster_size);
                break;
            }
        }
        off += attr_len;
    }

    let Some(extents) = mft_extents else {
        return Ok(None);
    };
    if extents.is_empty() {
        return Ok(None);
    }

    // Stream all $MFT extents sequentially in 4 MiB chunks and parse records in parallel!
    let total_records = (mft_valid_len / rec_size as u64) as usize;
    let num_threads = options.threads.clamp(1, 16);
    const CHUNK_BYTES: usize = 4 * 1024 * 1024;
    let chunk_aligned = (CHUNK_BYTES / rec_size) * rec_size;

    let mut base_entries: Vec<Option<MftParsedEntry>> = Vec::with_capacity(total_records);
    base_entries.resize_with(total_records, || None);
    let mut ext_entries: Vec<MftParsedEntry> = Vec::new();

    let mut buf = vec![0u8; chunk_aligned];
    let mut rec_cursor: usize = 0;
    let mut bytes_remaining = mft_valid_len;

    for (ext_off, ext_len) in extents {
        let mut ext_rem = ext_len.min(bytes_remaining);
        let mut cur_off = ext_off;
        while ext_rem >= rec_size as u64 && rec_cursor < total_records {
            let to_read = (ext_rem as usize).min(chunk_aligned);
            let aligned_read = (to_read / sector_size) * sector_size;
            if aligned_read < rec_size {
                break;
            }
            let got = read_exact_at(handle, cur_off, &mut buf[..aligned_read])?;
            let n_recs = (got / rec_size).min(total_records - rec_cursor);
            if n_recs == 0 {
                break;
            }

            // Parse this 4 MiB chunk in parallel across CPU cores!
            let parse_threads = num_threads.min((n_recs / 512).max(1));
            let recs_per_t = (n_recs + parse_threads - 1) / parse_threads;
            let base_rec_start = rec_cursor;
            let background = options.background;

            let parsed_parts: Vec<Vec<MftParsedEntry>> = std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(parse_threads);
                let slice_all = &mut buf[..n_recs * rec_size];
                for (t_idx, chunk_mut) in slice_all.chunks_mut(recs_per_t * rec_size).enumerate() {
                    let first_r = base_rec_start + t_idx * recs_per_t;
                    handles.push(scope.spawn(move || {
                        set_worker_qos(background);
                        let cnt = chunk_mut.len() / rec_size;
                        let mut local = Vec::with_capacity(cnt / 2);
                        for k in 0..cnt {
                            let rno = (first_r + k) as u32;
                            let rslice = &mut chunk_mut[k * rec_size..(k + 1) * rec_size];
                            if let Some(ent) = parse_mft_record(rno, rslice, sector_size) {
                                local.push(ent);
                            }
                        }
                        local
                    }));
                }
                handles
                    .into_iter()
                    .map(|h| h.join().expect("mft parser thread panicked"))
                    .collect()
            });

            let mut chunk_files = 0u64;
            let mut chunk_dirs = 0u64;
            let mut chunk_bytes = 0u64;
            for part in parsed_parts {
                for ent in part {
                    if ent.base_rec != 0 {
                        ext_entries.push(ent);
                    } else {
                        if ent.is_dir {
                            chunk_dirs += 1;
                        } else {
                            chunk_files += 1;
                            chunk_bytes = chunk_bytes.saturating_add(ent.alloc);
                        }
                        let idx = ent.rec_no as usize;
                        if idx < base_entries.len() {
                            base_entries[idx] = Some(ent);
                        }
                    }
                }
            }
            if let Some(ref prog) = options.progress {
                prog.files.fetch_add(chunk_files, Ordering::Relaxed);
                prog.dirs.fetch_add(chunk_dirs, Ordering::Relaxed);
                prog.bytes.fetch_add(chunk_bytes, Ordering::Relaxed);
            }

            rec_cursor += n_recs;
            let consumed = (n_recs * rec_size) as u64;
            cur_off += consumed;
            ext_rem -= consumed;
            bytes_remaining = bytes_remaining.saturating_sub(consumed);
        }
        if bytes_remaining < rec_size as u64 {
            break;
        }
    }
    drop(buf);

    // Merge NTFS extension records into their base records (extra streams / hardlinks)
    for ext in ext_entries {
        let idx = ext.base_rec as usize;
        if idx < base_entries.len() {
            if let Some(ref mut base) = base_entries[idx] {
                base.alloc = base.alloc.saturating_add(ext.alloc);
                base.size = base.size.saturating_add(ext.size);
                if ext.is_reparse {
                    base.is_reparse = true;
                }
                base.links.extend(ext.links);
            }
        }
    }

    // Build parent -> children adjacency list starting from NTFS root record #5
    const NTFS_ROOT_REC: u32 = 5;
    if base_entries.get(NTFS_ROOT_REC as usize).and_then(|e| e.as_ref()).is_none() {
        return Ok(None);
    }

    let mut children: Vec<Vec<(u32, usize)>> = vec![Vec::new(); base_entries.len()];
    let mut has_multilink = false;
    for (rec_idx, slot) in base_entries.iter().enumerate() {
        let Some(ent) = slot.as_ref() else { continue };
        // Skip NTFS internal metafiles ($MFT, $LogFile, $Bitmap, $Extend, etc.)
        if rec_idx < 24 && rec_idx != NTFS_ROOT_REC as usize {
            continue;
        }
        if ent.links.len() > 1 {
            has_multilink = true;
        }
        for (link_idx, &(parent_rec, _)) in ent.links.iter().enumerate() {
            if rec_idx == NTFS_ROOT_REC as usize && parent_rec == NTFS_ROOT_REC {
                continue;
            }
            let pidx = parent_rec as usize;
            if pidx < children.len() {
                children[pidx].push((rec_idx as u32, link_idx));
            }
        }
    }

    let root_dev = vol_data.volume_serial_number as u64;
    let root_mtime = base_entries[NTFS_ROOT_REC as usize]
        .as_ref()
        .map(|e| e.mtime_sec)
        .unwrap_or(0);
    let root_name = format!("{drive}:\\");

    // Emit reachable tree via iterative BFS from record #5 into a single dense WorkerSlab
    let mut slab = WorkerSlab::with_capacity(base_entries.len().min(65_536), 1024 * 1024);
    slab.push_node(
        root_name.as_bytes(),
        RawNode {
            parent_ref: ROOT_REF,
            name_offset: 0,
            name_len: 0,
            flags: KIND_DIR,
            self_alloc: 0,
            self_size: 0,
            mtime_sec: root_mtime,
            inode: NTFS_ROOT_REC as u64,
            dev: root_dev,
        },
    );

    let mut queue: Vec<(u32, usize)> = Vec::with_capacity(base_entries.len() / 8 + 16);
    queue.push((NTFS_ROOT_REC, 0));
    let mut q_head = 0usize;

    while q_head < queue.len() {
        let (dir_rec, parent_slab_idx) = queue[q_head];
        q_head += 1;
        let parent_ref = pack_ref(0, parent_slab_idx);

        for &(child_rec, link_idx) in &children[dir_rec as usize] {
            let Some(ent) = base_entries[child_rec as usize].as_ref() else {
                continue;
            };
            let name = &ent.links[link_idx].1;
            if name.is_empty() || name == b"." || name == b".." {
                continue;
            }
            // Skip $Recycle.Bin? No, users love seeing Recycle Bin space! Only skip private dirs if requested.
            if ent.is_dir && !ent.is_reparse && options.skip_private && is_private_dir_name(name) {
                continue;
            }
            if let Some(ref rules) = options.ignore_rules {
                if rules.is_ignored(name, name, ent.is_dir && !ent.is_reparse) {
                    continue;
                }
            }

            let kind = if ent.is_reparse {
                KIND_SYMLINK
            } else if ent.is_dir {
                KIND_DIR
            } else {
                KIND_FILE
            };
            let mut flags = kind;
            let (self_alloc, self_size) = if kind == KIND_FILE {
                if ent.links.len() > 1 {
                    flags |= FLAG_MULTI_LINK;
                    if link_idx > 0 {
                        flags |= FLAG_HARDLINK_DEDUP;
                        (0, 0)
                    } else {
                        (ent.alloc, ent.size)
                    }
                } else {
                    (ent.alloc, ent.size)
                }
            } else {
                (0, 0)
            };

            let local_idx = slab.push_node(
                name,
                RawNode {
                    parent_ref,
                    name_offset: 0,
                    name_len: 0,
                    flags,
                    self_alloc,
                    self_size,
                    mtime_sec: ent.mtime_sec,
                    inode: child_rec as u64,
                    dev: root_dev,
                },
            );

            if kind == KIND_DIR && !children[child_rec as usize].is_empty() {
                queue.push((child_rec, local_idx));
            }
        }
    }

    let total_nodes = slab.nodes.len();
    Ok(Some(ScanResult {
        root_path: canonical_root,
        root_meta: RootMeta {
            kind: KIND_DIR,
            self_alloc: 0,
            self_size: 0,
            mtime_sec: root_mtime,
            inode: NTFS_ROOT_REC as u64,
            dev: root_dev,
        },
        slabs: vec![slab],
        total_nodes,
        read_errors: 0,
        duration_ms: start.elapsed().as_millis() as u64,
        one_file_system: true,
        has_multilink,
        has_cow_bit: false,
    }))
}
