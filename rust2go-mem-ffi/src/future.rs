// Copyright 2024 ihciah. All Rights Reserved.

use std::{future::Future, task::Waker};

use crate::SharedMut;

pub struct LocalFut<T> {
    pub slot: SharedMut<SlotInner<T>>,
}

pub struct SlotInner<T> {
    pub value: Option<T>,
    pub waker: Option<Waker>,
}

impl<T> Default for SlotInner<T> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<T> SlotInner<T> {
    #[inline]
    pub const fn new() -> Self {
        SlotInner {
            value: None,
            waker: None,
        }
    }
}

/// Runs `f` with exclusive access to the slot.
///
/// `f` must not run foreign code, i.e. clone, wake or drop a `Waker` or drop a
/// `T`: such code may access the same slot again, which is undefined behavior
/// without `tokio` and a deadlock with it. Move them out and use them afterwards.
#[inline]
fn with_slot<T, R>(shared: &SharedMut<SlotInner<T>>, f: impl FnOnce(&mut SlotInner<T>) -> R) -> R {
    #[cfg(all(feature = "tokio", not(feature = "monoio")))]
    {
        f(&mut shared.lock().unwrap())
    }
    #[cfg(not(all(feature = "tokio", not(feature = "monoio"))))]
    {
        // SAFETY: the `Rc` keeps the slot on this thread, and `f` does not
        // access it again, so this is the only reference.
        f(unsafe { &mut *shared.get() })
    }
}

#[inline]
pub fn set_result_for_shared_mut_slot<T>(shared: &SharedMut<SlotInner<T>>, val: T) {
    let (_replaced, waker) = with_slot(shared, |slot| (slot.value.replace(val), slot.waker.take()));
    if let Some(waker) = waker {
        waker.wake();
    }
}

impl<T> Future for LocalFut<T> {
    type Output = T;

    fn poll(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let waker = cx.waker().clone();
        let (value, _unused) = with_slot(&self.slot, |slot| match slot.value.take() {
            Some(val) => (Some(val), Some(waker)),
            None => (None, slot.waker.replace(waker)),
        });
        match value {
            Some(val) => std::task::Poll::Ready(val),
            None => std::task::Poll::Pending,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::RefCell,
        pin::Pin,
        sync::{mpsc, Arc},
        task::{Context, Poll, Wake},
        time::Duration,
    };

    use super::*;
    use crate::new_shared_mut;

    type Slot = SharedMut<SlotInner<Value>>;

    thread_local! {
        static SLOT: RefCell<Option<Slot>> = const { RefCell::new(None) };
    }

    /// Accesses the slot of the current thread again, like a waker that polls
    /// its task inline would.
    fn reenter(val: u32) {
        let slot = SLOT.with_borrow(|slot| slot.clone().unwrap());
        set_result_for_shared_mut_slot(&slot, Value(val));
    }

    const REENTER_ON_DROP: u32 = 100;

    #[derive(Debug)]
    struct Value(u32);

    impl Drop for Value {
        fn drop(&mut self) {
            if self.0 == REENTER_ON_DROP {
                reenter(3);
            }
        }
    }

    struct ReenterOnWake;

    impl Wake for ReenterOnWake {
        fn wake(self: Arc<Self>) {
            reenter(2);
        }
    }

    struct ReenterOnDrop;

    impl Wake for ReenterOnDrop {
        fn wake(self: Arc<Self>) {
            unreachable!("replaced before the result is set");
        }
    }

    impl Drop for ReenterOnDrop {
        fn drop(&mut self) {
            reenter(2);
        }
    }

    fn poll(slot: &Slot, waker: Waker) -> Poll<u32> {
        let mut fut = LocalFut { slot: slot.clone() };
        Pin::new(&mut fut)
            .poll(&mut Context::from_waker(&waker))
            .map(|val| val.0)
    }

    /// Runs `test` on its own thread, so that a deadlock fails the test instead
    /// of hanging it.
    fn with_reentered_slot(test: fn(&Slot)) {
        let (done, finished) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let slot = new_shared_mut(SlotInner::new());
            SLOT.set(Some(slot.clone()));
            test(&slot);
            let _ = done.send(());
        });
        if finished.recv_timeout(Duration::from_secs(10)) == Err(mpsc::RecvTimeoutError::Timeout) {
            panic!("deadlock on slot access");
        }
        thread.join().unwrap();
    }

    #[test]
    fn slot_can_be_accessed_from_wake() {
        with_reentered_slot(|slot| {
            assert_eq!(poll(slot, Arc::new(ReenterOnWake).into()), Poll::Pending);
            set_result_for_shared_mut_slot(slot, Value(1));
            assert_eq!(poll(slot, Waker::noop().clone()), Poll::Ready(2));
        });
    }

    #[test]
    fn slot_can_be_accessed_from_drop_of_replaced_waker() {
        with_reentered_slot(|slot| {
            assert_eq!(poll(slot, Arc::new(ReenterOnDrop).into()), Poll::Pending);
            // Drops the waker above, which sets the result.
            assert_eq!(poll(slot, Waker::noop().clone()), Poll::Pending);
            assert_eq!(poll(slot, Waker::noop().clone()), Poll::Ready(2));
        });
    }

    #[test]
    fn slot_can_be_accessed_from_drop_of_replaced_value() {
        with_reentered_slot(|slot| {
            set_result_for_shared_mut_slot(slot, Value(REENTER_ON_DROP));
            set_result_for_shared_mut_slot(slot, Value(1));
            assert_eq!(poll(slot, Waker::noop().clone()), Poll::Ready(3));
        });
    }
}
