//! Fixed-table capability and memory-quota isolation domains.

use hal::isolation::{Cap, CapSet, DomainId, IsolationError};
use hal::mem::PhysFrame;

/// Maximum number of concurrent isolation domains.
pub const MAX_DOMAINS: usize = 32;

/// Security and resource-accounting descriptor for an isolation domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DomainInfo {
    /// Unique domain identifier.
    pub id: DomainId,
    /// Monotonic generation distinguishing reused domain slots.
    pub generation: u32,
    /// Human-readable domain label.
    pub name: &'static str,
    /// Explicit capability bitmask granted to tasks in this domain.
    pub caps: CapSet,
    /// Maximum number of 4 KiB frames this domain may allocate.
    pub quota_frames: usize,
    /// Currently charged 4 KiB frames for this domain.
    pub used_frames: usize,
    /// Optional isolated page-table root frame (for future user-mode spaces).
    pub page_table_root: Option<PhysFrame>,
}

/// Fixed-capacity registry of active isolation domains (zero heap allocation).
pub struct DomainTable {
    slots: [Option<DomainInfo>; MAX_DOMAINS],
    next_gen: u32,
}

impl Default for DomainTable {
    fn default() -> Self {
        Self::new()
    }
}

impl DomainTable {
    /// Create a domain table initialized with root kernel domain `DomainId(0)`.
    pub const fn new() -> Self {
        let mut slots = [None; MAX_DOMAINS];
        slots[0] = Some(DomainInfo {
            id: DomainId(0),
            generation: 1,
            name: "kernel",
            caps: CapSet::kernel_full(),
            quota_frames: usize::MAX,
            used_frames: 0,
            page_table_root: None,
        });
        Self { slots, next_gen: 2 }
    }

    /// Create a new isolation domain with explicit capabilities and memory quota.
    pub fn create_domain(
        &mut self,
        name: &'static str,
        caps: CapSet,
        quota_frames: usize,
        page_table_root: Option<PhysFrame>,
    ) -> Result<DomainId, IsolationError> {
        for (idx, slot) in self.slots.iter_mut().enumerate().skip(1) {
            if slot.is_none() {
                let id = DomainId(idx as u16);
                let generation = self.next_gen;
                self.next_gen = self.next_gen.wrapping_add(1).max(1);
                *slot = Some(DomainInfo {
                    id,
                    generation,
                    name,
                    caps,
                    quota_frames,
                    used_frames: 0,
                    page_table_root,
                });
                return Ok(id);
            }
        }
        Err(IsolationError::InvalidDomain)
    }

    /// Look up metadata for `domain`.
    pub fn get(&self, domain: DomainId) -> Option<&DomainInfo> {
        self.slots.get(domain.0 as usize)?.as_ref()
    }

    /// Enforce that `domain` holds `required` capability.
    pub fn check_cap(&self, domain: DomainId, required: Cap) -> Result<(), IsolationError> {
        let info = self.get(domain).ok_or(IsolationError::InvalidDomain)?;
        if info.caps.has(required) {
            Ok(())
        } else {
            Err(IsolationError::MissingCapability { domain, required })
        }
    }

    /// Charge `frames` against `domain`'s memory quota (requires [`Cap::MemAlloc`]).
    pub fn charge_frames(&mut self, domain: DomainId, frames: usize) -> Result<(), IsolationError> {
        let Some(Some(info)) = self.slots.get_mut(domain.0 as usize) else {
            return Err(IsolationError::InvalidDomain);
        };
        if !info.caps.has(Cap::MemAlloc) {
            return Err(IsolationError::MissingCapability {
                domain,
                required: Cap::MemAlloc,
            });
        }
        let next = info.used_frames.saturating_add(frames);
        if next > info.quota_frames {
            return Err(IsolationError::QuotaExceeded {
                domain,
                limit_frames: info.quota_frames,
            });
        }
        info.used_frames = next;
        Ok(())
    }

    /// Release `frames` back to `domain`'s quota.
    pub fn release_frames(&mut self, domain: DomainId, frames: usize) {
        if let Some(Some(info)) = self.slots.get_mut(domain.0 as usize) {
            info.used_frames = info.used_frames.saturating_sub(frames);
        }
    }

    /// Release `frames` back to `domain` only if its generation matches `expected_gen`.
    pub fn release_frames_for_gen(&mut self, domain: DomainId, expected_gen: u32, frames: usize) {
        if let Some(Some(info)) = self.slots.get_mut(domain.0 as usize)
            && info.generation == expected_gen
        {
            info.used_frames = info.used_frames.saturating_sub(frames);
        }
    }

    /// Destroy a non-kernel domain once its tasks/frames are released.
    pub fn destroy_domain(&mut self, domain: DomainId) -> Result<(), IsolationError> {
        if domain.0 == 0 {
            return Err(IsolationError::InvalidDomain);
        }
        let Some(slot) = self.slots.get_mut(domain.0 as usize) else {
            return Err(IsolationError::InvalidDomain);
        };
        if slot.is_none() {
            return Err(IsolationError::InvalidDomain);
        }
        *slot = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_capabilities_and_quotas() {
        let mut table = DomainTable::new();
        assert!(table.check_cap(DomainId(0), Cap::SysAdmin).is_ok());

        let worker = table
            .create_domain("sandbox-worker", CapSet::worker_default(), 4, None)
            .expect("domain slot");

        assert!(table.check_cap(worker, Cap::ConsoleIo).is_ok());
        assert_eq!(
            table.check_cap(worker, Cap::SysAdmin),
            Err(IsolationError::MissingCapability {
                domain: worker,
                required: Cap::SysAdmin,
            })
        );

        assert!(table.charge_frames(worker, 3).is_ok());
        assert_eq!(
            table.charge_frames(worker, 2),
            Err(IsolationError::QuotaExceeded {
                domain: worker,
                limit_frames: 4,
            })
        );
        table.release_frames(worker, 2);
        assert!(table.charge_frames(worker, 2).is_ok());

        // Strict empty-cap domain cannot even allocate memory.
        let strict = table
            .create_domain("zero-cap", CapSet::empty(), 4, None)
            .expect("strict slot");
        assert_eq!(
            table.charge_frames(strict, 1),
            Err(IsolationError::MissingCapability {
                domain: strict,
                required: Cap::MemAlloc,
            })
        );
    }
}
