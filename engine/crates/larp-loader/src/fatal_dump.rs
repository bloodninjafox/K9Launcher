//! A local normal minidump of an unhandled title exception.

use std::fs::{self, File};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::null;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Storage::FileSystem::MoveFileW;
use windows_sys::Win32::System::Diagnostics::Debug::{
    EXCEPTION_POINTERS, MINIDUMP_EXCEPTION_INFORMATION, MiniDumpNormal, MiniDumpWriteDump,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId};

/// DbgHelp is single-threaded. A second fault must never wait for the first.
static WRITING: AtomicBool = AtomicBool::new(false);

/// Writes the dispatcher's original exception context on the faulting thread.
///
/// # Safety
/// `info` and both records it points to must come from the calling thread and
/// stay readable until this call returns.
pub(crate) unsafe fn write(directory: &Path, info: *const EXCEPTION_POINTERS) -> io::Result<PathBuf> {
    if WRITING.swap(true, Ordering::Acquire) {
        return Err(io::ErrorKind::WouldBlock.into());
    }
    let pid = std::process::id();
    // SAFETY: these identify the calling process and thread.
    let (process, tid) = unsafe { (GetCurrentProcess(), GetCurrentThreadId()) };
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let path = directory.join(format!("k9-fatal-{pid}-{tid}-{stamp}.dmp"));
    let exception = MINIDUMP_EXCEPTION_INFORMATION {
        ThreadId: tid,
        ExceptionPointers: info.cast_mut(),
        ClientPointers: 0,
    };
    let result = publish(&path, |file| {
        // SAFETY: the process and file handles are live, and the caller keeps
        // the in-process exception records readable for this synchronous call.
        let ok = unsafe {
            MiniDumpWriteDump(process, pid, file.as_raw_handle(), MiniDumpNormal, &exception, null(), null())
        };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    });
    WRITING.store(false, Ordering::Release);
    result.map(|()| path)
}

fn publish(path: &Path, write_contents: impl FnOnce(&File) -> io::Result<()>) -> io::Result<()> {
    let pending = path.with_extension("dmp.partial");
    let file = File::create_new(&pending)?;
    let result = write_contents(&file).and_then(|()| file.sync_all());
    drop(file);
    let result = result.and_then(|()| {
        // MoveFileW publishes the completed file on the same volume and refuses
        // to replace an existing dump if a name ever repeats.
        let wide = |p: &Path| p.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<_>>();
        let source = wide(&pending);
        let target = wide(path);
        // SAFETY: both buffers are NUL-terminated and live for the call.
        if unsafe { MoveFileW(source.as_ptr(), target.as_ptr()) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    });
    if result.is_err() {
        let _ = fs::remove_file(&pending);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crash::Aligned16;
    use std::io::Write;
    use windows_sys::Win32::Foundation::EXCEPTION_ACCESS_VIOLATION;
    use windows_sys::Win32::System::Diagnostics::Debug::{
        EXCEPTION_RECORD, ExceptionStream, MiniDumpWithFullMemory, MiscInfoStream, RtlCaptureContext,
    };

    #[test]
    fn normal_dump_contains_current_process_faulting_thread_and_record() {
        let mut context = Aligned16(Default::default());
        // SAFETY: context has the 16-byte alignment required by RtlCaptureContext.
        unsafe { RtlCaptureContext(&mut context.0) };
        // This is metadata supplied to the writer. No exception is raised.
        let mut record = EXCEPTION_RECORD {
            ExceptionCode: EXCEPTION_ACCESS_VIOLATION,
            ExceptionAddress: context.0.Rip as *mut _,
            ..Default::default()
        };
        let pointers = EXCEPTION_POINTERS { ExceptionRecord: &mut record, ContextRecord: &mut context.0 };
        // SAFETY: both records describe the current thread and outlive the call.
        let path = unsafe { write(&std::env::temp_dir(), &pointers) }.unwrap();
        let bytes = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        assert!(!path.with_extension("dmp.partial").exists());
        assert_eq!(&bytes[..4], b"MDMP");
        let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let u64_at = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
        assert_eq!(u64_at(24) & MiniDumpWithFullMemory as u64, 0);
        let stream = |kind: i32| {
            let directory = u32_at(12) as usize;
            let entry = (0..u32_at(8) as usize)
                .map(|i| directory + 12 * i)
                .find(|&at| u32_at(at) == kind as u32)
                .unwrap();
            u32_at(entry + 8) as usize
        };
        let exception = stream(ExceptionStream);
        // SAFETY: retrieves the calling thread's ID.
        assert_eq!(u32_at(exception), unsafe { GetCurrentThreadId() });
        assert_eq!(u32_at(exception + 8), EXCEPTION_ACCESS_VIOLATION as u32);
        assert_eq!(u64_at(exception + 24), context.0.Rip);
        let misc = stream(MiscInfoStream);
        assert_ne!(u32_at(misc + 4) & 1, 0); // MINIDUMP_MISC1_PROCESS_ID
        assert_eq!(u32_at(misc + 8), std::process::id());
    }

    #[test]
    fn failed_write_exposes_no_final_or_partial_dump() {
        let path = std::env::temp_dir().join(format!("k9-failed-write-test-{}.dmp", std::process::id()));
        let result = publish(&path, |mut file| {
            file.write_all(b"partial")?;
            Err(io::Error::other("simulated writer failure"))
        });
        assert!(result.is_err());
        assert!(!path.exists());
        assert!(!path.with_extension("dmp.partial").exists());
    }
}
