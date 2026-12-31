// SPDX-License-Identifier: MPL-2.0

use core::{
    num::Wrapping,
    ops::Range,
    sync::atomic::{AtomicUsize, Ordering},
};

use ostd::mm::{Frame, FrameAllocOptions, io::util::HasVmReaderWriter};
pub(crate) use ring_buffer::RingBuffer;

use super::{MultiRead, MultiWrite};
use crate::prelude::*;

// One producer and one consumer. Each endpoint is serialized by its caller.
// The counters also identify positions of Unix socket ancillary data.
struct ByteRing {
    pages: Vec<Frame<()>>,
    capacity: usize,
    head: AtomicUsize,
    tail: AtomicUsize,
}

pub(crate) struct ByteProducer(Arc<ByteRing>);
pub(crate) struct ByteConsumer(Arc<ByteRing>);

/// Allocate a byte stream without requiring adjacent physical pages.
pub(crate) fn byte_ring(capacity: usize) -> Result<(ByteProducer, ByteConsumer)> {
    assert!(capacity.is_power_of_two());
    let count = capacity.div_ceil(PAGE_SIZE);
    let mut pages = Vec::new();
    pages.try_reserve_exact(count).map_err(|_| Errno::ENOMEM)?;
    for _ in 0..count {
        crate::vm::check_page_headroom()?;
        pages.push(FrameAllocOptions::new().zeroed(false).alloc_frame()?);
    }
    let ring = Arc::try_new(ByteRing {
        pages,
        capacity,
        head: AtomicUsize::new(0),
        tail: AtomicUsize::new(0),
    })
    .map_err(|_| Errno::ENOMEM)?;
    Ok((ByteProducer(ring.clone()), ByteConsumer(ring)))
}

impl ByteRing {
    fn head(&self) -> Wrapping<usize> {
        Wrapping(self.head.load(Ordering::Acquire))
    }

    fn tail(&self) -> Wrapping<usize> {
        Wrapping(self.tail.load(Ordering::Acquire))
    }

    fn copy(
        &self,
        start: Wrapping<usize>,
        len: usize,
        mut chunk: impl FnMut(&Frame<()>, usize, usize) -> Result<usize>,
    ) -> Result<usize> {
        let mut copied = 0;
        while copied < len {
            let pos = (start + Wrapping(copied)).0 & (self.capacity - 1);
            let offset = pos % PAGE_SIZE;
            let n = (len - copied)
                .min(PAGE_SIZE - offset)
                .min(self.capacity - pos);
            let actual = chunk(&self.pages[pos / PAGE_SIZE], offset, n)?;
            copied += actual;
            if actual < n {
                break;
            }
        }
        Ok(copied)
    }
}

impl ByteProducer {
    pub(crate) fn capacity(&self) -> usize {
        self.0.capacity
    }

    /// Both endpoints must be exclusively held. Publish neither replacement
    /// until all queued bytes, including any wrapped prefix, have been copied.
    pub(crate) fn resize(&mut self, consumer: &mut ByteConsumer, capacity: usize) -> Result<()> {
        debug_assert!(Arc::ptr_eq(&self.0, &consumer.0));
        if capacity == self.capacity() {
            return Ok(());
        }
        let queued = consumer.len();
        if queued > capacity {
            return_errno!(Errno::EBUSY);
        }
        let (mut producer, reader) = byte_ring(capacity)?;
        self.0.copy(consumer.head(), queued, |page, offset, n| {
            let mut src = page.reader().to_fallible();
            producer.write_fallible(src.skip(offset).limit(n))
        })?;
        *self = producer;
        *consumer = reader;
        Ok(())
    }

    pub(crate) fn tail(&self) -> Wrapping<usize> {
        self.0.tail()
    }

    pub(crate) fn free_len(&self) -> usize {
        self.0.capacity - (self.tail() - self.0.head()).0
    }

    pub(crate) fn is_full(&self) -> bool {
        self.free_len() == 0
    }

    pub(crate) fn write_fallible(&mut self, reader: &mut dyn MultiRead) -> Result<usize> {
        let start = self.tail();
        let len = self.free_len().min(reader.sum_lens());
        let n = self.0.copy(start, len, |page, offset, n| {
            let mut dst = page.writer();
            dst.skip(offset).limit(n);
            Ok(reader.read(&mut dst)?)
        })?;
        self.0
            .tail
            .store((start + Wrapping(n)).0, Ordering::Release);
        Ok(n)
    }
}

impl ByteConsumer {
    pub(crate) fn head(&self) -> Wrapping<usize> {
        self.0.head()
    }

    pub(crate) fn tail(&self) -> Wrapping<usize> {
        self.0.tail()
    }

    pub(crate) fn len(&self) -> usize {
        (self.tail() - self.head()).0
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn pick_fallible(
        &self,
        range: Range<Wrapping<usize>>,
        writer: &mut dyn MultiWrite,
    ) -> Result<usize> {
        let len = (range.end - range.start).0;
        let offset = (range.start - self.head()).0;
        let available = self.len();
        if offset > available || len > available - offset {
            return_errno!(Errno::EINVAL);
        }
        self.0.copy(range.start, len, |page, offset, n| {
            let mut src = page.reader();
            src.skip(offset).limit(n);
            Ok(writer.write(&mut src)?)
        })
    }

    pub(crate) fn commit_read(&mut self, n: usize) {
        assert!(n <= self.len());
        self.0
            .head
            .store((self.head() + Wrapping(n)).0, Ordering::Release);
    }

    pub(crate) fn read_fallible(&mut self, writer: &mut dyn MultiWrite) -> Result<usize> {
        let n = self.pick_fallible(self.head()..self.tail(), writer)?;
        self.commit_read(n);
        Ok(n)
    }
}

#[cfg(ktest)]
mod test {
    use alloc::vec;

    use ostd::prelude::*;

    use super::*;

    #[ktest]
    fn byte_ring_one_byte() {
        let (mut prod, mut cons) = byte_ring(1).unwrap();

        let input = [u8::MAX];
        assert_eq!(
            prod.write_fallible(&mut reader_from(input.as_slice()))
                .unwrap(),
            1
        );
        assert_eq!(
            prod.write_fallible(&mut reader_from(input.as_slice()))
                .unwrap(),
            0
        );
        assert_eq!(cons.len(), 1);

        let mut output = [0u8];
        assert_eq!(
            cons.read_fallible(&mut writer_from(output.as_mut_slice()))
                .unwrap(),
            1
        );
        assert_eq!(
            cons.read_fallible(&mut writer_from(output.as_mut_slice()))
                .unwrap(),
            0
        );
        assert_eq!(prod.free_len(), 1);

        assert_eq!(output, input);
    }

    #[ktest]
    fn byte_ring_crosses_pages() {
        let (mut prod, mut cons) = byte_ring(4 * PAGE_SIZE).unwrap();
        assert_eq!(prod.free_len(), 4 * PAGE_SIZE);

        let step = 128;
        let mut input = vec![0u8; step];
        for i in (0..4 * PAGE_SIZE).step_by(step) {
            input.fill(i as _);
            let write_len = prod
                .write_fallible(&mut reader_from(input.as_slice()))
                .unwrap();
            assert_eq!(write_len, step);
        }
        assert!(prod.is_full());

        let mut output = vec![0u8; step];
        for i in (0..4 * PAGE_SIZE).step_by(step) {
            let read_len = cons
                .read_fallible(&mut writer_from(output.as_mut_slice()))
                .unwrap();
            assert_eq!(read_len, step);
            assert_eq!(output[0], i as u8);
            assert_eq!(output[step - 1], i as u8);
        }
        assert!(cons.is_empty());
    }

    fn reader_from(buf: &[u8]) -> VmReader<'_> {
        VmReader::from(buf).to_fallible()
    }

    fn writer_from(buf: &mut [u8]) -> VmWriter<'_> {
        VmWriter::from(buf).to_fallible()
    }
}
