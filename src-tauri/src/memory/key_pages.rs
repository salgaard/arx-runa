//! Memory pages that hold nothing but keys.
//!
//! The system locks whole pages and doesn't count how often, so one unlock ends the protection of
//! everything on the page. That is why the keys aren't on the heap, next to memory that SQLCipher locks
//! and unlocks for itself, and why a page is only unlocked when its last key is gone.
//!
//! The keys share their pages, because some Linux systems let a program lock only 64 KB, and SQLCipher
//! takes about 56 KB of that. A page for each key would be too much there when a password is changed.

use std::ptr::NonNull;
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::memory::error::MemoryLockError;
use crate::memory::platform;

/// Room for one key.
pub(super) const SLOT_BYTES: usize = 32;

/// 4 KB, the smallest page on all systems. Where pages are larger, the rest of the page stays empty.
const PAGE_BYTES: usize = SLOT_BYTES * u128::BITS as usize;

static KEY_PAGES: Mutex<KeyPages> = Mutex::new(KeyPages { pages: Vec::new() });

/// Reserves a zeroed place for `SLOT_BYTES` bytes in locked memory.
///
/// The caller must give it back with `return_slot`.
pub(super) fn take_slot() -> Result<NonNull<u8>, MemoryLockError> {
    key_pages().take_slot()
}

/// Gives a place back, so that another key can use it.
///
/// # Safety
/// `slot` must be from `take_slot`, hold only zeros, and not be used any more.
pub(super) unsafe fn return_slot(slot: NonNull<u8>) {
    // SAFETY: the caller guarantees the same.
    unsafe { key_pages().return_slot(slot) }
}

fn key_pages() -> MutexGuard<'static, KeyPages> {
    // Another thread that panicked can't have left the pages half changed.
    KEY_PAGES.lock().unwrap_or_else(PoisonError::into_inner)
}

struct KeyPages {
    pages: Vec<LockedPage>,
}

impl KeyPages {
    fn take_slot(&mut self) -> Result<NonNull<u8>, MemoryLockError> {
        #[cfg(test)]
        if platform::is_force_lock_failure() {
            return Err(platform::lock_failure());
        }

        if let Some(slot) = self.pages.iter_mut().find_map(LockedPage::take_slot) {
            return Ok(slot);
        }
        let mut page = LockedPage::new()?;
        let slot = page.take_slot().expect("a new page has room");
        self.pages.push(page);
        Ok(slot)
    }

    /// # Safety
    /// As for the function `return_slot`, with a slot from these pages.
    unsafe fn return_slot(&mut self, slot: NonNull<u8>) {
        #[cfg(test)]
        // SAFETY: the caller guarantees that `slot` is from `take_slot`, so its page is still there.
        unsafe {
            platform::record_release_snapshot(slot.as_ptr(), SLOT_BYTES);
        }

        let place = self
            .pages
            .iter()
            .enumerate()
            .find_map(|(index, page)| Some((index, page.slot_number(slot)?)));
        let Some((index, slot_number)) = place else {
            debug_assert!(false, "a slot must be on one of the pages");
            return;
        };
        self.pages[index].used &= !(1 << slot_number);
        if self.pages[index].used == 0 {
            self.pages.swap_remove(index);
        }
    }
}

/// A page that is locked from `new` until it is dropped.
struct LockedPage {
    start: NonNull<u8>,
    /// One bit for each slot, which is set while a key uses it.
    used: u128,
}

// SAFETY: the page belongs to this value alone, and doesn't depend on the thread that made it.
unsafe impl Send for LockedPage {}

impl LockedPage {
    fn new() -> Result<Self, MemoryLockError> {
        // From here on, `drop` frees the page, also when it can't be locked.
        let page = Self {
            start: platform::allocate_pages(PAGE_BYTES)?,
            used: 0,
        };
        // SAFETY: the page is live and has `PAGE_BYTES` bytes.
        unsafe { platform::lock_memory(page.start.as_ptr(), PAGE_BYTES) }?;
        Ok(page)
    }

    /// Returns `None` if the page is full.
    fn take_slot(&mut self) -> Option<NonNull<u8>> {
        let slot_number = self.used.trailing_ones();
        if slot_number == u128::BITS {
            return None;
        }
        self.used |= 1 << slot_number;
        // SAFETY: there is one bit for each slot, so this one is inside the page.
        Some(unsafe { self.start.add(slot_number as usize * SLOT_BYTES) })
    }

    /// Returns `None` if `slot` is on another page.
    fn slot_number(&self, slot: NonNull<u8>) -> Option<usize> {
        let offset = slot.addr().get().checked_sub(self.start.addr().get())?;
        (offset < PAGE_BYTES).then_some(offset / SLOT_BYTES)
    }
}

impl Drop for LockedPage {
    fn drop(&mut self) {
        // SAFETY: the page is from `allocate_pages` with the same length, and no key uses it any more.
        unsafe {
            platform::unlock_memory(self.start.as_ptr(), PAGE_BYTES);
            platform::free_pages(self.start, PAGE_BYTES);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{KeyPages, PAGE_BYTES, SLOT_BYTES};
    #[cfg(not(target_os = "macos"))]
    use crate::memory::platform::is_locked;

    const SLOTS_PER_PAGE: usize = PAGE_BYTES / SLOT_BYTES;

    #[test]
    fn test_key_pages_take_slot_fills_a_page_before_it_locks_another() {
        let mut key_pages = KeyPages { pages: Vec::new() };

        let mut slots: Vec<_> = (0..SLOTS_PER_PAGE)
            .map(|_| key_pages.take_slot().unwrap())
            .collect();
        assert_eq!(key_pages.pages.len(), 1);
        slots.push(key_pages.take_slot().unwrap());
        assert_eq!(key_pages.pages.len(), 2);

        let places: HashSet<usize> = slots.iter().map(|slot| slot.addr().get()).collect();
        assert_eq!(places.len(), slots.len(), "no two keys in one place");
    }

    #[test]
    fn test_key_pages_return_slot_makes_room_for_another_key() {
        let mut key_pages = KeyPages { pages: Vec::new() };
        let _kept = key_pages.take_slot().unwrap();
        let returned = key_pages.take_slot().unwrap();

        // SAFETY: the slot is from `take_slot`, and nothing was written to it.
        unsafe { key_pages.return_slot(returned) };

        assert_eq!(key_pages.take_slot().unwrap(), returned);
    }

    #[test]
    fn test_key_pages_return_slot_only_unlocks_a_page_after_its_last_key() {
        let mut key_pages = KeyPages { pages: Vec::new() };
        let first = key_pages.take_slot().unwrap();
        let second = key_pages.take_slot().unwrap();

        // SAFETY: the slot is from `take_slot`, and nothing was written to it.
        unsafe { key_pages.return_slot(first) };
        assert_eq!(key_pages.pages.len(), 1);
        // macOS has no simple way to tell if a page is locked.
        #[cfg(not(target_os = "macos"))]
        assert!(is_locked(second.as_ptr()));

        // SAFETY: as above.
        unsafe { key_pages.return_slot(second) };
        assert!(key_pages.pages.is_empty());
    }
}
