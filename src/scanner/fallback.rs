use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use crate::format::{KIND_DIR, KIND_FILE, KIND_OTHER, KIND_SYMLINK};
use crate::scanner::DirEntryMeta;

pub fn read_dir_posix(path: &Path) -> io::Result<Vec<DirEntryMeta>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(path)? {
        let Ok(entry) = entry else { continue };
        let Ok(meta) = entry.metadata() else { continue };
        let ft = meta.file_type();
        let kind = if ft.is_file() {
            KIND_FILE
        } else if ft.is_dir() {
            KIND_DIR
        } else if ft.is_symlink() {
            KIND_SYMLINK
        } else {
            KIND_OTHER
        };
        let alloc = meta.blocks().saturating_mul(512);
        let size = meta.len();
        out.push(DirEntryMeta {
            name: entry.file_name().as_bytes().to_vec(),
            kind,
            self_alloc: if kind == KIND_FILE { alloc } else { 0 },
            self_size: if kind == KIND_FILE { size } else { 0 },
            mtime_sec: meta.mtime(),
            inode: meta.ino(),
            dev: meta.dev(),
            nlink: meta.nlink() as u32,
        });
    }
    Ok(out)
}
