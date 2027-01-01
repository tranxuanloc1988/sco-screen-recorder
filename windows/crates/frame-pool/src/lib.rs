//! Bounded pool of preallocated BGRA frame buffers (PERFORMANCE_POLICY:
//! no unbounded allocations in the frame path). `acquire()` returns None
//! when the pool is exhausted — it never allocates past capacity, which
//! makes backpressure explicit instead of hidden growth.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// One pooled frame buffer. Returns to its pool on Drop.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// Bytes per row (BGRA32 = width*4, 4-aligned by construction).
    pub stride: usize,
    /// Capture timestamp on the session's monotonic clock, in 100ns
    /// units. Set at grab COMPLETION — never a slot index: a slow grab
    /// must shift the timeline later, not compress it.
    pub pts_100ns: i64,
    pub data: Vec<u8>,
    pool: Arc<PoolInner>,
}

impl Frame {
    /// Wrap an externally-produced buffer as a frame — scratch path for
    /// GPU-readback sources whose dims don't match any pool. The inner
    /// pool is a single-use discard; the buffer just gets dropped.
    pub fn oneshot(width: u32, height: u32, data: Vec<u8>) -> Self {
        Frame {
            width,
            height,
            stride: width as usize * 4,
            pts_100ns: 0,
            data,
            pool: Arc::new(PoolInner {
                free: Mutex::new(Vec::new()),
                frame_bytes: usize::MAX,
                outstanding: AtomicUsize::new(1),
            }),
        }
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        let buf = std::mem::take(&mut self.data);
        if buf.capacity() >= self.pool.frame_bytes {
            self.pool.free.lock().unwrap().push(buf);
        }
        self.pool.outstanding.fetch_sub(1, Ordering::Relaxed);
    }
}

struct PoolInner {
    free: Mutex<Vec<Vec<u8>>>,
    frame_bytes: usize,
    outstanding: AtomicUsize,
}

pub struct FramePool {
    inner: Arc<PoolInner>,
    width: u32,
    height: u32,
    capacity: usize,
}

impl FramePool {
    /// Preallocate `capacity` frames of `width`x`height` BGRA32.
    pub fn new(width: u32, height: u32, capacity: usize) -> Self {
        let stride = width as usize * 4;
        let frame_bytes = stride * height as usize;
        let mut free = Vec::with_capacity(capacity);
        for _ in 0..capacity {
            free.push(vec![0u8; frame_bytes]);
        }
        Self {
            inner: Arc::new(PoolInner {
                free: Mutex::new(free),
                frame_bytes,
                outstanding: AtomicUsize::new(0),
            }),
            width,
            height,
            capacity,
        }
    }

    /// Take a frame. `None` = pool exhausted (bounded — caller must
    /// apply its drop/backpressure policy). Buffers that were dropped
    /// back get recycled; frames checked out past the initial capacity
    /// are still bounded by `capacity` total outstanding.
    pub fn acquire(&self) -> Option<Frame> {
        let prev = self.inner.outstanding.fetch_add(1, Ordering::Relaxed);
        if prev >= self.capacity {
            self.inner.outstanding.fetch_sub(1, Ordering::Relaxed);
            return None;
        }
        let buf = self
            .inner
            .free
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| vec![0u8; self.inner.frame_bytes]);
        Some(Frame {
            width: self.width,
            height: self.height,
            stride: self.width as usize * 4,
            pts_100ns: 0,
            data: buf,
            pool: Arc::clone(&self.inner),
        })
    }

    /// Frames currently checked out.
    pub fn outstanding(&self) -> usize {
        self.inner.outstanding.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_and_recycles() {
        let p = FramePool::new(64, 64, 2);
        let a = p.acquire().unwrap();
        let b = p.acquire().unwrap();
        assert!(p.acquire().is_none(), "pool must not grow past capacity");
        drop(a);
        let c = p.acquire().unwrap();
        assert_eq!(c.data.len(), 64 * 64 * 4);
        drop(b);
        drop(c);
    }
}
