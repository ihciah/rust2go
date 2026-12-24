// Copyright 2024 ihciah. All Rights Reserved.

use std::{
    cell::UnsafeCell,
    mem::MaybeUninit,
    ptr::NonNull,
    sync::{
        atomic::{
            AtomicU8,
            Ordering::{AcqRel, Acquire, Release},
        },
        Mutex,
    },
    task::Waker,
};

/// Create a pair of SlotReader and SlotWriter.
/// There's 2 reasons to use it when async rust to go ffi(Go holds writer and rust holds reader):
/// 1. Rust cannot guarantee trying read before go write.
/// 2. Rust can dealloc the memory before go write by simply drop it if using a Box directly.
#[inline]
pub fn new_atomic_slot<T, A>() -> (SlotReader<T, A>, SlotWriter<T, A>) {
    let inner = SlotInner::new();
    // clippy suggests Box::into_non_null here, but it was only stabilized in
    // Rust 1.99; keep the manual conversion so older toolchains keep working.
    #[allow(clippy::nonnull_unchecked_on_box_ptr)]
    let ptr = unsafe { NonNull::new_unchecked(Box::into_raw(Box::new(inner))) };
    (SlotReader(ptr), SlotWriter(ptr))
}

// Shared by the reader and the writer, so it must only be borrowed immutably.
struct SlotInner<T, A = ()> {
    state: State,
    data: UnsafeCell<MaybeUninit<T>>,
    attachment: UnsafeCell<Option<A>>,
    waker: Mutex<Option<Waker>>,
}

impl<T, A> Drop for SlotInner<T, A> {
    fn drop(&mut self) {
        if self.state.load() & 0b1000 != 0 {
            unsafe { self.data.get_mut().assume_init_drop() };
        }
    }
}

// 0b000x: x=1 means writer is dropped, x=0 means writer is alive.
// 0b00x0: x=1 means reader is dropped, x=0 means reader is alive.
// 0b0x00: x=1 means a writer has claimed the data, x=0 means it is free to write.
// 0bx000: x=1 means data is written, x=0 means data is not written.
#[repr(transparent)]
struct State(AtomicU8);

impl State {
    // Load with Acquire.
    #[inline]
    fn load(&self) -> u8 {
        self.0.load(Acquire)
    }

    /// Do CAS and return action result.
    fn fetch_update_action<F, O>(&self, mut f: F) -> O
    where
        F: FnMut(u8) -> (O, Option<u8>),
    {
        let mut curr = self.0.load(Acquire);
        loop {
            let (output, next) = f(curr);
            let next = match next {
                Some(next) => next,
                None => return output,
            };

            match self.0.compare_exchange(curr, next, AcqRel, Acquire) {
                Ok(_) => return output,
                Err(actual) => curr = actual,
            }
        }
    }
}

impl<T, A> SlotInner<T, A> {
    #[inline]
    const fn new() -> Self {
        Self {
            state: State(AtomicU8::new(0)),
            data: UnsafeCell::new(MaybeUninit::uninit()),
            attachment: UnsafeCell::new(None),
            waker: Mutex::new(None),
        }
    }

    #[inline]
    fn read(&self) -> Option<T> {
        let mut data = MaybeUninit::uninit();
        let copied = self.state.fetch_update_action(|curr| {
            if curr & 0b1000 != 0 {
                unsafe { data = self.data.get().read() };
                // unset the claimed and written bits
                (true, Some(curr & 0b0011))
            } else {
                (false, None)
            }
        });

        if copied {
            Some(unsafe { data.assume_init() })
        } else {
            None
        }
    }

    #[inline]
    fn write(&self, data: T) -> Option<T> {
        let succ = self.state.fetch_update_action(|curr| {
            if curr & 0b0100 != 0 {
                // data has been written or another writer has got this bit(but this would not happen in fact)
                (false, None)
            } else {
                // we got this bit
                (true, Some(0b0100 | curr))
            }
        });

        if !succ {
            return Some(data);
        }

        unsafe { self.data.get().write(MaybeUninit::new(data)) };
        // The reader may read the data as soon as this bit is set.
        self.state.0.fetch_or(0b1000, Release);
        None
    }

    /// Returns the old waker instead of dropping it while the lock is held:
    /// dropping a waker, like cloning one, may run code that uses this slot.
    #[inline]
    fn replace_waker(&self, waker: Waker) -> Option<Waker> {
        self.waker.lock().unwrap().replace(waker)
    }
}

#[repr(transparent)]
pub struct SlotReader<T, A = ()>(NonNull<SlotInner<T, A>>);
unsafe impl<T: Send, A: Send> Send for SlotReader<T, A> {}
unsafe impl<T: Send, A: Send> Sync for SlotReader<T, A> {}

impl<T, A> SlotReader<T, A> {
    #[inline]
    pub fn read(&self) -> Option<T> {
        unsafe { self.0.as_ref() }.read()
    }

    /// # Safety
    /// Must be read after attachment write.
    #[inline]
    pub unsafe fn read_with_attachment(&mut self) -> Option<(T, Option<A>)> {
        let inner = unsafe { self.0.as_ref() };
        // Once the data is written, the writer does not use the attachment.
        inner
            .read()
            .map(|res| (res, unsafe { (*inner.attachment.get()).take() }))
    }

    #[inline]
    pub(crate) fn set_waker(&mut self, waker: &Waker) {
        drop(unsafe { self.0.as_ref() }.replace_waker(waker.clone()));
    }
}

impl<T, A> Drop for SlotReader<T, A> {
    #[inline]
    fn drop(&mut self) {
        unsafe {
            if self
                .0
                .as_ref()
                .state
                .fetch_update_action(|curr| (curr & 0b001 != 0, Some(0b010 | curr)))
            {
                drop(Box::from_raw(self.0.as_ptr()));
            }
        }
    }
}

#[repr(transparent)]
pub struct SlotWriter<T, A = ()>(NonNull<SlotInner<T, A>>);
unsafe impl<T: Send, A: Send> Send for SlotWriter<T, A> {}
unsafe impl<T: Send, A: Send> Sync for SlotWriter<T, A> {}

impl<T, A> SlotWriter<T, A> {
    #[inline]
    pub fn write(self, data: T) {
        if unsafe { self.0.as_ref() }.write(data).is_none() {
            let waker = unsafe { self.0.as_ref().waker.lock().unwrap().take() };
            if let Some(waker) = waker {
                drop(self);
                waker.wake();
            }
        }
    }

    #[inline]
    pub fn into_ptr(self) -> *const () {
        let ptr = self.0.as_ptr() as *const ();
        std::mem::forget(self);
        ptr
    }

    /// # Safety
    /// Pointer must be a valid *SlotInner<T>.
    #[inline]
    pub unsafe fn from_ptr(ptr: *const ()) -> Self {
        Self(NonNull::new_unchecked(ptr as _))
    }

    #[inline]
    pub(crate) fn attach(&mut self, attachment: A) -> &mut A {
        unsafe { (*self.0.as_ref().attachment.get()).insert(attachment) }
    }

    #[inline]
    pub(crate) fn set_waker(&mut self, waker: Waker) {
        drop(unsafe { self.0.as_ref() }.replace_waker(waker));
    }
}

impl<T, A> Drop for SlotWriter<T, A> {
    #[inline]
    fn drop(&mut self) {
        unsafe {
            if self
                .0
                .as_ref()
                .state
                .fetch_update_action(|curr| (curr & 0b010 != 0, Some(0b001 | curr)))
            {
                drop(Box::from_raw(self.0.as_ptr()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc};
    use std::task::Wake;
    use std::time::Duration;

    use super::*;

    #[test]
    fn second_write_is_rejected_until_read() {
        let (reader, writer) = new_atomic_slot::<u32, ()>();
        let ptr = writer.into_ptr();
        unsafe { SlotWriter::<u32, ()>::from_ptr(ptr) }.write(1);
        // The slot is already written and no read happened in between: the
        // second writer gets its value back instead of overwriting the first.
        unsafe { SlotWriter::<u32, ()>::from_ptr(ptr) }.write(2);
        assert_eq!(reader.read(), Some(1));
        assert!(reader.read().is_none());
    }

    #[test]
    fn write_then_read() {
        let (reader, writer) = new_atomic_slot::<u32, ()>();
        // nothing written yet
        assert!(reader.read().is_none());

        writer.write(42);
        assert_eq!(reader.read(), Some(42));
        // data can only be read once
        assert!(reader.read().is_none());
    }

    #[test]
    fn value_can_be_read_before_the_writer_is_dropped() {
        // `SlotWriter::write` takes the waker before it drops the writer. A
        // reader that sets its waker in between is not woken, so it must
        // already see the value.
        let (reader, writer) = new_atomic_slot::<u32, ()>();
        assert!(unsafe { writer.0.as_ref() }.write(1).is_none());
        assert_eq!(reader.read(), Some(1));
        drop(writer);
        assert!(reader.read().is_none());
    }

    #[test]
    fn read_with_attachment_test() {
        let (mut reader, mut writer) = new_atomic_slot::<u32, String>();
        writer.attach("attachment".to_string());
        writer.write(7);

        let (v, attachment) = unsafe { reader.read_with_attachment() }.unwrap();
        assert_eq!(v, 7);
        assert_eq!(attachment, Some("attachment".to_string()));
        assert!(reader.read().is_none());
    }

    #[test]
    fn drop_writer_without_write() {
        let (reader, writer) = new_atomic_slot::<u32, ()>();
        drop(writer);
        assert!(reader.read().is_none());
    }

    #[test]
    fn drop_reader_first() {
        let (reader, writer) = new_atomic_slot::<u32, ()>();
        drop(reader);
        // writing after reader dropped must not crash;
        // the slot is freed when the writer is dropped.
        writer.write(1);
    }

    #[test]
    fn drop_both_without_write() {
        let (reader, writer) = new_atomic_slot::<u32, ()>();
        drop(writer);
        drop(reader);
    }

    #[test]
    fn writer_ptr_roundtrip() {
        let (reader, writer) = new_atomic_slot::<u64, ()>();
        let ptr = writer.into_ptr();
        assert!(!ptr.is_null());
        let writer = unsafe { SlotWriter::<u64, ()>::from_ptr(ptr) };
        writer.write(0xDEADBEEF);
        assert_eq!(reader.read(), Some(0xDEADBEEF));
    }

    #[test]
    fn write_wakes_reader_waker() {
        struct Flag(Arc<AtomicBool>);

        impl Wake for Flag {
            fn wake(self: Arc<Self>) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let woken = Arc::new(AtomicBool::new(false));
        let waker = Waker::from(Arc::new(Flag(woken.clone())));

        let (mut reader, writer) = new_atomic_slot::<u32, ()>();
        reader.set_waker(&waker);
        // updating the waker in place must also work
        reader.set_waker(&waker);

        writer.write(1);
        assert!(woken.load(Ordering::SeqCst));
        assert_eq!(reader.read(), Some(1));
    }

    #[test]
    fn slot_can_be_written_from_drop_of_replaced_waker() {
        struct WriteOnDrop(Option<SlotWriter<u32>>);

        impl Wake for WriteOnDrop {
            fn wake(self: Arc<Self>) {
                unreachable!("replaced before the write");
            }
        }

        impl Drop for WriteOnDrop {
            fn drop(&mut self) {
                self.0.take().unwrap().write(1);
            }
        }

        let (done, finished) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut reader, writer) = new_atomic_slot::<u32, ()>();
            reader.set_waker(&Arc::new(WriteOnDrop(Some(writer))).into());
            // Drops the waker above, which writes to the slot.
            reader.set_waker(Waker::noop());
            done.send(reader.read()).unwrap();
        });
        // With a timeout, a deadlock fails the test instead of hanging it.
        assert_eq!(finished.recv_timeout(Duration::from_secs(10)), Ok(Some(1)));
    }

    #[test]
    fn writer_set_waker() {
        let (reader, mut writer) = new_atomic_slot::<u32, ()>();
        writer.set_waker(Waker::noop().clone());
        writer.write(1);
        assert_eq!(reader.read(), Some(1));
    }

    #[test]
    fn reader_waker_updated_by_writer_write_without_waker() {
        // write without any waker registered: data is still readable
        let (reader, writer) = new_atomic_slot::<String, ()>();
        writer.write("hello".to_string());
        assert_eq!(reader.read(), Some("hello".to_string()));
    }
}
