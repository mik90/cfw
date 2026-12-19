//! Feed a graph from a POSIX file descriptor with a user-owned foreign input.
//!
//! The graph declares a native channel with [`GraphPlan::foreign_input`]. The
//! source takes its [`ForeignInputPublisher`] from the bindings, implements
//! [`ForeignInputSource`], and is attached to the graph with
//! [`BuiltGraph::with_foreign_input_source`]. The live executor owns the
//! source thread and joins it with the workers.
//!
//! Large payloads can be published as cheap handles (`Arc<[u8]>`, a sample
//! guard) so the framework moves only the handle, not the payload. Use
//! `ForeignInputPublisher::publisher` to access `Publisher::loan_uninit` and
//! build such a value directly in arena storage.
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use callback::Input;
use callback::callback;
use callback::executor::{ExecutorStopToken, TimeSource};
use callback::foreign_input::{ForeignInputError, ForeignInputPublisher, ForeignInputSource};
use callback::wake::Wake;
use callback_graph::{ApplicationBuilder, BuildError, ThreadPoolConfig};
use live_executor::LiveExecutor;

pub const WAKEUPS_CHANNEL: &str = "wakeups";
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
        #[cfw(channel = WAKEUPS_CHANNEL, capacity = CAPACITY, trigger = true)] wakeups: Input<u64>,
    ) {
        for message in wakeups.inputs() {
            self.total.fetch_add(message.message, Ordering::Relaxed);
        }
    }
}

/// A source that owns the foreign input publisher and waits on POSIX fds.
struct EpollSource<'graph_storage> {
    publisher: ForeignInputPublisher<'graph_storage, u64>,
    epoll: RawFd,
    wakeups: UnixStream,
    stop: UnixStream,
    stop_wake: Option<UnixStream>,
}

impl<'graph_storage> EpollSource<'graph_storage> {
    /// Arm the wake and stop fds. The caller keeps the wake write end to drive
    /// the source.
    fn new(
        publisher: ForeignInputPublisher<'graph_storage, u64>,
        wakeups: UnixStream,
    ) -> io::Result<Self> {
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
            stop_wake: Some(stop_wake),
        };
        source.arm(&source.wakeups, WAKE_TOKEN)?;
        source.arm(&source.stop, STOP_TOKEN)?;
        Ok(source)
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

    fn publish_wakeup(&mut self, clock: &dyn TimeSource) -> io::Result<()> {
        let mut bytes = [0_u8; 8];
        self.wakeups.read_exact(&mut bytes)?;
        let count = u64::from_le_bytes(bytes);
        self.publisher
            .send(count, clock)
            .map_err(|error| io::Error::other(format!("publish failed: {error:?}")))?;
        Ok(())
    }

    fn epoll_loop(&mut self, clock: &dyn TimeSource) -> io::Result<()> {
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
                    WAKE_TOKEN => self.publish_wakeup(clock)?,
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

    fn close_epoll(&mut self) -> io::Result<()> {
        if self.epoll >= 0 {
            // SAFETY: `epoll` was created by `epoll_create1` and is owned by
            // this source.
            let result = unsafe { libc::close(self.epoll) };
            self.epoll = -1;
            if result < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
}

impl ForeignInputSource for EpollSource<'_> {
    fn name(&self) -> &str {
        "epoll_wakeups"
    }

    fn run(
        &mut self,
        stop: &dyn ExecutorStopToken,
        clock: &dyn TimeSource,
    ) -> Result<(), ForeignInputError> {
        let stop_wake = self
            .stop_wake
            .take()
            .expect("foreign input sources run once");
        stop.on_stop(Arc::new(StopWake {
            writer: Mutex::new(stop_wake),
        }));
        Ok(self.epoll_loop(clock)?)
    }

    fn stop(&mut self) -> Result<(), callback::foreign_input::ForeignInputStopError> {
        Ok(self.close_epoll()?)
    }
}

impl Drop for EpollSource<'_> {
    fn drop(&mut self) {
        let _ = self.close_epoll();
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
    app.add_callback(ACCUMULATOR, Accumulator::new(Arc::clone(&total)));

    let mut plan = app.plan()?;
    let input = plan.foreign_input::<u64>(WAKEUPS_CHANNEL, CAPACITY)?;
    let storage = plan.allocate()?;
    let (graph, bindings) = storage.bind_and_build()?;

    let (mut driver, wake_read) = UnixStream::pair()?;
    let graph = graph.with_foreign_input_source(&bindings, move |b| {
        let publisher = b.foreign_input(&input)?;
        EpollSource::new(publisher, wake_read).map_err(|error| BuildError(error.to_string()))
    })?;

    let executor = LiveExecutor::new(ThreadPoolConfig::try_from(1)?, graph)?;
    let stop = executor.stop_signal();
    let expected: u64 = counts.iter().sum();

    std::thread::scope(
        |scope| -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            let driver_stop = stop.clone();
            let driver_total = Arc::clone(&total);
            let driver = scope.spawn(move || {
                let result = (|| -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
                    for count in counts {
                        driver.write_all(&count.to_le_bytes())?;
                        driver.flush()?;
                    }
                    let deadline = Instant::now() + Duration::from_secs(5);
                    while driver_total.load(Ordering::Relaxed) < expected {
                        if driver_stop.is_stopped() {
                            return Err("executor stopped before every wakeup arrived".into());
                        }
                        if Instant::now() >= deadline {
                            return Err("timed out waiting for wakeups".into());
                        }
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Ok(())
                })();
                driver_stop.request_stop();
                result
            });

            let run_result = executor.run();
            let driver_result = driver.join();
            run_result?;
            match driver_result {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(error),
                Err(payload) => std::panic::resume_unwind(payload),
            }
        },
    )?;

    Ok(total.load(Ordering::Relaxed))
}
