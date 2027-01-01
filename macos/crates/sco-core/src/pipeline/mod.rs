//! Pipeline orchestration — bounded capture→encode queue, backpressure,
//! drop accounting. Backends are attached via the trait objects defined
//! in the sibling crates; this module owns ordering only.

/// Bounded frame queue between capture and encoder (V3 queue_depth).
pub struct FrameQueue<T> {
    depth: usize,
    _marker: std::marker::PhantomData<T>,
}

impl<T> FrameQueue<T> {
    pub fn new(depth: usize) -> Self {
        Self {
            depth,
            _marker: std::marker::PhantomData,
        }
    }

    pub fn depth(&self) -> usize {
        self.depth
    }
}
