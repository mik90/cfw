//! Feed a graph from a POSIX file descriptor with a user-owned foreign input.
//!
//! The graph declares a native channel with [`GraphPlan::foreign_input`] and the
//! producer takes its `Publisher` from the bindings. Nothing in the executor
//! knows the source exists: publishing a value wakes the callback through the
//! ordinary native path.
//!
//! Large payloads can be published as cheap handles (`Arc<[u8]>`, a sample
//! guard) so the framework moves only the handle, not the payload. Use
//! `Publisher::loan_uninit` to build such a value directly in arena storage.
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use callback::wake::Wake;
use callback::{Input, Publisher, time::FrameworkTime};
use callback_graph::{ApplicationBuilder, CallbackSchedule, ThreadPoolConfig};
use callback_macros::callback;
use live_executor::LiveExecutor;

pub const WAKEUPS: &str = "wakeups";
pub const ACCUMULATOR: &str = "accumulator";

const CAPACITY: usize = 16;
const WAKE_TOKEN: u64 = 1;
const STOP_TOKEN: u64 = 2;

/// Sums every count published on the foreign input channel.
pub struct Accumulator {
    total: Arc<AtomicU64>,
}

impl Accumulator {
    pub fn new(total: Arc<AtomicU64>) -> Self {
        Self { total }
    }
}

#[callback]
impl Accumulator {
    fn run(
        &self,
        #[channel(WAKEUPS)]
        #[capacity(CAPACITY)]
        #[trigger(true)]
        wakeups: Input<u64>,
    ) {
        for message in wakeups.inputs() {
            self.total.fetch_add(message.message, Ordering::Relaxed);
        }
    }
}

/// A source that owns the foreign input publisher and waits on POSIX fds.
struct EpollSource<'graph_storage> {
    publisher: Publisher<'graph_storage, u64>,
    epoll: RawFd,
    wakeups: UnixStream,
    stop: UnixStream,
}

impl<'graph_storage> EpollSource<'graph_storage> {
    /// Build the source and return the write ends used by the test driver and
    /// by the executor's shutdown wake.
    fn new(
        publisher: Publisher<'graph_storage, u64>,
    ) -> io::Result<(Self, UnixStream, UnixStream)> {
        let (wakeups, wakeups_driver) = UnixStream::pair()?;
        let (stop, stop_wake) = UnixStream::pair()?;

        // SAFETY: epoll_create1 returns a fresh file descriptor owned by the
        // caller, or a negative value on error.
        let epoll = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
        if epoll < 0 {
            return Err(io::Error::last_os_error());
        }

        let source = Self {
            publisher,
            epoll,
            wakeups,
            stop,
        };
        source.arm(&source.wakeups, WAKE_TOKEN)?;
        source.arm(&source.stop, STOP_TOKEN)?;
        Ok((source, wakeups_driver, stop_wake))
    }

    fn arm(&self, stream: &UnixStream, token: u64) -> io::Result<()> {
        let mut event = libc::epoll_event {
            events: libc::EPOLLIN as u32,
            u64: token,
        };
        // SAFETY: `epoll` and the stream's descriptor are open and owned by
        // `self`; `event` points to a valid epoll_event.
        let result = unsafe {
            libc::epoll_ctl(
                self.epoll,
                libc::EPOLL_CTL_ADD,
                stream.as_raw_fd(),
                &mut event,
            )
        };
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn run(mut self) -> io::Result<()> {
        let mut events = [libc::epoll_event { events: 0, u64: 0 }; 2];
        loop {
            // SAFETY: `events` is a valid buffer of `events.len()` entries.
            let ready = unsafe {
                libc::epoll_wait(self.epoll, events.as_mut_ptr(), events.len() as i32, -1)
            };
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            for event in &events[..ready as usize] {
                match event.u64 {
                    WAKE_TOKEN => self.publish_wakeup()?,
                    STOP_TOKEN => {
                        let mut byte = [0_u8; 1];
                        let _ = self.stop.read(&mut byte);
                        return Ok(());
                    }
                    _ => {}
                }
            }
        }
    }

    fn publish_wakeup(&mut self) -> io::Result<()> {
        let mut bytes = [0_u8; 8];
        self.wakeups.read_exact(&mut bytes)?;
        let count = u64::from_le_bytes(bytes);
        self.publisher
            .publish(count)
            .map_err(|error| io::Error::other(format!("publish failed: {error:?}")))?;
        self.publisher.flush(FrameworkTime::from_wall_clock());
        Ok(())
    }
}

impl Drop for EpollSource<'_> {
    fn drop(&mut self) {
        // SAFETY: `epoll` was created by `epoll_create1` and is owned by this
        // source.
        unsafe {
            libc::close(self.epoll);
        }
    }
}

/// Writes to the source's stop stream when the executor shuts down.
struct StopWake {
    writer: Mutex<UnixStream>,
}

impl Wake for StopWake {
    fn wake(&self) {
        let mut writer = self
            .writer
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let _ = writer.write_all(&[0_u8; 1]);
    }

    fn readiness_changed(&self) {}
}

/// Build and run the graph, publishing `counts` from the epoll source.
///
/// Returns the total observed by the callback.
pub fn run(counts: &[u64]) -> Result<u64, Box<dyn std::error::Error + Send + Sync>> {
    let total = Arc::new(AtomicU64::new(0));
    let mut app = ApplicationBuilder::new();
    app.add_callback(
        ACCUMULATOR,
        Accumulator::new(Arc::clone(&total)),
        CallbackSchedule::input_triggered(),
    );

    let mut plan = app.plan()?;
    let key = plan.foreign_input::<u64>(WAKEUPS, CAPACITY)?;
    let storage = plan.allocate()?;
    let (graph, bindings) = storage.bind_and_build()?;
    let publisher = bindings.native::<u64>(WAKEUPS)?.take_publisher(&key)?;

    let (source, mut wakeups, stop_wake) = EpollSource::new(publisher)?;
    let executor = LiveExecutor::new(ThreadPoolConfig::try_from(1)?, graph)?;
    let stop = executor.stop_signal();
    stop.on_stop(Arc::new(StopWake {
        writer: Mutex::new(stop_wake),
    }));

    let expected: u64 = counts.iter().sum();
    std::thread::scope(
        |scope| -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            let source = scope.spawn(move || source.run());
            executor.run_with(
                |stop| -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
                    for count in counts {
                        wakeups.write_all(&count.to_le_bytes())?;
                        wakeups.flush()?;
                    }
                    let deadline = Instant::now() + Duration::from_secs(5);
                    while total.load(Ordering::Relaxed) < expected {
                        if stop.is_stopped() {
                            return Err("executor stopped before every wakeup arrived".into());
                        }
                        if Instant::now() >= deadline {
                            return Err("timed out waiting for wakeups".into());
                        }
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Ok(())
                },
            )??;

            match source.join() {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(error.into()),
                Err(payload) => std::panic::resume_unwind(payload),
            }
        },
    )?;

    Ok(total.load(Ordering::Relaxed))
}
