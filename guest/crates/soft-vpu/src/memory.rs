//! Synthetic 32-bit physical memory pool for `IOGetPhyMem` / `IOGetVirtMem`.
//!
//! Each allocation gets 64-byte-aligned plain memory and a unique 512-byte-aligned synthetic
//! 32-bit `phy_addr` (`>= 0x1000_0000`), reusing freed address ranges so repeated open/close
//! cycles never exhaust the 32-bit address space.
//!
//! Difference from the real i.MX6 unit: `mxc_vpu.ko` maps DMA buffers `pgprot_writecombine`
//! (uncached CPU reads on Cortex-A9), whereas these buffers are ordinary cached RAM.

use alloc::alloc::{Layout, alloc_zeroed, dealloc};
use alloc::vec::Vec;

const BASE_PHY_ADDR: u32 = 0x1000_0000;
const PHY_ALIGN: u32 = 512;
const HOST_ALIGN: usize = 64;

struct Allocation {
    phy_addr: u32,
    phy_stride: u32,
    size: usize,
    layout: Layout,
    ptr: *mut u8,
    mapped: bool,
}

// SAFETY: `MemPool` is only accessed under the global VPU state lock.
unsafe impl Send for Allocation {}

pub struct MemPool {
    /// Active allocations kept sorted by `phy_addr` so freed gaps are reused cleanly.
    allocs: Vec<Allocation>,
}

impl Default for MemPool {
    fn default() -> Self {
        Self::new()
    }
}

impl MemPool {
    pub const fn new() -> Self {
        Self { allocs: Vec::new() }
    }

    fn find_gap(&self, phy_stride: u32) -> Option<(usize, u32)> {
        let mut cursor = BASE_PHY_ADDR;
        for (i, a) in self.allocs.iter().enumerate() {
            if let Some(end) = cursor.checked_add(phy_stride)
                && end <= a.phy_addr
            {
                return Some((i, cursor));
            }
            cursor = a.phy_addr.checked_add(a.phy_stride)?.max(cursor);
        }
        cursor.checked_add(phy_stride)?;
        Some((self.allocs.len(), cursor))
    }

    pub fn alloc(&mut self, size: usize) -> Option<(u32, usize)> {
        if size == 0 || size > 64 * 1024 * 1024 {
            return None;
        }
        let aligned_size = size.checked_next_multiple_of(HOST_ALIGN)?;
        let layout = Layout::from_size_align(aligned_size, HOST_ALIGN).ok()?;
        let phy_stride = u32::try_from(aligned_size).ok()?.checked_next_multiple_of(PHY_ALIGN)?;
        let (insert_pos, phy_addr) = self.find_gap(phy_stride)?;

        // SAFETY: `layout` has non-zero size and power-of-two alignment.
        let ptr = unsafe { alloc_zeroed(layout) };
        if ptr.is_null() {
            return None;
        }
        self.allocs.insert(
            insert_pos,
            Allocation { phy_addr, phy_stride, size, layout, ptr, mapped: false },
        );
        Some((phy_addr, ptr as usize))
    }

    pub fn map_virt(&mut self, phy_addr: u32) -> Option<*mut u8> {
        let entry = self.allocs.iter_mut().find(|a| a.phy_addr == phy_addr)?;
        entry.mapped = true;
        Some(entry.ptr)
    }

    pub fn unmap_virt(&mut self, phy_addr: u32) -> bool {
        if let Some(entry) = self.allocs.iter_mut().find(|a| a.phy_addr == phy_addr)
            && entry.mapped
        {
            entry.mapped = false;
            return true;
        }
        false
    }

    pub fn free(&mut self, phy_addr: u32) -> bool {
        let Some(pos) = self.allocs.iter().position(|a| a.phy_addr == phy_addr) else {
            return false;
        };
        let entry = self.allocs.remove(pos);
        // SAFETY: `ptr` was allocated with `layout` by `alloc_zeroed`.
        unsafe { dealloc(entry.ptr, entry.layout) };
        true
    }

    /// Resolves a physical sub-range `[phy_addr, phy_addr + len)` to a mutable host pointer.
    pub fn resolve_mut(&self, phy_addr: u32, len: usize) -> Option<*mut u8> {
        for entry in &self.allocs {
            if phy_addr >= entry.phy_addr {
                let off = (phy_addr - entry.phy_addr) as usize;
                if off.checked_add(len).is_some_and(|end| end <= entry.size) {
                    // SAFETY: `off + len <= entry.size` within the single allocation.
                    return Some(unsafe { entry.ptr.add(off) });
                }
            }
        }
        None
    }

    /// Resolves a physical sub-range `[phy_addr, phy_addr + len)` to an immutable host slice.
    pub fn resolve_slice(&self, phy_addr: u32, len: usize) -> Option<&[u8]> {
        let ptr = self.resolve_mut(phy_addr, len)?;
        // SAFETY: bounds checked by `resolve_mut`, valid while `self` is borrowed.
        Some(unsafe { core::slice::from_raw_parts(ptr, len) })
    }

    pub fn active_count(&self) -> usize {
        self.allocs.len()
    }
}

impl Drop for MemPool {
    fn drop(&mut self) {
        for entry in self.allocs.drain(..) {
            // SAFETY: `ptr` was allocated with `layout` by `alloc_zeroed`.
            unsafe { dealloc(entry.ptr, entry.layout) };
        }
    }
}
