// Copyright 2024 ihciah. All Rights Reserved.

use std::{
    collections::VecDeque,
    future::Future,
    io,
    mem::{self, MaybeUninit},
    os::fd::RawFd,
    sync::atomic::{AtomicU32, AtomicU64, Ordering},
    task::Waker,
};

#[cfg(not(all(feature = "monoio", feature = "tpc")))]
use parking_lot::Mutex;
// Features cannot turn off a dependency, so Cargo would report it as unused.
#[cfg(all(feature = "monoio", feature = "tpc"))]
use parking_lot as _;
#[cfg(not(all(feature = "monoio", feature = "tpc")))]
use std::sync::Arc;

#[cfg(all(feature = "monoio", feature = "tpc"))]
use std::{cell::UnsafeCell, rc::Rc};

#[cfg(feature = "monoio")]
use local_sync::oneshot::{channel, Receiver, Sender};

#[cfg(all(feature = "tokio", not(feature = "monoio")))]
use tokio::sync::oneshot::{channel, Receiver, Sender};

#[cfg(feature = "monoio")]
use monoio::{select, spawn};
#[cfg(all(feature = "tokio", not(feature = "monoio")))]
use tokio::{select, spawn};

use crate::{
    eventfd::{new_pair, Awaiter, Notifier},
    util::yield_now,
};

#[cfg(not(all(feature = "monoio", feature = "tpc")))]
type SharedInner<T> = Arc<Mutex<WriteQueueInner<T>>>;
#[cfg(all(feature = "monoio", feature = "tpc"))]
type SharedInner<T> = Rc<UnsafeCell<WriteQueueInner<T>>>;

#[cfg(not(all(feature = "monoio", feature = "tpc")))]
type SharedNotifier = Arc<Notifier>;
#[cfg(all(feature = "monoio", feature = "tpc"))]
type SharedNotifier = Rc<Notifier>;

// The stop-signal receiver is shared by all user-side WriteQueue clones so
// that dropping the last clone releases it. The unstuck handler task must
// NOT hold a reference: `Receiver` is not `Clone`, so it is wrapped in
// Arc/Rc instead.
#[cfg(not(all(feature = "monoio", feature = "tpc")))]
type SharedGuard = Arc<Receiver<()>>;
#[cfg(all(feature = "monoio", feature = "tpc"))]
type SharedGuard = Rc<Receiver<()>>;

pub struct Guard {
    _rx: Receiver<()>,
}

pub struct ReadQueue<T> {
    queue: Queue<T>,
    unstuck_notifier: Notifier,
    #[cfg(all(feature = "tokio", not(feature = "monoio")))]
    tokio_handle: Option<tokio::runtime::Handle>,
}

impl<T> ReadQueue<T> {
    /// Returns the metadata of the inner queue.
    ///
    /// Note that only the memory fields of the returned meta are meaningful:
    /// `unstuck_fd` is `-1` because its ownership was transferred to the
    /// internal notifier in [`Queue::read`]. To obtain a shareable meta for
    /// a peer, use the one returned by [`Queue::new`] instead.
    #[inline]
    pub fn meta(&self) -> QueueMeta {
        self.queue.meta()
    }

    pub fn pop(&mut self) -> Option<T> {
        let maybe_item = self.queue.pop();
        if self.queue.stuck() {
            self.queue.mark_unstuck();
            self.unstuck_notifier.notify().ok();
        }
        maybe_item
    }

    #[cfg(feature = "monoio")]
    pub fn run_handler(mut self, handler: impl FnMut(T) + 'static) -> Result<Guard, io::Error>
    where
        T: 'static,
    {
        // Transfer the working fd ownership to the awaiter: the queue marks
        // it as -1 so it will not close it on drop (see `Queue::read`).
        let working_fd = mem::replace(&mut self.queue.working_fd, -1);
        let working_awaiter = unsafe { Awaiter::from_raw_fd(working_fd)? };
        let (tx, rx) = channel();
        spawn(self.working_handler(working_awaiter, handler, tx));
        Ok(Guard { _rx: rx })
    }

    #[cfg(all(feature = "tokio", not(feature = "monoio")))]
    pub fn run_handler(
        mut self,
        handler: impl FnMut(T) + Send + 'static,
    ) -> Result<Guard, io::Error>
    where
        T: Send + 'static,
    {
        // Transfer the working fd ownership to the awaiter: the queue marks
        // it as -1 so it will not close it on drop (see `Queue::read`).
        let working_fd = mem::replace(&mut self.queue.working_fd, -1);
        let working_awaiter = unsafe { Awaiter::from_raw_fd(working_fd)? };
        let (tx, rx) = channel();
        if let Some(tokio_handle) = self.tokio_handle.clone() {
            tokio_handle.spawn(self.working_handler(working_awaiter, handler, tx));
        } else {
            spawn(self.working_handler(working_awaiter, handler, tx));
        }
        Ok(Guard { _rx: rx })
    }

    #[cfg(feature = "monoio")]
    async fn working_handler(
        mut self,
        mut working_awaiter: Awaiter,
        mut handler: impl FnMut(T),
        mut tx: Sender<()>,
    ) {
        const YIELD_CNT: u8 = 3;
        let mut exit = std::pin::pin!(tx.closed());
        self.queue.mark_working();

        'p: loop {
            while let Some(item) = self.pop() {
                handler(item);
            }

            for _ in 0..YIELD_CNT {
                yield_now().await;
                if !self.queue.is_empty() {
                    continue 'p;
                }
            }

            if !self.queue.mark_unworking() {
                continue;
            }

            select! {
                peer_closed = working_awaiter.wait() => {
                    // The peer closed the socket: stop instead of spinning
                    // on the dead fd (the read reports EOF immediately and
                    // forever).
                    if peer_closed {
                        return;
                    }
                }
                _ = &mut exit => {
                    return;
                }
            }
            self.queue.mark_working();
        }
    }

    #[cfg(all(feature = "tokio", not(feature = "monoio")))]
    async fn working_handler(
        mut self,
        mut working_awaiter: Awaiter,
        mut handler: impl FnMut(T) + Send,
        mut tx: Sender<()>,
    ) where
        T: Send,
    {
        const YIELD_CNT: u8 = 3;
        let mut exit = std::pin::pin!(tx.closed());
        self.queue.mark_working();

        'p: loop {
            while let Some(item) = self.pop() {
                handler(item);
            }

            for _ in 0..YIELD_CNT {
                yield_now().await;
                if !self.queue.is_empty() {
                    continue 'p;
                }
            }

            if !self.queue.mark_unworking() {
                continue;
            }

            select! {
                peer_closed = working_awaiter.wait() => {
                    // The peer closed the socket: stop instead of spinning
                    // on the dead fd (the read reports EOF immediately and
                    // forever).
                    if peer_closed {
                        return;
                    }
                }
                _ = &mut exit => {
                    return;
                }
            }
            self.queue.mark_working();
        }
    }
}

pub struct WriteQueue<T> {
    inner: SharedInner<T>,
    working_notifier: SharedNotifier,
    // Stop-signal receiver for the unstuck handler, shared by all clones of
    // this handle. The handler task itself does not hold it, so dropping the
    // last WriteQueue clone releases the receiver and the handler observes
    // the closed channel and exits. (Keeping the receiver inside the shared
    // inner state — which the handler holds alive — would make the stop
    // branch unreachable and leak the handler task.)
    guard: SharedGuard,
}

impl<T> Clone for WriteQueue<T> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            working_notifier: self.working_notifier.clone(),
            guard: self.guard.clone(),
        }
    }
}

impl<T> WriteQueue<T> {
    // Return if the item is put into queue or pending tasks.
    // Note if the task is put into pending tasks, it will be sent to queue when the queue is not full.
    pub fn push(&self, item: T) -> bool {
        #[cfg(not(all(feature = "monoio", feature = "tpc")))]
        let mut inner = self.inner.lock();
        #[cfg(all(feature = "monoio", feature = "tpc"))]
        let inner = unsafe { &mut *self.inner.get() };
        let item = match inner.queue.push(item) {
            Ok(_) => {
                if !inner.queue.working() {
                    inner.queue.mark_working();
                    #[cfg(not(all(feature = "monoio", feature = "tpc")))]
                    drop(inner);
                    let _ = self.working_notifier.notify();
                }
                return true;
            }
            Err(item) => item,
        };

        // The queue is full now
        inner.queue.mark_stuck();
        // The reader may have drained the ring between the failed push and
        // the mark_stuck above. If so, deliver directly instead of parking:
        // the unstuck handler is asleep on the unstuck fd and the reader
        // only checks the stuck flag while popping, so nobody would wake it.
        let item = if !inner.queue.is_full() {
            match inner.queue.push(item) {
                Ok(_) => {
                    if !inner.queue.working() {
                        inner.queue.mark_working();
                        #[cfg(not(all(feature = "monoio", feature = "tpc")))]
                        drop(inner);
                        let _ = self.working_notifier.notify();
                    }
                    return true;
                }
                Err(item) => item,
            }
        } else {
            item
        };

        let pending = PendingTask {
            data: Some(item),
            waiter: None,
        };
        inner.pending_tasks.push_back(pending);
        false
    }

    // Return if the item is put into queue or pending tasks.
    // Note if the task is put into pending tasks, it will be sent to queue when the queue is not full.
    pub fn push_without_notify(&self, item: T) -> bool {
        #[cfg(not(all(feature = "monoio", feature = "tpc")))]
        let mut inner = self.inner.lock();
        #[cfg(all(feature = "monoio", feature = "tpc"))]
        let inner = unsafe { &mut *self.inner.get() };
        let item = match inner.queue.push(item) {
            Ok(_) => return true,
            Err(item) => item,
        };

        // The queue is full now
        inner.queue.mark_stuck();
        // See `push`: the reader may have drained the ring between the
        // failed push and the mark_stuck above, so deliver directly if the
        // ring has space again instead of parking the item forever.
        let item = if !inner.queue.is_full() {
            match inner.queue.push(item) {
                Ok(_) => return true,
                Err(item) => item,
            }
        } else {
            item
        };

        let pending = PendingTask {
            data: Some(item),
            waiter: None,
        };
        inner.pending_tasks.push_back(pending);
        false
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        #[cfg(not(all(feature = "monoio", feature = "tpc")))]
        let inner = self.inner.lock();
        #[cfg(all(feature = "monoio", feature = "tpc"))]
        let inner = unsafe { &*self.inner.get() };
        inner.queue.is_empty()
    }

    // If peer is not working, notify it and mark it working.
    // Return notified
    pub fn notify_manually(&self) -> bool {
        #[cfg(not(all(feature = "monoio", feature = "tpc")))]
        let inner = self.inner.lock();
        #[cfg(all(feature = "monoio", feature = "tpc"))]
        let inner = unsafe { &mut *self.inner.get() };

        if inner.queue.working() {
            return false;
        }

        inner.queue.mark_working();
        #[cfg(not(all(feature = "monoio", feature = "tpc")))]
        drop(inner);
        let _ = self.working_notifier.notify();
        true
    }

    pub fn push_with_awaiter(&self, item: T) -> PushResult {
        #[cfg(not(all(feature = "monoio", feature = "tpc")))]
        let mut inner = self.inner.lock();
        #[cfg(all(feature = "monoio", feature = "tpc"))]
        let inner = unsafe { &mut *self.inner.get() };

        let item = match inner.queue.push(item) {
            Ok(_) => {
                if !inner.queue.working() {
                    inner.queue.mark_working();
                    #[cfg(not(all(feature = "monoio", feature = "tpc")))]
                    drop(inner);
                    let _ = self.working_notifier.notify();
                }
                return PushResult::Ok;
            }
            Err(item) => item,
        };

        // The queue is full now
        inner.queue.mark_stuck();
        // See `push`: the reader may have drained the ring between the
        // failed push and the mark_stuck above, so deliver directly if the
        // ring has space again instead of parking the item forever.
        let item = if !inner.queue.is_full() {
            match inner.queue.push(item) {
                Ok(_) => {
                    if !inner.queue.working() {
                        inner.queue.mark_working();
                        #[cfg(not(all(feature = "monoio", feature = "tpc")))]
                        drop(inner);
                        let _ = self.working_notifier.notify();
                    }
                    return PushResult::Ok;
                }
                Err(item) => item,
            }
        } else {
            item
        };

        #[cfg(not(all(feature = "monoio", feature = "tpc")))]
        let waker_slot = Arc::new(Mutex::new(WakerSlot::None));
        #[cfg(all(feature = "monoio", feature = "tpc"))]
        let waker_slot = Rc::new(UnsafeCell::new(WakerSlot::None));
        let pending = PendingTask {
            data: Some(item),
            waiter: Some(waker_slot.clone()),
        };

        inner.pending_tasks.push_back(pending);
        PushResult::Pending(PushJoinHandle { waker_slot })
    }

    // The handler takes the shared state explicitly instead of a WriteQueue
    // clone so that it never holds the stop-signal receiver (see the
    // `guard` field).
    async fn unstuck_handler(
        inner: SharedInner<T>,
        working_notifier: SharedNotifier,
        mut unstuck_awaiter: Awaiter,
        mut tx: Sender<()>,
    ) {
        let mut exit = std::pin::pin!(tx.closed());
        loop {
            {
                #[cfg(not(all(feature = "monoio", feature = "tpc")))]
                let mut inner = inner.lock();
                #[cfg(all(feature = "monoio", feature = "tpc"))]
                let inner = unsafe { &mut *inner.get() };

                while let Some(mut pending_task) = inner.pending_tasks.pop_front() {
                    let data = pending_task.data.take().unwrap();
                    match inner.queue.push(data) {
                        Ok(_) => {
                            if let Some(waiter) = pending_task.waiter {
                                #[cfg(not(all(feature = "monoio", feature = "tpc")))]
                                waiter.lock().wake();
                                #[cfg(all(feature = "monoio", feature = "tpc"))]
                                unsafe {
                                    (*waiter.get()).wake()
                                };
                            }
                        }
                        Err(data) => {
                            pending_task.data = Some(data);
                            inner.pending_tasks.push_front(pending_task);
                            break;
                        }
                    }
                }
                if !inner.queue.working() {
                    inner.queue.mark_working();
                    let _ = working_notifier.notify();
                }
                if !inner.pending_tasks.is_empty() {
                    inner.queue.mark_stuck();
                    if !inner.queue.is_full() {
                        continue;
                    }
                }
            }

            select! {
                peer_closed = unstuck_awaiter.wait() => {
                    // The peer (reader) closed the socket: stop instead of
                    // spinning on the dead fd, and wake the parked waiters
                    // like the exit path below does — their items can never
                    // be delivered anymore.
                    if peer_closed {
                        #[cfg(not(all(feature = "monoio", feature = "tpc")))]
                        let mut inner = inner.lock();
                        #[cfg(all(feature = "monoio", feature = "tpc"))]
                        let inner = unsafe { &mut *inner.get() };
                        for pending_task in inner.pending_tasks.iter_mut() {
                            if let Some(waiter) = pending_task.waiter.take() {
                                #[cfg(not(all(feature = "monoio", feature = "tpc")))]
                                waiter.lock().wake();
                                #[cfg(all(feature = "monoio", feature = "tpc"))]
                                unsafe {
                                    (*waiter.get()).wake()
                                };
                            }
                        }
                        return;
                    }
                }
                _ = &mut exit => {
                    // Wake the waiters of items that are still pending so
                    // awaiting `push_with_awaiter` futures resolve when the
                    // write queue is dropped instead of hanging forever.
                    #[cfg(not(all(feature = "monoio", feature = "tpc")))]
                    let mut inner = inner.lock();
                    #[cfg(all(feature = "monoio", feature = "tpc"))]
                    let inner = unsafe { &mut *inner.get() };
                    for pending_task in inner.pending_tasks.iter_mut() {
                        if let Some(waiter) = pending_task.waiter.take() {
                            #[cfg(not(all(feature = "monoio", feature = "tpc")))]
                            waiter.lock().wake();
                            #[cfg(all(feature = "monoio", feature = "tpc"))]
                            unsafe {
                                (*waiter.get()).wake()
                            };
                        }
                    }
                    return;
                }
            }
        }
    }
}

pub struct WriteQueueInner<T> {
    queue: Queue<T>,
    pending_tasks: VecDeque<PendingTask<T>>,
}

impl<T> WriteQueue<T> {
    /// Returns the metadata of the inner queue.
    ///
    /// Note that only the memory fields of the returned meta are meaningful:
    /// both fds are `-1` because their ownership was transferred to the
    /// internal notifier/awaiter in [`Queue::write`]. To obtain a shareable
    /// meta for a peer, use the one returned by [`Queue::new`] instead.
    #[inline]
    pub fn meta(&self) -> QueueMeta {
        #[cfg(not(all(feature = "monoio", feature = "tpc")))]
        {
            self.inner.lock().queue.meta()
        }
        #[cfg(all(feature = "monoio", feature = "tpc"))]
        {
            unsafe { (*self.inner.get()).queue.meta() }
        }
    }
}

struct PendingTask<T> {
    // always Some, Option is for taking temporary
    data: Option<T>,
    #[cfg(not(all(feature = "monoio", feature = "tpc")))]
    waiter: Option<Arc<Mutex<WakerSlot>>>,
    #[cfg(all(feature = "monoio", feature = "tpc"))]
    waiter: Option<Rc<UnsafeCell<WakerSlot>>>,
}

enum WakerSlot {
    None,
    Some(Waker),
    Finished,
}

impl WakerSlot {
    fn wake(&mut self) {
        if let WakerSlot::Some(w) = mem::replace(self, Self::Finished) {
            w.wake();
        }
    }

    fn set_waker(&mut self, w: &Waker) -> bool {
        match self {
            WakerSlot::None => *self = WakerSlot::Some(w.to_owned()),
            WakerSlot::Some(old_waker) => old_waker.clone_from(w),
            WakerSlot::Finished => return true,
        }
        false
    }
}

pub struct Queue<T> {
    buffer_ptr: *mut MaybeUninit<T>,
    buffer_len: usize,

    head_ptr: *mut AtomicU64,
    tail_ptr: *mut AtomicU64,
    working_ptr: *mut AtomicU32,
    stuck_ptr: *mut AtomicU32,

    // The queue owns these fds and closes them on drop, no matter whether it
    // also owns the shared memory (see `do_drop`). An fd whose ownership has
    // been transferred to a Notifier/Awaiter (e.g. in `read`/`write`) is set
    // to -1 so it is not closed twice.
    working_fd: RawFd,
    unstuck_fd: RawFd,

    // Whether this queue owns the shared memory (buffer and head/tail/
    // working/stuck atomics) and frees it on drop. Memory ownership and fd
    // ownership are tracked separately: queues created by `new_from_meta`
    // do not own the memory, but do own the fds received via the meta.
    do_drop: bool,
}

unsafe impl<T: Send> Send for Queue<T> {}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct QueueMeta {
    pub buffer_ptr: usize,
    pub buffer_len: usize,
    pub head_ptr: usize,
    pub tail_ptr: usize,
    pub working_ptr: usize,
    pub stuck_ptr: usize,
    pub working_fd: RawFd,
    pub unstuck_fd: RawFd,
}

unsafe impl<T: Sync> Sync for Queue<T> {}

impl<T> Queue<T> {
    pub fn new(size: usize) -> Result<(Self, QueueMeta), io::Error> {
        if size == 0 {
            // A zero-sized ring is permanently full: every push would park
            // forever, so reject it up front.
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "mem-ring queue size must be positive",
            ));
        }
        // Create both fd pairs before leaking any memory, so a failure here
        // leaks nothing. If the second pair fails, close the first one.
        let (working_fd, working_fd_peer) = new_pair()?;
        let (unstuck_fd, unstuck_fd_peer) = match new_pair() {
            Ok(pair) => pair,
            Err(e) => {
                unsafe {
                    libc::close(working_fd);
                    libc::close(working_fd_peer);
                }
                return Err(e);
            }
        };

        // From here on nothing can fail: allocation failures abort, so the
        // leaked memory is always reclaimed by `Drop` once it exists.
        let buffer = unsafe {
            let mut v = Vec::<MaybeUninit<T>>::with_capacity(size);
            v.set_len(size);
            v.into_boxed_slice()
        };
        let buffer_slice = Box::leak(buffer);

        let head_ptr = Box::leak(Box::new(AtomicU64::new(0)));
        let tail_ptr = Box::leak(Box::new(AtomicU64::new(0)));
        let working_ptr = Box::leak(Box::new(AtomicU32::new(0)));
        let stuck_ptr = Box::leak(Box::new(AtomicU32::new(0)));

        let queue = Self {
            buffer_ptr: buffer_slice.as_mut_ptr(),
            buffer_len: size,
            head_ptr,
            tail_ptr,
            working_ptr,
            stuck_ptr,
            working_fd,
            unstuck_fd,
            do_drop: true,
        };
        let meta = QueueMeta {
            buffer_ptr: queue.buffer_ptr as _,
            buffer_len: queue.buffer_len,
            head_ptr: queue.head_ptr as _,
            tail_ptr: queue.tail_ptr as _,
            working_ptr: queue.working_ptr as _,
            stuck_ptr: queue.stuck_ptr as _,
            working_fd: working_fd_peer,
            unstuck_fd: unstuck_fd_peer,
        };

        Ok((queue, meta))
    }

    /// # Safety
    /// Must make sure the meta is valid until the Queue is dropped.
    ///
    /// The returned queue takes over the ownership of the fds in the meta
    /// and closes them on drop, but it does not own the shared memory and
    /// will not free it.
    pub unsafe fn new_from_meta(meta: &QueueMeta) -> Result<Self, io::Error> {
        let buffer_slice =
            std::slice::from_raw_parts_mut(meta.buffer_ptr as *mut MaybeUninit<T>, meta.buffer_len);
        let size = buffer_slice.len();
        let head_ptr = meta.head_ptr as *mut AtomicU64;
        let tail_ptr = meta.tail_ptr as *mut AtomicU64;
        let working_ptr = meta.working_ptr as *mut AtomicU32;
        let stuck_ptr = meta.stuck_ptr as *mut AtomicU32;
        let working_fd = meta.working_fd;
        let unstuck_fd = meta.unstuck_fd;
        Ok(Self {
            buffer_ptr: buffer_slice.as_mut_ptr(),
            buffer_len: size,
            head_ptr,
            tail_ptr,
            working_ptr,
            stuck_ptr,
            working_fd,
            unstuck_fd,
            do_drop: false,
        })
    }

    #[inline]
    pub fn is_memory_owner(&self) -> bool {
        self.do_drop
    }

    #[inline]
    pub fn meta(&self) -> QueueMeta {
        QueueMeta {
            buffer_ptr: self.buffer_ptr as _,
            buffer_len: self.buffer_len,
            head_ptr: self.head_ptr as _,
            tail_ptr: self.tail_ptr as _,
            working_ptr: self.working_ptr as _,
            stuck_ptr: self.stuck_ptr as _,
            working_fd: self.working_fd,
            unstuck_fd: self.unstuck_fd,
        }
    }

    pub fn read(mut self) -> ReadQueue<T> {
        // Transfer the unstuck fd ownership to the notifier and mark it as
        // -1 in the queue, so the fd is closed exactly once (by the
        // notifier). Falling back to a shared descriptor would double-close
        // it on drop and could close an unrelated reused fd.
        let unstuck_fd = mem::replace(&mut self.unstuck_fd, -1);
        let unstuck_notifier = unsafe { Notifier::from_raw_fd(unstuck_fd) };
        ReadQueue {
            queue: self,
            unstuck_notifier,
            #[cfg(all(feature = "tokio", not(feature = "monoio")))]
            tokio_handle: None,
        }
    }

    #[cfg(all(feature = "tokio", not(feature = "monoio")))]
    pub fn read_with_tokio_handle(mut self, tokio_handle: tokio::runtime::Handle) -> ReadQueue<T> {
        // See `read` for the fd ownership transfer.
        let unstuck_fd = mem::replace(&mut self.unstuck_fd, -1);
        let unstuck_notifier = unsafe { Notifier::from_raw_fd(unstuck_fd) };
        ReadQueue {
            queue: self,
            unstuck_notifier,
            tokio_handle: Some(tokio_handle),
        }
    }

    #[cfg(feature = "monoio")]
    pub fn write(mut self) -> Result<WriteQueue<T>, io::Error>
    where
        T: 'static,
    {
        // Transfer the fd ownership to the notifier and awaiter (see `read`).
        let working_fd = mem::replace(&mut self.working_fd, -1);
        let unstuck_fd = mem::replace(&mut self.unstuck_fd, -1);
        let working_notifier = unsafe { Notifier::from_raw_fd(working_fd) };
        // On failure the fd is closed by the dropped std UnixStream.
        let unstuck_awaiter = unsafe { Awaiter::from_raw_fd(unstuck_fd)? };

        let (tx, rx) = channel();
        #[cfg(feature = "tpc")]
        let inner = Rc::new(UnsafeCell::new(WriteQueueInner {
            queue: self,
            pending_tasks: VecDeque::new(),
        }));
        #[cfg(not(feature = "tpc"))]
        let inner = Arc::new(Mutex::new(WriteQueueInner {
            queue: self,
            pending_tasks: VecDeque::new(),
        }));
        #[cfg(feature = "tpc")]
        let working_notifier = Rc::new(working_notifier);
        #[cfg(not(feature = "tpc"))]
        let working_notifier = Arc::new(working_notifier);
        #[cfg(feature = "tpc")]
        let guard = Rc::new(rx);
        #[cfg(not(feature = "tpc"))]
        let guard = Arc::new(rx);
        let wq = WriteQueue {
            inner,
            working_notifier,
            guard,
        };

        spawn(WriteQueue::unstuck_handler(
            wq.inner.clone(),
            wq.working_notifier.clone(),
            unstuck_awaiter,
            tx,
        ));

        Ok(wq)
    }

    #[cfg(all(feature = "tokio", not(feature = "monoio")))]
    pub fn write(mut self) -> Result<WriteQueue<T>, io::Error>
    where
        T: Send + 'static,
    {
        // Transfer the fd ownership to the notifier and awaiter (see `read`).
        let working_fd = mem::replace(&mut self.working_fd, -1);
        let unstuck_fd = mem::replace(&mut self.unstuck_fd, -1);
        let working_notifier = unsafe { Notifier::from_raw_fd(working_fd) };
        // On failure the fd is closed by the dropped std UnixStream.
        let unstuck_awaiter = unsafe { Awaiter::from_raw_fd(unstuck_fd)? };

        let (tx, rx) = channel();
        let wq = WriteQueue {
            inner: Arc::new(Mutex::new(WriteQueueInner {
                queue: self,
                pending_tasks: VecDeque::new(),
            })),
            working_notifier: Arc::new(working_notifier),
            guard: Arc::new(rx),
        };

        spawn(WriteQueue::unstuck_handler(
            wq.inner.clone(),
            wq.working_notifier.clone(),
            unstuck_awaiter,
            tx,
        ));

        Ok(wq)
    }

    #[cfg(all(feature = "tokio", not(feature = "monoio")))]
    pub fn write_with_tokio_handle(
        mut self,
        tokio_handle: &tokio::runtime::Handle,
    ) -> Result<WriteQueue<T>, io::Error>
    where
        T: Send + 'static,
    {
        // Transfer the fd ownership to the notifier and awaiter (see `read`).
        let working_fd = mem::replace(&mut self.working_fd, -1);
        let unstuck_fd = mem::replace(&mut self.unstuck_fd, -1);
        let working_notifier = unsafe { Notifier::from_raw_fd(working_fd) };
        // On failure the fd is closed by the dropped std UnixStream.
        let unstuck_awaiter = unsafe { Awaiter::from_raw_fd(unstuck_fd)? };

        let (tx, rx) = channel();
        let wq = WriteQueue {
            inner: Arc::new(Mutex::new(WriteQueueInner {
                queue: self,
                pending_tasks: VecDeque::new(),
            })),
            working_notifier: Arc::new(working_notifier),
            guard: Arc::new(rx),
        };

        tokio_handle.spawn(WriteQueue::unstuck_handler(
            wq.inner.clone(),
            wq.working_notifier.clone(),
            unstuck_awaiter,
            tx,
        ));

        Ok(wq)
    }
}

impl<T> Drop for Queue<T> {
    fn drop(&mut self) {
        unsafe {
            if self.do_drop {
                // Drop the items still buffered between head and tail before
                // freeing the buffer: slots in that range hold live values
                // whose destructors would otherwise never run. Slots outside
                // it were already moved out by `pop` and must not be dropped.
                // Peers are documented to stop using the queue before it is
                // dropped, so the head/tail reads do not race with a writer.
                let head = (*self.head_ptr).load(Ordering::Acquire);
                let tail = (*self.tail_ptr).load(Ordering::Acquire);
                for i in head..tail {
                    let slot = self.buffer_ptr.add((i % self.buffer_len as u64) as usize);
                    std::ptr::drop_in_place(slot.cast::<T>());
                }
                let slice = std::slice::from_raw_parts_mut(self.buffer_ptr, self.buffer_len);
                let _ = Box::from_raw(slice as *mut [MaybeUninit<T>]);
                let _ = Box::from_raw(self.head_ptr);
                let _ = Box::from_raw(self.tail_ptr);
                let _ = Box::from_raw(self.working_ptr);
                let _ = Box::from_raw(self.stuck_ptr);
            }
            // Fd ownership is tracked separately from memory ownership:
            // close the fds this queue still owns (those not transferred to
            // a Notifier/Awaiter, which are marked as -1).
            if self.unstuck_fd != -1 {
                libc::close(self.unstuck_fd);
            }
            if self.working_fd != -1 {
                libc::close(self.working_fd);
            }
        }
    }
}

pub enum PushResult {
    Ok,
    Pending(PushJoinHandle),
}

/// Handle to an item parked by [`WriteQueue::push_with_awaiter`] because the
/// ring was full. The future resolves once the item is queued. If the write
/// queue is dropped — or the peer reader closes the notification socket —
/// while the item is still pending, the unstuck handler wakes the waiter on
/// exit and the future resolves without the item being sent.
pub struct PushJoinHandle {
    #[cfg(all(feature = "monoio", feature = "tpc"))]
    waker_slot: Rc<UnsafeCell<WakerSlot>>,

    #[cfg(not(all(feature = "monoio", feature = "tpc")))]
    waker_slot: Arc<Mutex<WakerSlot>>,
}

impl Future for PushJoinHandle {
    type Output = ();

    fn poll(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        #[cfg(all(feature = "monoio", feature = "tpc"))]
        let slot = unsafe { &mut *self.waker_slot.get() };
        #[cfg(not(all(feature = "monoio", feature = "tpc")))]
        let mut slot = self.waker_slot.lock();
        if slot.set_waker(cx.waker()) {
            return std::task::Poll::Ready(());
        }
        std::task::Poll::Pending
    }
}

impl<T> Queue<T> {
    pub fn len(&self) -> usize {
        let shead = unsafe { &*self.head_ptr };
        let stail = unsafe { &*self.tail_ptr };
        (stail.load(Ordering::Acquire) - shead.load(Ordering::Acquire)) as usize
    }

    pub fn is_empty(&self) -> bool {
        let shead = unsafe { &*self.head_ptr };
        let stail = unsafe { &*self.tail_ptr };
        stail.load(Ordering::Acquire) == shead.load(Ordering::Acquire)
    }

    pub fn is_full(&self) -> bool {
        let shead = unsafe { &*self.head_ptr };
        let stail = unsafe { &*self.tail_ptr };
        stail.load(Ordering::Acquire) - shead.load(Ordering::Acquire) == self.buffer_len as u64
    }

    fn push(&mut self, item: T) -> Result<(), T> {
        let shead = unsafe { &*self.head_ptr };
        let stail = unsafe { &*self.tail_ptr };

        let tail = stail.load(Ordering::Relaxed);
        if tail - shead.load(Ordering::Acquire) == self.buffer_len as u64 {
            return Err(item);
        }

        unsafe {
            (*self
                .buffer_ptr
                .add((tail % (self.buffer_len as u64)) as usize))
            .write(item);
        }
        stail.store(tail + 1, Ordering::Release);
        Ok(())
    }

    fn pop(&mut self) -> Option<T> {
        let shead = unsafe { &*self.head_ptr };
        let stail = unsafe { &*self.tail_ptr };

        let head = shead.load(Ordering::Relaxed);
        if head == stail.load(Ordering::Acquire) {
            return None;
        }

        let item = unsafe {
            (*self
                .buffer_ptr
                .add((head % (self.buffer_len as u64)) as usize))
            .assume_init_read()
        };
        shead.store(head + 1, Ordering::Release);
        Some(item)
    }

    #[inline]
    fn mark_unworking(&self) -> bool {
        unsafe { &*self.working_ptr }.store(0, Ordering::Release);
        if self.is_empty() {
            return true;
        }
        self.mark_working();
        false
    }

    #[inline]
    fn mark_working(&self) {
        unsafe { &*self.working_ptr }.store(1, Ordering::Release);
    }

    #[inline]
    fn working(&self) -> bool {
        unsafe { &*self.working_ptr }.load(Ordering::Acquire) == 1
    }

    #[inline]
    fn mark_unstuck(&self) {
        unsafe { &*self.stuck_ptr }.store(0, Ordering::Release);
    }

    #[inline]
    fn mark_stuck(&self) {
        unsafe { &*self.stuck_ptr }.store(1, Ordering::Release);
    }

    #[inline]
    fn stuck(&self) -> bool {
        unsafe { &*self.stuck_ptr }.load(Ordering::Acquire) == 1
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[cfg(feature = "monoio")]
    use monoio::time::sleep;
    #[cfg(all(feature = "tokio", not(feature = "monoio")))]
    use tokio::time::sleep;

    macro_rules! test {
        ($($i: item)*) => {$(
            #[cfg(feature = "monoio")]
            #[monoio::test(timer_enabled = true)]
            $i

            #[cfg(all(feature = "tokio", not(feature = "monoio")))]
            #[tokio::test]
            $i
        )*};
    }

    test! {
        async fn demo_wake() {
            let (mut tx, mut rx) = channel::<()>();

            let (q_read, meta) = Queue::<u8>::new(1024).unwrap();
            let q_write = unsafe { Queue::<u8>::new_from_meta(&meta) }.unwrap();
            let q_read = q_read.read();
            let q_write = q_write.write().unwrap();

            let _guard = q_read
                .run_handler(move |item| {
                    if item == 2 {
                        rx.close();
                    }
                })
                .unwrap();

            q_write.push(1);
            sleep(Duration::from_secs(1)).await;
            q_write.push(2);
            tx.closed().await;
        }

        async fn push_pop_and_pending() {
            let (q_read, meta) = Queue::<u32>::new(1).unwrap();
            let q_write = unsafe { Queue::<u32>::new_from_meta(&meta) }.unwrap();
            let mut q_read = q_read.read();
            let q_write = q_write.write().unwrap();

            assert!(q_write.is_empty());
            assert!(q_write.push(1));
            // queue is full now, item goes into pending tasks
            assert!(!q_write.push(2));
            assert!(!q_write.is_empty());

            assert_eq!(q_read.pop(), Some(1));
            // wait for the unstuck handler to flush pending tasks
            let mut got = None;
            for _ in 0..50 {
                if let Some(v) = q_read.pop() {
                    got = Some(v);
                    break;
                }
                sleep(Duration::from_millis(20)).await;
            }
            assert_eq!(got, Some(2));
            assert!(q_read.pop().is_none());
        }

        async fn push_without_notify_then_notify_manually() {
            let (q_read, meta) = Queue::<u32>::new(2).unwrap();
            let q_write = unsafe { Queue::<u32>::new_from_meta(&meta) }.unwrap();
            let mut q_read = q_read.read();
            let q_write = q_write.write().unwrap();

            assert!(q_write.push_without_notify(1));
            // first manual notify marks working and notifies the peer
            assert!(q_write.notify_manually());
            // already marked working now
            assert!(!q_write.notify_manually());
            assert_eq!(q_read.pop(), Some(1));
        }

        async fn push_without_notify_parks_when_full() {
            let (mut q_read, meta) = Queue::<u32>::new(1).unwrap();
            let q_write = unsafe { Queue::<u32>::new_from_meta(&meta) }.unwrap();
            let q_write = q_write.write().unwrap();

            assert!(q_write.push_without_notify(1));
            // the ring is full: the item is parked instead of pushed
            assert!(!q_write.push_without_notify(2));
            // popping notifies the unstuck handler, which flushes the parked
            // item into the freed slot
            assert_eq!(q_read.pop(), Some(1));
            let mut got = None;
            for _ in 0..50 {
                if let Some(v) = q_read.pop() {
                    got = Some(v);
                    break;
                }
                sleep(Duration::from_millis(20)).await;
            }
            assert_eq!(got, Some(2));
            assert!(q_read.pop().is_none());
        }

        async fn write_queue_clone_shares_state() {
            let (mut q_read, meta) = Queue::<u32>::new(2).unwrap();
            let q_write = unsafe { Queue::<u32>::new_from_meta(&meta) }.unwrap();
            let q_write = q_write.write().unwrap();

            let clone = q_write.clone();
            assert!(clone.push(1));
            assert!(q_write.push(2));
            assert_eq!(q_read.pop(), Some(1));
            assert_eq!(q_read.pop(), Some(2));
        }

        async fn push_with_awaiter_test() {
            let (q_read, meta) = Queue::<u32>::new(1).unwrap();
            let q_write = unsafe { Queue::<u32>::new_from_meta(&meta) }.unwrap();
            let mut q_read = q_read.read();
            let q_write = q_write.write().unwrap();

            // queue has space -> Ok
            assert!(matches!(q_write.push_with_awaiter(1), PushResult::Ok));
            // queue is full -> Pending
            let handle = match q_write.push_with_awaiter(2) {
                PushResult::Pending(h) => h,
                PushResult::Ok => panic!("expected pending"),
            };
            // pop one item; this notifies the unstuck handler
            assert_eq!(q_read.pop(), Some(1));
            // the join handle resolves once the pending item is queued
            handle.await;
            assert_eq!(q_read.pop(), Some(2));
        }

        async fn pending_push_awaiter_resolves_on_writer_drop() {
            let (q_read, meta) = Queue::<u32>::new(1).unwrap();
            let q_write = unsafe { Queue::<u32>::new_from_meta(&meta) }.unwrap();
            let mut q_read = q_read.read();
            let q_write = q_write.write().unwrap();

            assert!(q_write.push(1));
            let handle = match q_write.push_with_awaiter(2) {
                PushResult::Pending(handle) => handle,
                PushResult::Ok => panic!("expected pending"),
            };
            // Dropping the last WriteQueue clone stops the unstuck handler,
            // which must wake the parked waiter instead of leaving the
            // awaiting future pending forever.
            drop(q_write);
            handle.await;
            // The pending item was dropped together with the write queue,
            // not delivered.
            assert_eq!(q_read.pop(), Some(1));
            assert!(q_read.pop().is_none());
        }

        async fn unstuck_handler_wakes_waiters_on_peer_closed_fd() {
            let (mut q_read, meta) = Queue::<u32>::new(1).unwrap();
            // Detach the reader's end of the unstuck socketpair: closing it
            // makes the writer's unstuck handler observe EOF.
            let reader_unstuck_fd = q_read.unstuck_fd;
            q_read.unstuck_fd = -1;
            let q_write = unsafe { Queue::<u32>::new_from_meta(&meta) }.unwrap();
            let q_write = q_write.write().unwrap();

            assert!(q_write.push(1));
            let handle = match q_write.push_with_awaiter(2) {
                PushResult::Pending(handle) => handle,
                PushResult::Ok => panic!("expected pending"),
            };
            // The handler exits on the closed peer and wakes the parked
            // waiter, whose item can never be delivered anymore.
            unsafe { libc::close(reader_unstuck_fd) };
            handle.await;
            assert_eq!(q_read.pop(), Some(1));
            assert!(q_read.pop().is_none());
        }

        async fn demo_stuck() {
            let (mut tx, mut rx) = channel::<()>();

            let (q_read, meta) = Queue::<u8>::new(1).unwrap();
            let q_write = unsafe { Queue::<u8>::new_from_meta(&meta) }.unwrap();
            let q_read = q_read.read();
            let q_write = q_write.write().unwrap();

            let _guard = q_read
                .run_handler(move |item| {
                    if item == 4 {
                        rx.close();
                    }
                })
                .unwrap();
            println!("pushed {}", q_write.push(1));
            println!("pushed {}", q_write.push(2));
            println!("pushed {}", q_write.push(3));
            println!("pushed {}", q_write.push(4));
            sleep(Duration::from_secs(1)).await;

            tx.closed().await;
        }
        async fn write_queue_meta_after_write() {
            let (q_read, meta) = Queue::<u32>::new(4).unwrap();
            let q_write = unsafe { Queue::<u32>::new_from_meta(&meta) }.unwrap();
            let _q_read = q_read.read();
            let q_write = q_write.write().unwrap();

            // write() transferred both fds to the internal notifier/awaiter,
            // so the reported meta has -1 fds but valid memory fields.
            let wmeta = q_write.meta();
            assert_eq!(wmeta.buffer_len, 4);
            assert_eq!(wmeta.buffer_ptr, meta.buffer_ptr);
            assert_eq!(wmeta.working_fd, -1);
            assert_eq!(wmeta.unstuck_fd, -1);
        }

        async fn unstuck_flush_keeps_remaining_pending() {
            let (q_read, meta) = Queue::<u32>::new(1).unwrap();
            let q_write = unsafe { Queue::<u32>::new_from_meta(&meta) }.unwrap();
            let mut q_read = q_read.read();
            let q_write = q_write.write().unwrap();

            // One slot, three items: two go into pending tasks.
            assert!(q_write.push(1));
            assert!(!q_write.push(2));
            assert!(!q_write.push(3));

            // Each pop wakes the unstuck handler, which flushes exactly one
            // pending item; the other stays pending (queue still full).
            assert_eq!(q_read.pop(), Some(1));
            let mut got = Vec::new();
            for _ in 0..100 {
                if let Some(v) = q_read.pop() {
                    got.push(v);
                    if got.len() == 2 {
                        break;
                    }
                }
                sleep(Duration::from_millis(20)).await;
            }
            assert_eq!(got, vec![2, 3]);
            assert!(q_read.pop().is_none());
        }

        async fn unstuck_handler_stops_after_write_queue_drop() {
            // The READ side owns the shared memory here: dropping the last
            // WriteQueue clone stops the unstuck handler, which drops the
            // write-side queue; if that queue owned the memory, the buffer
            // would be freed while the read queue still points at it
            // (use-after-free).
            let (q_read, meta) = Queue::<u32>::new(1).unwrap();
            let q_write = unsafe { Queue::<u32>::new_from_meta(&meta) }.unwrap();
            let mut q_read = q_read.read();
            let q_write = q_write.write().unwrap();

            // One slot, two items: the second goes into pending tasks.
            assert!(q_write.push(1));
            assert!(!q_write.push(2));
            // This pop notifies the unstuck handler, which flushes the
            // pending item while the write queue is still alive.
            assert_eq!(q_read.pop(), Some(1));
            let mut got = None;
            for _ in 0..50 {
                if let Some(v) = q_read.pop() {
                    got = Some(v);
                    break;
                }
                sleep(Duration::from_millis(20)).await;
            }
            assert_eq!(got, Some(2));

            // Re-fill: one item in the queue, one pending. No pop follows,
            // so the handler stays parked in its wait until it is stopped.
            assert!(q_write.push(3));
            assert!(!q_write.push(4));

            // Dropping the last WriteQueue clone releases the stop-signal
            // receiver; the handler observes the closed channel and exits.
            drop(q_write);
            sleep(Duration::from_millis(100)).await;

            // The notify from this pop reaches no one: the remaining pending
            // item must never be flushed.
            assert_eq!(q_read.pop(), Some(3));
            sleep(Duration::from_millis(100)).await;
            assert!(q_read.pop().is_none());
        }

        async fn working_handler_stops_after_guard_drop() {
            // The WRITE side must own the shared memory here: when the
            // handler exits it drops the read queue, and if that queue were
            // the memory owner the shared buffer would be freed while the
            // write queue still points at it (use-after-free).
            let (q_write, meta) = Queue::<u8>::new(4).unwrap();
            let q_read = unsafe { Queue::<u8>::new_from_meta(&meta) }.unwrap();
            let q_read = q_read.read();
            let q_write = q_write.write().unwrap();

            let guard = q_read.run_handler(|_| {}).unwrap();
            assert!(q_write.push(1));
            sleep(Duration::from_millis(100)).await;
            assert!(q_write.is_empty());

            // Dropping the guard closes the stop channel; the handler leaves
            // its wait and returns, so later pushes are no longer consumed.
            drop(guard);
            sleep(Duration::from_millis(100)).await;
            assert!(q_write.push(2));
            sleep(Duration::from_millis(100)).await;
            assert!(!q_write.is_empty());
        }

        async fn working_handler_exits_on_peer_closed_fd() {
            // The WRITE side owns the shared memory: when the handler exits
            // it drops the read queue, which must not free the buffer the
            // write queue still uses.
            let (mut q_write, meta) = Queue::<u8>::new(4).unwrap();
            let q_read = unsafe { Queue::<u8>::new_from_meta(&meta) }.unwrap();
            let q_read = q_read.read();
            let _guard = q_read.run_handler(|_item| {}).unwrap();
            // Close the writer's end of the working socketpair: the handler
            // observes EOF and must exit instead of spinning on the dead fd.
            unsafe { libc::close(q_write.working_fd) };
            q_write.working_fd = -1;
            let q_write = q_write.write().unwrap();
            // Give the handler time to observe the EOF and exit; a push
            // afterwards must no longer be consumed.
            sleep(Duration::from_millis(100)).await;
            assert!(q_write.push(1));
            sleep(Duration::from_millis(100)).await;
            assert!(!q_write.is_empty());
        }

        async fn working_handler_repolls_during_yield() {
            let (mut tx, mut rx) = channel::<()>();

            let (q_read, meta) = Queue::<u8>::new(8).unwrap();
            let q_write = unsafe { Queue::<u8>::new_from_meta(&meta) }.unwrap();
            let q_read = q_read.read();
            let q_write = q_write.write().unwrap();

            let _guard = q_read
                .run_handler(move |item| {
                    if item == 3 {
                        rx.close();
                    }
                })
                .unwrap();

            assert!(q_write.push(1));
            // Stress the drain/yield/re-notify cycle: pushes arrive while the
            // handler may be in its yield loop, so both the immediate-drain
            // and the re-notify paths get exercised.
            sleep(Duration::from_millis(20)).await;
            assert!(q_write.push(2));
            sleep(Duration::from_millis(20)).await;
            assert!(q_write.push(3));
            tx.closed().await;
        }
    }

    #[cfg(all(feature = "tokio", not(feature = "monoio")))]
    #[tokio::test]
    async fn tokio_handle_variants() {
        let handle = tokio::runtime::Handle::current();
        let (mut tx, mut rx) = channel::<()>();

        let (q_read, meta) = Queue::<u8>::new(4).unwrap();
        let q_write = unsafe { Queue::<u8>::new_from_meta(&meta) }.unwrap();
        let q_read = q_read.read_with_tokio_handle(handle.clone());
        let q_write = q_write.write_with_tokio_handle(&handle).unwrap();

        let _guard = q_read
            .run_handler(move |item| {
                if item == 7 {
                    rx.close();
                }
            })
            .unwrap();

        q_write.push(7);
        tx.closed().await;
    }

    #[test]
    fn queue_basic_push_pop() {
        let (mut q, _meta) = Queue::<u32>::new(4).unwrap();
        assert!(q.is_memory_owner());
        assert!(q.is_empty());
        assert!(!q.is_full());

        q.push(1).unwrap();
        q.push(2).unwrap();
        q.push(3).unwrap();
        assert_eq!(q.len(), 3);
        assert!(!q.is_full());

        // FIFO order
        assert_eq!(q.pop(), Some(1));
        assert_eq!(q.pop(), Some(2));
        assert_eq!(q.len(), 1);

        // wrap around: tail indices 3, 0, 1
        q.push(4).unwrap();
        q.push(5).unwrap();
        q.push(6).unwrap();
        assert!(q.is_full());
        assert!(q.push(7).is_err());

        assert_eq!(q.pop(), Some(3));
        assert_eq!(q.pop(), Some(4));
        assert_eq!(q.pop(), Some(5));
        assert_eq!(q.pop(), Some(6));
        assert!(q.pop().is_none());
        assert!(q.is_empty());
    }

    #[test]
    fn drop_queue_drops_buffered_items() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };

        #[derive(Debug)]
        struct DropCounter(Arc<AtomicUsize>);
        impl Drop for DropCounter {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let counter = Arc::new(AtomicUsize::new(0));
        let (mut queue, _meta) = Queue::<DropCounter>::new(4).unwrap();
        queue.push(DropCounter(counter.clone())).unwrap();
        queue.push(DropCounter(counter.clone())).unwrap();

        // Popping an item drops it immediately...
        drop(queue.pop().unwrap());
        assert_eq!(counter.load(Ordering::SeqCst), 1);

        // ...and dropping the queue drops the item still buffered instead
        // of leaking it.
        drop(queue);
        assert_eq!(counter.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn new_rejects_zero_size() {
        // A zero-sized ring is permanently full and would park every push
        // forever.
        assert!(Queue::<u32>::new(0).is_err());
    }

    #[test]
    fn queue_from_meta() {
        let (mut owner, meta) = Queue::<u64>::new(2).unwrap();
        let mut peer = unsafe { Queue::<u64>::new_from_meta(&meta) }.unwrap();
        assert!(owner.is_memory_owner());
        assert!(!peer.is_memory_owner());

        peer.push(10).unwrap();
        peer.push(20).unwrap();
        assert!(peer.is_full());
        assert_eq!(owner.len(), 2);
        assert_eq!(owner.pop(), Some(10));
        assert_eq!(owner.pop(), Some(20));
        assert!(owner.is_empty());

        let meta2 = owner.meta();
        assert_eq!(meta2.buffer_len, 2);
        assert_eq!(meta2.buffer_ptr, meta.buffer_ptr);

        drop(peer);
        drop(owner);
    }

    // Returns true if the peer end of the socketpair `fd` belongs to has
    // been closed. `fd` itself must stay open during the check, so this is
    // not affected by fd number reuse in other threads.
    #[cfg(test)]
    fn peer_end_closed(fd: RawFd) -> bool {
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        (unsafe { libc::poll(&mut pfd, 1, 0) }) >= 0 && (pfd.revents & libc::POLLHUP) != 0
    }

    #[test]
    fn drop_closes_fds() {
        // A queue created from the meta owns the meta fds: it closes them on
        // drop even though it does not own the shared memory.
        let (owner, meta) = Queue::<u64>::new(2).unwrap();
        let peer = unsafe { Queue::<u64>::new_from_meta(&meta) }.unwrap();
        assert!(!peer.is_memory_owner());
        drop(peer);
        assert!(peer_end_closed(owner.working_fd));
        assert!(peer_end_closed(owner.unstuck_fd));
        drop(owner);

        // The owner queue closes its own fds on drop.
        let (owner, meta) = Queue::<u64>::new(2).unwrap();
        drop(owner);
        assert!(peer_end_closed(meta.working_fd));
        assert!(peer_end_closed(meta.unstuck_fd));

        unsafe {
            libc::close(meta.working_fd);
            libc::close(meta.unstuck_fd);
        }
    }

    #[test]
    fn drop_after_read_write_transfers() {
        // read() transfers the unstuck fd to the notifier; the queue still
        // owns the working fd. Both are closed exactly once on drop.
        let (q, meta) = Queue::<u64>::new(2).unwrap();
        let q_working_fd = q.working_fd;
        let rq = q.read();
        assert!(!peer_end_closed(meta.working_fd));
        assert!(!peer_end_closed(meta.unstuck_fd));

        // Documented behavior: meta() of a ReadQueue reports -1 for the
        // transferred unstuck fd, while the working fd remains valid.
        let rq_meta = rq.meta();
        assert_eq!(rq_meta.unstuck_fd, -1);
        assert_eq!(rq_meta.working_fd, q_working_fd);

        drop(rq);
        assert!(peer_end_closed(meta.working_fd));
        assert!(peer_end_closed(meta.unstuck_fd));

        unsafe {
            libc::close(meta.working_fd);
            libc::close(meta.unstuck_fd);
        }
    }

    #[test]
    fn waker_slot_transitions() {
        let waker = std::task::Waker::noop().clone();

        let mut slot = WakerSlot::None;
        // None -> Some
        assert!(!slot.set_waker(&waker));
        // Some -> Some (replace)
        assert!(!slot.set_waker(&waker));
        // wake consumes the waker and marks finished
        slot.wake();
        // finished slot reports true
        assert!(slot.set_waker(&waker));
        // wake on finished slot is a no-op
        slot.wake();
    }
}
