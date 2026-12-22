//! Where the client's tasks and timers run: tokio's runtime on a native device, the browser's
//! event loop on wasm32, where tokio has no runtime and its clock does not tick.
//!
//! The browser's futures are single-threaded, and so is wasm32 itself; its timers are wrapped
//! in [`SendWrapper`](send_wrapper::SendWrapper) so the client keeps the `Send` bounds the
//! native apps need. On wasm32 nothing ever moves to another thread, so the wrapper never
//! panics.

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::*;
#[cfg(target_arch = "wasm32")]
pub(crate) use web::*;

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::future::Future;

    /// Runs `task` on its own, detached.
    pub(crate) fn spawn(task: impl Future<Output = ()> + Send + 'static) {
        tokio::spawn(task);
    }

    /// Runs `work`, which blocks, off the async runtime.
    pub(crate) fn spawn_blocking<T: Send + 'static>(
        work: impl FnOnce() -> T + Send + 'static,
    ) -> tokio::task::JoinHandle<T> {
        tokio::task::spawn_blocking(work)
    }

    /// Whether there is a runtime to run the client's tasks on.
    pub(crate) fn available() -> bool {
        tokio::runtime::Handle::try_current().is_ok()
    }

    /// A new ULID, of this moment.
    pub(crate) fn ulid() -> ulid::Ulid {
        ulid::Ulid::generate()
    }

    pub(crate) mod time {
        pub(crate) use tokio::time::{
            Instant, MissedTickBehavior, interval, sleep, sleep_until, timeout,
        };
    }
}

#[cfg(target_arch = "wasm32")]
mod web {
    use std::future::Future;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    /// Runs `task` on its own, on the browser's event loop.
    pub(crate) fn spawn(task: impl Future<Output = ()> + 'static) {
        wasm_bindgen_futures::spawn_local(task);
    }

    /// Why work run with [`spawn_blocking`] gave nothing, as tokio's `JoinError`; never, in a
    /// browser.
    #[derive(Debug, thiserror::Error)]
    #[error("the work did not finish")]
    pub(crate) struct JoinError;

    /// What [`spawn_blocking`] gave, to await or to drop as tokio's `JoinHandle`.
    pub(crate) struct Done<T>(Option<T>);

    impl<T> Unpin for Done<T> {}

    impl<T> Future for Done<T> {
        type Output = Result<T, JoinError>;

        fn poll(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
            Poll::Ready(self.0.take().ok_or(JoinError))
        }
    }

    /// Runs `work` at once: a browser has no thread to block, so the work is short or it is
    /// not done at all.
    pub(crate) fn spawn_blocking<T>(work: impl FnOnce() -> T) -> Done<T> {
        Done(Some(work()))
    }

    /// Whether there is a runtime to run the client's tasks on: the browser's, always.
    pub(crate) fn available() -> bool {
        true
    }

    /// A new ULID, of this moment by the browser's clock: the OS clock `ulid` reads is not
    /// there.
    pub(crate) fn ulid() -> ulid::Ulid {
        let since = web_time::SystemTime::now()
            .duration_since(web_time::UNIX_EPOCH)
            .unwrap_or_default();
        ulid::Ulid::from_datetime(std::time::UNIX_EPOCH + since)
    }

    pub(crate) mod time {
        use std::future::Future;
        use std::pin::Pin;
        use std::task::{Context, Poll, ready};
        use std::time::Duration;

        use gloo_timers::future::TimeoutFuture;
        use send_wrapper::SendWrapper;
        pub(crate) use web_time::Instant;

        /// A future that completes at a deadline, as tokio's `Sleep`.
        pub(crate) struct Sleep {
            deadline: Instant,
            timer: Option<SendWrapper<TimeoutFuture>>,
        }

        /// Completes at `deadline`.
        pub(crate) fn sleep_until(deadline: Instant) -> Sleep {
            Sleep {
                deadline,
                timer: None,
            }
        }

        /// Completes after `duration`.
        pub(crate) fn sleep(duration: Duration) -> Sleep {
            sleep_until(Instant::now() + duration)
        }

        impl Sleep {
            /// Completes at `deadline` instead.
            pub(crate) fn reset(mut self: Pin<&mut Self>, deadline: Instant) {
                self.deadline = deadline;
                self.timer = None;
            }
        }

        impl Future for Sleep {
            type Output = ();

            fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
                loop {
                    let left = self.deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Poll::Ready(());
                    }
                    let timer = self.timer.get_or_insert_with(|| {
                        // A browser timer counts whole milliseconds, at most `u32::MAX`; one
                        // that ends early is armed again for what is left.
                        let millis = left.as_millis().saturating_add(1);
                        SendWrapper::new(TimeoutFuture::new(
                            u32::try_from(millis).unwrap_or(u32::MAX),
                        ))
                    });
                    ready!(Pin::new(&mut **timer).poll(cx));
                    self.timer = None;
                }
            }
        }

        /// What [`timeout`] fails with when its future did not complete in time.
        #[derive(Debug, thiserror::Error)]
        #[error("deadline has elapsed")]
        pub(crate) struct Elapsed;

        /// `future`'s output, unless `duration` passes first.
        pub(crate) async fn timeout<F: Future>(
            duration: Duration,
            future: F,
        ) -> Result<F::Output, Elapsed> {
            tokio::select! {
                output = future => Ok(output),
                () = sleep(duration) => Err(Elapsed),
            }
        }

        /// What an [`Interval`] does about ticks it missed: each next tick comes a period after
        /// the previous one completed, whatever is asked.
        #[derive(Clone, Copy, Debug)]
        pub(crate) enum MissedTickBehavior {
            /// A period after the previous tick completed.
            Delay,
        }

        /// Ticks every period, the first at once, as tokio's `Interval` does.
        pub(crate) struct Interval {
            next: Instant,
            period: Duration,
        }

        /// Ticks every `period`, the first at once.
        pub(crate) fn interval(period: Duration) -> Interval {
            Interval {
                next: Instant::now(),
                period,
            }
        }

        impl Interval {
            /// Waits for the next tick.
            pub(crate) async fn tick(&mut self) -> Instant {
                sleep_until(self.next).await;
                let now = Instant::now();
                self.next = now + self.period;
                now
            }

            /// Makes the next tick a period from now.
            pub(crate) fn reset(&mut self) {
                self.next = Instant::now() + self.period;
            }

            /// Ticks are always delayed by what they missed.
            pub(crate) fn set_missed_tick_behavior(&mut self, _: MissedTickBehavior) {}
        }
    }
}
