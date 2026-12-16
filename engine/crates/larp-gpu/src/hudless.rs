//! Pre-interface colour for Reflex 2 Frame Warp, adapted from cuddlyblanket/larp-frontier
//! commit 97bc033335206a698e74b3e8f0802a0168228841, hudless.rs (GPL-3.0-or-later).
//! The title either blends a full-screen triangle or writes its picture by compute.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::HostPipeline;
use crate::resource::HostTexture;

const INTERFACE_COMPOSITE: [&str; 2] = ["0602c2384acbb3b2", "a78d088fa55aa495"];
static SHOWN: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Capture {
    source: Arc<HostTexture>,
    copy: Arc<ID3D12Resource>,
}

static PRESENT: Mutex<Option<(u64, Capture)>> = Mutex::new(None);

#[derive(Default)]
pub(crate) struct OnList {
    blit: AtomicUsize,
    recorded: AtomicBool,
    pending: Mutex<Option<Capture>>,
}

impl OnList {
    pub(crate) fn take_blit(&self) -> usize {
        if self.blit.load(Ordering::Relaxed) == 0 { 0 } else { self.blit.swap(0, Ordering::Relaxed) }
    }

    fn take(&self) -> Option<Capture> {
        if !self.recorded.load(Ordering::Acquire) {
            return None;
        }
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub(crate) fn reset(&self) {
        self.blit.store(0, Ordering::Relaxed);
        drop(self.take());
        self.recorded.store(false, Ordering::Relaxed);
    }

    pub(crate) fn submitted(&self) {
        if let Some(copy) = self.take() {
            let frame = crate::queue::presented() + 1;
            *PRESENT.lock().unwrap_or_else(|e| e.into_inner()) = Some((frame, copy));
        }
    }
}

fn shown(texture: &ID3D12Resource) -> bool {
    SHOWN.iter().any(|s| s.load(Ordering::Relaxed) == texture.as_raw() as usize)
}

pub(crate) fn before_triangle(list: &HostList, target: This, pipeline: &HostPipeline) {
    if list.hudless.recorded.load(Ordering::Relaxed) || !crate::resource::host_copy_made(target).is_some_and(|t| shown(&t.texture)) {
        return;
    }
    if INTERFACE_COMPOSITE.iter().all(|hash| pipeline.stages.iter().any(|s| s.shader.hash == *hash)) {
        capture(list, target);
    } else {
        list.hudless.blit.store(target as usize, Ordering::Relaxed);
    }
}

/// A slot is unavailable until both the recording list and its pending present let go.
fn destination(texture: &ID3D12Resource) -> Option<Arc<ID3D12Resource>> {
    // SAFETY: the caller holds the source for the duration of the recording.
    let mut desc = unsafe { texture.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.DepthOrArraySize != 1
        || desc.MipLevels != 1 || desc.SampleDesc.Count != 1
    {
        return None;
    }
    desc.Format = crate::host::swap_format(desc.Format)?;
    desc.Flags = D3D12_RESOURCE_FLAG_NONE;
    desc.Alignment = 0;
    static COPIES: Mutex<Vec<Arc<ID3D12Resource>>> = Mutex::new(Vec::new());
    let mut slots = COPIES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(i) = slots.iter().position(|t| Arc::strong_count(t) == 1) {
        // SAFETY: the slot owns the resource.
        let existing = unsafe { slots[i].GetDesc() };
        if (existing.Width, existing.Height, existing.Format) == (desc.Width, desc.Height, desc.Format) {
            return Some(slots[i].clone());
        }
        slots.swap_remove(i);
    }
    if slots.len() >= 4 {
        return None;
    }
    let copy = Arc::new(crate::dlssfg::texture(&desc, D3D12_RESOURCE_STATE_COPY_DEST)?);
    slots.push(copy.clone());
    Some(copy)
}

pub(crate) fn capture(list: &HostList, target: This) {
    if list.hudless.recorded.load(Ordering::Relaxed) {
        return;
    }
    let Some(source) = crate::resource::host_copy_made(target) else { return };
    if !shown(&source.texture) || source.rest().is_some() {
        return;
    }
    let Some(layout) = list.layout_of_now(&source, 0) else { return };
    let Some(copy) = destination(&source.texture) else { return };
    let [to, back] = crate::barriers::around(&source.texture, crate::barriers::WHOLE, layout, crate::barriers::ACCESS_COPY_SOURCE);
    crate::barriers::record_textures(&list.list, &[to]);
    // SAFETY: the destination rests in COPY_DEST and matches the single-subresource source.
    unsafe { list.list.CopyResource(copy.as_ref(), &source.texture) };
    crate::barriers::record_textures(&list.list, &[back]);
    list.hold(Box::new((source.clone(), copy.clone())));
    *list.hudless.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(Capture { source, copy });
    list.hudless.recorded.store(true, Ordering::Release);
}

/// Consume on every present. A missed command or a different target cannot reuse an older frame.
pub(crate) fn presented(texture: &ID3D12Resource) -> Option<Arc<ID3D12Resource>> {
    let captured = PRESENT.lock().unwrap_or_else(|e| e.into_inner()).take();
    if !crate::framewarp::wants_inputs() {
        return None;
    }
    if !shown(texture) {
        SHOWN[NEXT.fetch_add(1, Ordering::Relaxed) % SHOWN.len()].store(texture.as_raw() as usize, Ordering::Relaxed);
    }
    let (frame, captured) = captured?;
    if frame != crate::queue::presented() || captured.source.texture.as_raw() != texture.as_raw() {
        return None;
    }
    Some(captured.copy)
}
