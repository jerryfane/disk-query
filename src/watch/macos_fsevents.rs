use std::ffi::{c_void, CStr};
use std::io;
use std::os::raw::c_char;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::updater::DirtyEvent;

type CFAllocatorRef = *const c_void;
type CFArrayRef = *const c_void;
type CFStringRef = *const c_void;
type FSEventStreamRef = *mut c_void;
type DispatchQueue = *mut c_void;
type FSEventStreamEventId = u64;
type FSEventStreamCreateFlags = u32;
type FSEventStreamEventFlags = u32;

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_FSEVENT_STREAM_EVENT_ID_SINCE_NOW: u64 = 0xFFFF_FFFF_FFFF_FFFF;

const K_FSEVENT_STREAM_CREATE_FLAG_NONE: u32 = 0x0000_0000;
const K_FSEVENT_STREAM_CREATE_FLAG_NO_DEFER: u32 = 0x0000_0002;
const K_FSEVENT_STREAM_CREATE_FLAG_WATCH_ROOT: u32 = 0x0000_0004;
const K_FSEVENT_STREAM_CREATE_FLAG_IGNORE_SELF: u32 = 0x0000_0008;

const K_FSEVENT_STREAM_EVENT_FLAG_MUST_SCAN_SUBDIRS: u32 = 0x0000_0001;
const K_FSEVENT_STREAM_EVENT_FLAG_USER_DROPPED: u32 = 0x0000_0002;
const K_FSEVENT_STREAM_EVENT_FLAG_KERNEL_DROPPED: u32 = 0x0000_0004;
const K_FSEVENT_STREAM_EVENT_FLAG_EVENT_IDS_WRAPPED: u32 = 0x0000_0008;
const K_FSEVENT_STREAM_EVENT_FLAG_HISTORY_DONE: u32 = 0x0000_0010;
const K_FSEVENT_STREAM_EVENT_FLAG_ROOT_CHANGED: u32 = 0x0000_0020;

#[repr(C)]
struct FSEventStreamContext {
    version: libc::c_long,
    info: *mut c_void,
    retain: *const c_void,
    release: *const c_void,
    copy_description: *const c_void,
}

type FSEventStreamCallback = extern "C" fn(
    stream_ref: FSEventStreamRef,
    client_callback_info: *mut c_void,
    num_events: libc::size_t,
    event_paths: *mut c_void,
    event_flags: *const FSEventStreamEventFlags,
    event_ids: *const FSEventStreamEventId,
);

#[link(name = "CoreServices", kind = "framework")]
extern "C" {
    fn FSEventsGetCurrentEventId() -> FSEventStreamEventId;
    fn FSEventStreamCreate(
        allocator: CFAllocatorRef,
        callback: FSEventStreamCallback,
        context: *mut FSEventStreamContext,
        paths_to_watch: CFArrayRef,
        since_when: FSEventStreamEventId,
        latency: f64,
        flags: FSEventStreamCreateFlags,
    ) -> FSEventStreamRef;
    fn FSEventStreamSetDispatchQueue(stream_ref: FSEventStreamRef, q: DispatchQueue);
    fn FSEventStreamStart(stream_ref: FSEventStreamRef) -> bool;
    fn FSEventStreamStop(stream_ref: FSEventStreamRef);
    fn FSEventStreamInvalidate(stream_ref: FSEventStreamRef);
    fn FSEventStreamRelease(stream_ref: FSEventStreamRef);
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFStringCreateWithBytes(
        alloc: CFAllocatorRef,
        bytes: *const u8,
        num_bytes: libc::c_long,
        encoding: u32,
        is_external_representation: u8,
    ) -> CFStringRef;
    fn CFArrayCreate(
        allocator: CFAllocatorRef,
        values: *const *const c_void,
        num_values: libc::c_long,
        callbacks: *const c_void,
    ) -> CFArrayRef;
    fn CFRelease(cf: *const c_void);
    static kCFTypeArrayCallBacks: c_void;
}

extern "C" {
    fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> DispatchQueue;
    fn dispatch_release(object: DispatchQueue);
}

pub fn current_event_id() -> u64 {
    unsafe { FSEventsGetCurrentEventId() }
}

struct LiveCallbackState {
    pending: Arc<Mutex<Vec<DirtyEvent>>>,
    latest_id: Arc<AtomicU64>,
    history_done: Option<Arc<(Mutex<bool>, Condvar)>>,
    saw_drop: AtomicBool,
}

extern "C" fn fsevents_callback(
    _stream_ref: FSEventStreamRef,
    client_info: *mut c_void,
    num_events: libc::size_t,
    event_paths: *mut c_void,
    event_flags: *const FSEventStreamEventFlags,
    event_ids: *const FSEventStreamEventId,
) {
    if client_info.is_null() {
        return;
    }
    let state = unsafe { &*(client_info as *const LiveCallbackState) };
    let paths_ptr = event_paths as *const *const c_char;

    let mut local_events = Vec::with_capacity(num_events);
    let mut max_id = 0u64;
    let mut done_now = false;

    for i in 0..num_events {
        let flags = unsafe { *event_flags.add(i) };
        let eid = unsafe { *event_ids.add(i) };
        if eid > max_id {
            max_id = eid;
        }
        if (flags & K_FSEVENT_STREAM_EVENT_FLAG_HISTORY_DONE) != 0 {
            done_now = true;
            continue;
        }
        let cstr_ptr = unsafe { *paths_ptr.add(i) };
        if cstr_ptr.is_null() {
            continue;
        }
        let cstr = unsafe { CStr::from_ptr(cstr_ptr) };
        let path = PathBuf::from(std::ffi::OsStr::from_bytes(cstr.to_bytes()));
        let rescan_subtree = (flags
            & (K_FSEVENT_STREAM_EVENT_FLAG_MUST_SCAN_SUBDIRS
                | K_FSEVENT_STREAM_EVENT_FLAG_USER_DROPPED
                | K_FSEVENT_STREAM_EVENT_FLAG_KERNEL_DROPPED
                | K_FSEVENT_STREAM_EVENT_FLAG_EVENT_IDS_WRAPPED
                | K_FSEVENT_STREAM_EVENT_FLAG_ROOT_CHANGED))
            != 0;
        if rescan_subtree {
            state.saw_drop.store(true, Ordering::Relaxed);
        }
        local_events.push(DirtyEvent {
            path,
            rescan_subtree,
        });
    }

    if !local_events.is_empty() {
        let mut guard = state.pending.lock().unwrap();
        guard.extend(local_events);
    }
    if max_id > 0 {
        state.latest_id.fetch_max(max_id, Ordering::AcqRel);
    }
    if done_now {
        if let Some(ref pair) = state.history_done {
            let (lock, cvar) = &**pair;
            let mut done = lock.lock().unwrap();
            *done = true;
            cvar.notify_all();
        }
    }
}

pub struct LiveStreamHandle {
    stream: FSEventStreamRef,
    queue: DispatchQueue,
    state_ptr: *mut LiveCallbackState,
}

impl Drop for LiveStreamHandle {
    fn drop(&mut self) {
        unsafe {
            FSEventStreamStop(self.stream);
            FSEventStreamInvalidate(self.stream);
            FSEventStreamRelease(self.stream);
            dispatch_release(self.queue);
            drop(Box::from_raw(self.state_ptr));
        }
    }
}

fn create_cf_path_array(root: &Path) -> io::Result<CFArrayRef> {
    let bytes = root.as_os_str().as_bytes();
    unsafe {
        let cf_str = CFStringCreateWithBytes(
            ptr::null(),
            bytes.as_ptr(),
            bytes.len() as libc::c_long,
            K_CF_STRING_ENCODING_UTF8,
            0,
        );
        if cf_str.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "failed to create CFString for watch root",
            ));
        }
        let values = [cf_str];
        let arr = CFArrayCreate(
            ptr::null(),
            values.as_ptr(),
            1,
            &kCFTypeArrayCallBacks as *const c_void,
        );
        CFRelease(cf_str);
        if arr.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "failed to create CFArray for watch root",
            ));
        }
        Ok(arr)
    }
}

/// Start a persistent live macOS FSEvents stream (coalesced per directory by the kernel).
pub fn start_live_stream(
    root: &Path,
    since_event_id: u64,
    pending: Arc<Mutex<Vec<DirtyEvent>>>,
    latest_id: Arc<AtomicU64>,
) -> io::Result<LiveStreamHandle> {
    let cf_paths = create_cf_path_array(root)?;
    let state = Box::new(LiveCallbackState {
        pending,
        latest_id,
        history_done: None,
        saw_drop: AtomicBool::new(false),
    });
    let state_ptr = Box::into_raw(state);

    let mut ctx = FSEventStreamContext {
        version: 0,
        info: state_ptr as *mut c_void,
        retain: ptr::null(),
        release: ptr::null(),
        copy_description: ptr::null(),
    };

    let since = if since_event_id == 0 {
        K_FSEVENT_STREAM_EVENT_ID_SINCE_NOW
    } else {
        since_event_id
    };

    let flags = K_FSEVENT_STREAM_CREATE_FLAG_NONE
        | K_FSEVENT_STREAM_CREATE_FLAG_WATCH_ROOT
        | K_FSEVENT_STREAM_CREATE_FLAG_IGNORE_SELF;

    let stream = unsafe {
        FSEventStreamCreate(
            ptr::null(),
            fsevents_callback,
            &mut ctx,
            cf_paths,
            since,
            2.0,
            flags,
        )
    };
    unsafe { CFRelease(cf_paths) };

    if stream.is_null() {
        unsafe { drop(Box::from_raw(state_ptr)) };
        return Err(io::Error::new(
            io::ErrorKind::Other,
            "FSEventStreamCreate returned null",
        ));
    }

    let label = b"io.revofusion.dq.fsevents\0";
    let queue = unsafe { dispatch_queue_create(label.as_ptr() as *const c_char, ptr::null()) };
    unsafe {
        FSEventStreamSetDispatchQueue(stream, queue);
        if !FSEventStreamStart(stream) {
            FSEventStreamInvalidate(stream);
            FSEventStreamRelease(stream);
            dispatch_release(queue);
            drop(Box::from_raw(state_ptr));
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "FSEventStreamStart failed",
            ));
        }
    }

    Ok(LiveStreamHandle {
        stream,
        queue,
        state_ptr,
    })
}

/// One-shot historical replay from the macOS kernel FSEvents journal since `since_event_id`.
/// Returns all dirty directories modified since that checkpoint + the new current event ID.
pub fn replay_since(root: &Path, since_event_id: u64) -> io::Result<(Vec<DirtyEvent>, u64)> {
    let now_id = current_event_id();
    if since_event_id >= now_id {
        return Ok((Vec::new(), now_id));
    }

    let cf_paths = create_cf_path_array(root)?;
    let pending = Arc::new(Mutex::new(Vec::new()));
    let latest_id = Arc::new(AtomicU64::new(since_event_id));
    let history_done = Arc::new((Mutex::new(false), Condvar::new()));

    let state = Box::new(LiveCallbackState {
        pending: Arc::clone(&pending),
        latest_id: Arc::clone(&latest_id),
        history_done: Some(Arc::clone(&history_done)),
        saw_drop: AtomicBool::new(false),
    });
    let state_ptr = Box::into_raw(state);

    let mut ctx = FSEventStreamContext {
        version: 0,
        info: state_ptr as *mut c_void,
        retain: ptr::null(),
        release: ptr::null(),
        copy_description: ptr::null(),
    };

    let flags = K_FSEVENT_STREAM_CREATE_FLAG_NO_DEFER
        | K_FSEVENT_STREAM_CREATE_FLAG_WATCH_ROOT
        | K_FSEVENT_STREAM_CREATE_FLAG_IGNORE_SELF;

    let stream = unsafe {
        FSEventStreamCreate(
            ptr::null(),
            fsevents_callback,
            &mut ctx,
            cf_paths,
            since_event_id,
            0.05,
            flags,
        )
    };
    unsafe { CFRelease(cf_paths) };

    if stream.is_null() {
        unsafe { drop(Box::from_raw(state_ptr)) };
        return Err(io::Error::new(
            io::ErrorKind::Other,
            "FSEventStreamCreate failed during replay",
        ));
    }

    let label = b"io.revofusion.dq.replay\0";
    let queue = unsafe { dispatch_queue_create(label.as_ptr() as *const c_char, ptr::null()) };
    unsafe {
        FSEventStreamSetDispatchQueue(stream, queue);
        if !FSEventStreamStart(stream) {
            FSEventStreamInvalidate(stream);
            FSEventStreamRelease(stream);
            dispatch_release(queue);
            drop(Box::from_raw(state_ptr));
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "FSEventStreamStart failed during replay",
            ));
        }
    }

    // Wait for kFSEventStreamEventFlagHistoryDone (typically <50ms)
    {
        let (lock, cvar) = &*history_done;
        let mut done = lock.lock().unwrap();
        let deadline = Duration::from_secs(10);
        while !*done {
            let (guard, timeout) = cvar.wait_timeout(done, deadline).unwrap();
            done = guard;
            if timeout.timed_out() {
                break;
            }
        }
    }

    unsafe {
        FSEventStreamStop(stream);
        FSEventStreamInvalidate(stream);
        FSEventStreamRelease(stream);
        dispatch_release(queue);
        drop(Box::from_raw(state_ptr));
    }

    let events = std::mem::take(&mut *pending.lock().unwrap());
    let final_id = latest_id.load(Ordering::Acquire).max(current_event_id());
    Ok((events, final_id))
}
