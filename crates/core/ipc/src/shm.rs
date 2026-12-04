//! Bounded shared-memory (`Shm`) capability objects with deferred frame cleanup.

use hal::addr::{PAGE_SIZE, PhysAddr};
use hal::ipc::IPC_MAX_SHM_PAGES;
use hal::isolation::DomainId;
use hal::mem::PhysFrame;

/// Maximum concurrent shared-memory objects system-wide.
pub const MAX_SHM_OBJECTS: usize = 32;

/// Internal kernel identifier for a shared-memory capability object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct ShmId(pub u16);

/// Physical frames owned by a dead [`ShmObject`] waiting for kernel scrubbing and deallocation.
#[derive(Clone, Copy)]
pub struct ShmDrop {
    pub owner: DomainId,
    pub owner_gen: u32,
    pub page_count: u8,
    pub frames: [PhysFrame; IPC_MAX_SHM_PAGES],
}

#[derive(Clone, Copy)]
pub(crate) struct ShmObject {
    pub owner: DomainId,
    pub owner_gen: u32,
    pub page_count: u8,
    pub handle_refs: u16,
    pub map_refs: u16,
    pub frames: [PhysFrame; IPC_MAX_SHM_PAGES],
}

impl ShmObject {
    pub(crate) fn new(owner: DomainId, owner_gen: u32, pages: &[PhysFrame]) -> Self {
        let mut frames = [PhysFrame::containing_address(PhysAddr::new(0)); IPC_MAX_SHM_PAGES];
        let count = pages.len().min(IPC_MAX_SHM_PAGES);
        frames[..count].copy_from_slice(&pages[..count]);
        Self {
            owner,
            owner_gen,
            page_count: count as u8,
            handle_refs: 1,
            map_refs: 0,
            frames,
        }
    }

    pub(crate) fn into_drop(self) -> ShmDrop {
        ShmDrop {
            owner: self.owner,
            owner_gen: self.owner_gen,
            page_count: self.page_count,
            frames: self.frames,
        }
    }
}

pub(crate) struct ShmTable {
    slots: [Option<ShmObject>; MAX_SHM_OBJECTS],
}

impl ShmTable {
    pub(crate) const fn new() -> Self {
        Self {
            slots: [None; MAX_SHM_OBJECTS],
        }
    }

    pub(crate) fn insert(
        &mut self,
        owner: DomainId,
        owner_gen: u32,
        pages: &[PhysFrame],
    ) -> Option<ShmId> {
        let idx = self.slots.iter().position(|s| s.is_none())?;
        self.slots[idx] = Some(ShmObject::new(owner, owner_gen, pages));
        Some(ShmId(idx as u16))
    }

    pub(crate) fn add_handle_ref(&mut self, id: ShmId) {
        if let Some(Some(obj)) = self.slots.get_mut(id.0 as usize) {
            obj.handle_refs = obj.handle_refs.saturating_add(1);
        }
    }

    pub(crate) fn release_handle_ref(&mut self, id: ShmId) -> Option<ShmDrop> {
        let slot = self.slots.get_mut(id.0 as usize)?;
        let obj = slot.as_mut()?;
        obj.handle_refs = obj.handle_refs.saturating_sub(1);
        if obj.handle_refs == 0 && obj.map_refs == 0 {
            return slot.take().map(ShmObject::into_drop);
        }
        None
    }

    pub(crate) fn acquire_mapping(
        &mut self,
        id: ShmId,
    ) -> Option<(usize, [PhysFrame; IPC_MAX_SHM_PAGES])> {
        let obj = self.slots.get_mut(id.0 as usize)?.as_mut()?;
        obj.map_refs = obj.map_refs.saturating_add(1);
        Some((obj.page_count as usize, obj.frames))
    }

    pub(crate) fn release_mapping(&mut self, id: ShmId) -> Option<ShmDrop> {
        let slot = self.slots.get_mut(id.0 as usize)?;
        let obj = slot.as_mut()?;
        obj.map_refs = obj.map_refs.saturating_sub(1);
        if obj.handle_refs == 0 && obj.map_refs == 0 {
            return slot.take().map(ShmObject::into_drop);
        }
        None
    }

    pub(crate) fn active_count(&self) -> usize {
        self.slots.iter().filter(|s| s.is_some()).count()
    }
}

/// Convert requested byte size into 4 KiB page count (`1..=IPC_MAX_SHM_PAGES`).
pub fn shm_page_count(size_bytes: usize) -> Option<usize> {
    if size_bytes == 0 {
        return None;
    }
    let pages = size_bytes.div_ceil(PAGE_SIZE as usize);
    (1..=IPC_MAX_SHM_PAGES).contains(&pages).then_some(pages)
}
