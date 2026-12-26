//! Alignment-guaranteed heap buffer for OS DMA pass-through (notably Windows SPTD).

use std::alloc::{Layout, alloc_zeroed, dealloc, handle_alloc_error};
use std::ptr::NonNull;

/// A heap buffer aligned to a caller-chosen power-of-two boundary (e.g. 4096 bytes for DMA).
pub struct AlignedBuffer {
    ptr: NonNull<u8>,
    len: usize,
    align: usize,
}

// SAFETY: `AlignedBuffer` owns its heap allocation exclusively, just like `Vec<u8>`.
unsafe impl Send for AlignedBuffer {}
unsafe impl Sync for AlignedBuffer {}

impl AlignedBuffer {
    /// Allocate a zero-initialised buffer of `len` bytes aligned to at least `align` (power of two).
    pub fn new(len: usize, align: usize) -> Self {
        let align = align.max(1).next_power_of_two();
        if len == 0 {
            return Self { ptr: NonNull::dangling(), len: 0, align };
        }
        let layout = Layout::from_size_align(len, align).expect("valid aligned buffer layout");
        // SAFETY: `len > 0` and `align` is a non-zero power of two.
        let raw = unsafe { alloc_zeroed(layout) };
        let Some(ptr) = NonNull::new(raw) else {
            handle_alloc_error(layout);
        };
        Self { ptr, len, align }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn align(&self) -> usize {
        self.align
    }

    pub fn as_slice(&self) -> &[u8] {
        if self.len == 0 {
            &[]
        } else {
            // SAFETY: `self.ptr` points to `self.len` initialised bytes for the lifetime of `self`.
            unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
        }
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        if self.len == 0 {
            &mut []
        } else {
            // SAFETY: `self.ptr` points to `self.len` exclusively-owned initialised bytes.
            unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
        }
    }

    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        if self.len == 0 { std::ptr::null_mut() } else { self.ptr.as_ptr() }
    }
}

impl Drop for AlignedBuffer {
    fn drop(&mut self) {
        if self.len > 0 {
            let layout = Layout::from_size_align(self.len, self.align).expect("matching layout");
            // SAFETY: matches the allocation made in `AlignedBuffer::new`.
            unsafe { dealloc(self.ptr.as_ptr(), layout) };
        }
    }
}

/// Returns `true` if `ptr` satisfies the Windows `AlignmentMask` (`(ptr & mask) == 0`).
pub fn is_aligned_for_mask(ptr: *const u8, alignment_mask: usize) -> bool {
    (ptr as usize) & alignment_mask == 0
}
