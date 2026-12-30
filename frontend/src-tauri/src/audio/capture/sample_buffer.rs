use std::task::{Context, Poll};

use futures_util::task::AtomicWaker;
use ringbuf::{traits::Producer, HeapProd};

pub(super) fn enqueue_samples(producer: &mut HeapProd<f32>, waker: &AtomicWaker, samples: &[f32]) {
    if samples.is_empty() {
        return;
    }

    // Drop excess samples if the consumer falls behind. Even a full buffer
    // needs a wakeup so the consumer can drain the samples already queued.
    producer.push_slice(samples);
    waker.wake();
}

pub(super) fn poll_sample(
    waker: &AtomicWaker,
    cx: &Context<'_>,
    mut try_pop: impl FnMut() -> Option<f32>,
) -> Poll<Option<f32>> {
    if let Some(sample) = try_pop() {
        return Poll::Ready(Some(sample));
    }

    waker.register(cx.waker());
    // A callback can enqueue samples before the waker is registered.
    match try_pop() {
        Some(sample) => Poll::Ready(Some(sample)),
        None => Poll::Pending,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::task::{noop_waker_ref, waker, ArcWake};
    use ringbuf::{
        traits::{Consumer, Split},
        HeapRb,
    };
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    #[test]
    fn reads_samples_arriving_before_waker_registration() {
        let (mut producer, mut consumer) = HeapRb::new(2).split();
        let wake = AtomicWaker::new();
        let cx = Context::from_waker(noop_waker_ref());
        let mut first_read = true;

        assert_eq!(
            poll_sample(&wake, &cx, || {
                let sample = consumer.try_pop();
                if first_read {
                    first_read = false;
                    assert_eq!(sample, None);
                    enqueue_samples(&mut producer, &wake, &[1.0]);
                }
                sample
            }),
            Poll::Ready(Some(1.0))
        );
    }

    #[test]
    fn wakes_and_resumes_after_repeated_overflow() {
        struct WakeFlag(AtomicBool);
        impl ArcWake for WakeFlag {
            fn wake_by_ref(flag: &Arc<Self>) {
                flag.0.store(true, Ordering::Relaxed);
            }
        }

        let (mut producer, mut consumer) = HeapRb::new(2).split();
        let wake = AtomicWaker::new();
        let flag = Arc::new(WakeFlag(AtomicBool::new(false)));
        let task_waker = waker(flag.clone());
        let cx = Context::from_waker(&task_waker);

        enqueue_samples(&mut producer, &wake, &[1.0, 2.0]);
        wake.register(&task_waker);
        for _ in 0..16 {
            enqueue_samples(&mut producer, &wake, &[3.0]);
        }
        assert!(flag.0.swap(false, Ordering::Relaxed));

        for sample in [1.0, 2.0] {
            assert_eq!(
                poll_sample(&wake, &cx, || consumer.try_pop()),
                Poll::Ready(Some(sample))
            );
        }
        assert_eq!(poll_sample(&wake, &cx, || consumer.try_pop()), Poll::Pending);
        enqueue_samples(&mut producer, &wake, &[4.0]);
        assert!(flag.0.load(Ordering::Relaxed));
        assert_eq!(
            poll_sample(&wake, &cx, || consumer.try_pop()),
            Poll::Ready(Some(4.0))
        );
    }
}
