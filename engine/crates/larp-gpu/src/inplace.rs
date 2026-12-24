//! Direct copy sources for the frame heaps' final write-backs (EB6).
//! Only XMem sections committed whole can be opened as D3D12 heaps.

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{GUID, Interface};

struct Section {
    size: u64,
    heap: OnceLock<Option<ID3D12Heap>>,
    windows: BTreeMap<u64, Option<ID3D12Resource>>,
}

static SECTIONS: Mutex<BTreeMap<usize, Section>> = Mutex::new(BTreeMap::new());

pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("LARP_INPLACE").map_or(true, |v| matches!(v.trim(), "1" | "on")))
}

/// # Safety
/// A fully committed file mapping. Call `section_gone` before closing the handle.
pub unsafe fn section_made(handle: usize, size: u64) {
    if enabled() {
        let section = Section { size, heap: OnceLock::new(), windows: BTreeMap::new() };
        SECTIONS.lock().unwrap_or_else(|e| e.into_inner()).insert(handle, section);
    }
}

/// Discard cached windows before the OS can reuse this handle.
pub fn section_gone(handle: usize) {
    if enabled() {
        let old = SECTIONS.lock().unwrap_or_else(|e| e.into_inner()).remove(&handle);
        drop(old);
    }
}

const WINDOW: u64 = 256 << 20;

// Never split a single write-back between direct and staged sources.
fn window(offset: u64, len: u64, size: u64) -> Option<(u64, u64)> {
    let base = offset / WINDOW * WINDOW;
    let width = size.checked_sub(base)?.min(WINDOW);
    (len >= 4096 && (offset - base).checked_add(len)? <= width).then_some((base, width))
}

pub(crate) fn source(at: usize, len: usize) -> Option<(ID3D12Resource, u64)> {
    let (key, offset) = crate::titleviews::unique_source(at, len)?;
    let device = &crate::host::host()?.device;
    let mut sections = SECTIONS.try_lock().ok()?;
    let section = sections.get_mut(&key)?;
    let (base, width) = window(offset, len as u64, section.size)?;
    let heap = section.heap.get_or_init(|| {
        let device = device.cast::<ID3D12Device3>().ok()?;
        // SAFETY: section_gone takes this lock before XMem closes the mapping.
        unsafe { device.OpenExistingHeapFromFileMapping(HANDLE(key as *mut _)).ok() }
    }).as_ref()?;
    let resource = section.windows.entry(base).or_insert_with(|| {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: width, Height: 1, DepthOrArraySize: 1, MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags: D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: one non-overlapping window per aligned offset in this committed section.
        unsafe { device.CreatePlacedResource(heap, base, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buffer).ok()? };
        let buffer = buffer?;
        // The placed buffer can outlive the cache. Make its fence-held reference
        // own a heap reference too, even if XMem releases the section early.
        const OWNER: GUID = GUID::from_u128(0x509a9d81_e895_4586_8ce6_36cf8245f77e);
        // SAFETY: both D3D12 objects are live, SetPrivateDataInterface takes its own reference.
        unsafe { buffer.SetPrivateDataInterface(&OWNER, heap).ok()? };
        Some(buffer)
    }).as_ref()?;
    Some((resource.clone(), offset - base))
}

#[test]
fn direct_window_never_clips_or_rounds_a_copy() {
    let size = WINDOW + 65536;
    assert_eq!(window(0, 4095, size), None);
    assert_eq!(window(WINDOW - 4096, 4096, size), Some((0, WINDOW)));
    assert_eq!(window(WINDOW - 4095, 4096, size), None);
    assert_eq!(window(WINDOW + 1, 65535, size), Some((WINDOW, 65536)));
    assert_eq!(window(WINDOW + 1, 65536, size), None);
    assert_eq!(window(1, u64::MAX, size), None);
}

#[test]
#[ignore = "requires a D3D12 adapter with file-mapping heap support"]
fn direct_upload_survives_view_and_section_release() {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, PAGE_READWRITE, SEC_COMMIT, UnmapViewOfFile,
    };
    const SIZE: usize = 128 << 10;
    const OFFSET: usize = (64 << 10) - 3;
    const N: usize = 4099;
    let expected: Vec<_> = (0..N).map(|i| (i * 31 + i / 256) as u8).collect();
    let host = crate::host::host().expect("D3D12 adapter");
    let device = &host.device;
    // SAFETY: a private, committed mapping, written only before opening the
    // GPU view. No CPU pointer survives unmapping the two 64 KiB blocks.
    let direct = unsafe {
        let handle = CreateFileMappingW(
            INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE | SEC_COMMIT, 0, SIZE as u32, std::ptr::null(),
        );
        assert!(!handle.is_null());
        let view = MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, SIZE);
        if view.Value.is_null() {
            CloseHandle(handle);
            panic!("MapViewOfFile");
        }
        let base = view.Value as usize;
        std::ptr::copy_nonoverlapping(expected.as_ptr(), view.Value.cast::<u8>().add(OFFSET), N);
        section_made(handle as usize, SIZE as u64);
        crate::titleviews::title_memory_view(base, SIZE, handle as usize, 0);
        let direct = {
            let _guard = crate::watch::title_memory_reading_now(base + OFFSET, N).unwrap();
            source(base + OFFSET, N)
        };
        crate::titleviews::views_gone(base, SIZE);
        let unmapped = UnmapViewOfFile(view);
        section_gone(handle as usize);
        let closed = CloseHandle(handle);
        assert!(unmapped != 0 && closed != 0);
        assert!(crate::titleviews::unique_source(base + OFFSET, N).is_none());
        direct
    };
    let (buffer, offset) = direct.expect("direct source from the committed section");
    assert_eq!(offset, OFFSET as u64);
    let read = host.read_back_buffer(crate::hostmem::Pool::ReadBack, N as u64).unwrap();
    // SAFETY: the buffer is the only remaining owner of the imported heap.
    // Its reference and the readback stay live through the copy fence.
    unsafe {
        let kind = D3D12_COMMAND_LIST_TYPE_COPY;
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: kind, ..Default::default() }).unwrap();
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(kind).unwrap();
        let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, kind, &allocator, None).unwrap();
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        list.CopyBufferRegion(&read, 0, &buffer, offset, N as u64);
        list.Close().unwrap();
        queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
        queue.Signal(&fence, 1).unwrap();
        fence.SetEventOnCompletion(1, HANDLE::default()).unwrap();
        assert_eq!(fence.GetCompletedValue(), 1);
        let mut ptr = std::ptr::null_mut();
        read.Map(0, None, Some(&mut ptr)).unwrap();
        let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), N).to_vec();
        read.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        assert_eq!(bytes, expected);
    }
}
