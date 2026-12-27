use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::{Mutex, MutexGuard, RwLock};
use tracing::{info, trace, warn};

pub const KEYBOARD_LED_MASK_NUM_LOCK: u8 = 1 << 0;
pub const KEYBOARD_LED_MASK_CAPS_LOCK: u8 = 1 << 1;
pub const KEYBOARD_LED_MASK_SCROLL_LOCK: u8 = 1 << 2;
pub const KEYBOARD_LED_MASK_COMPOSE: u8 = 1 << 3;
pub const KEYBOARD_LED_MASK_KANA: u8 = 1 << 4;
pub const KEYBOARD_LED_VALID_MASKS: u8 = KEYBOARD_LED_MASK_NUM_LOCK
    | KEYBOARD_LED_MASK_CAPS_LOCK
    | KEYBOARD_LED_MASK_SCROLL_LOCK
    | KEYBOARD_LED_MASK_COMPOSE
    | KEYBOARD_LED_MASK_KANA;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
pub struct KeyboardState {
    pub num_lock: bool,
    pub caps_lock: bool,
    pub scroll_lock: bool,
    pub compose: bool,
    pub kana: bool,
}

pub const HID_KEY_BUFFER_SIZE: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeysDownState {
    pub modifier: u8,
    pub keys: [u8; HID_KEY_BUFFER_SIZE],
}

fn modifier_mask(key: u8) -> Option<u8> {
    if (0xE0..=0xE7).contains(&key) { Some(1u8 << (key - 0xE0)) } else { None }
}

fn apply_keypress(state: &mut KeysDownState, key: u8, press: bool) {
    if let Some(mask) = modifier_mask(key) {
        if press {
            state.modifier |= mask;
        } else {
            state.modifier &= !mask;
        }
        return;
    }
    if key == 0 {
        return;
    }

    let buf = &mut state.keys;
    let mut target: Option<usize> = None;
    for (i, slot) in buf.iter().enumerate() {
        if *slot == key || *slot == 0 {
            target = Some(i);
            break;
        }
    }

    match target {
        Some(i) if press => buf[i] = key,
        Some(i) if buf[i] != 0 => {
            for j in i..buf.len() - 1 {
                buf[j] = buf[j + 1];
            }
            buf[buf.len() - 1] = 0;
        }
        // A seventh key has no slot. Marking the buffer with ErrorRollOver would
        // lose track of the six keys that are held, so their releases could never
        // clear it again.
        Some(_) | None => {}
    }
}

fn parse_keyboard_state(byte: u8) -> KeyboardState {
    KeyboardState {
        num_lock: byte & KEYBOARD_LED_MASK_NUM_LOCK != 0,
        caps_lock: byte & KEYBOARD_LED_MASK_CAPS_LOCK != 0,
        scroll_lock: byte & KEYBOARD_LED_MASK_SCROLL_LOCK != 0,
        compose: byte & KEYBOARD_LED_MASK_COMPOSE != 0,
        kana: byte & KEYBOARD_LED_MASK_KANA != 0,
    }
}

type KeyboardStateCallback = dyn Fn(KeyboardState) + Send + Sync + 'static;

/// Depth of the report queue feeding a writer thread. Sized to absorb a
/// burst of pointer events while the interrupt endpoint drains (~8ms/report
/// worst case) without replaying seconds of stale input after a host stall.
const HID_WRITE_QUEUE_DEPTH: usize = 64;

/// Upper bound for a single gadget write. The f_hid function blocks writes
/// until the host polls the interrupt endpoint, which never happens while the
/// host is suspended — without this bound a single report can hang forever.
const HID_WRITE_TIMEOUT: Duration = Duration::from_millis(100);

/// How long a queue stays quiet after a lost report before its writer sends the
/// held state again. Shorter than the host's key repeat delay, so a lost release
/// does not turn into repeated characters.
const HID_RESYNC_INTERVAL: Duration = Duration::from_millis(200);

const HID_WARN_INTERVAL: Duration = Duration::from_secs(5);

/// How long the keyboard LED reader waits in poll() before re-checking its stop
/// flag. Bounds how long `suspend_io` takes.
const READER_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// How long `resume_io` waits for the keyboard node to reappear after a bind.
const HIDG_NODE_WAIT: Duration = Duration::from_secs(5);

const ABS_POSITION_MAX: i32 = 0x7FFF;
const ABS_POSITION_CENTER: i32 = ABS_POSITION_MAX / 2;

const REPORT_ID_ABS_POINTER: u8 = 1;
const REPORT_ID_ABS_WHEEL: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Report {
    bytes: [u8; 8],
    len: usize,
}

impl Report {
    fn new<const N: usize>(payload: [u8; N]) -> Self {
        const { assert!(N <= 8) };
        let mut bytes = [0u8; 8];
        bytes[..N].copy_from_slice(&payload);
        Self { bytes, len: N }
    }

    fn keyboard(state: KeysDownState) -> Self {
        let [a, b, c, d, e, f] = state.keys;
        Self::new([state.modifier, 0, a, b, c, d, e, f])
    }

    fn keys_down(&self) -> KeysDownState {
        let [modifier, _, keys @ ..] = self.bytes;
        KeysDownState { modifier, keys }
    }

    fn abs_pointer(x: i32, y: i32, buttons: u8) -> Self {
        let [xl, xh] = (x.clamp(0, ABS_POSITION_MAX) as u16).to_le_bytes();
        let [yl, yh] = (y.clamp(0, ABS_POSITION_MAX) as u16).to_le_bytes();
        Self::new([REPORT_ID_ABS_POINTER, buttons, xl, xh, yl, yh])
    }

    fn rel_pointer(dx: i8, dy: i8, buttons: u8) -> Self {
        Self::new([buttons, dx as u8, dy as u8, 0])
    }

    fn payload(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

enum HidWriteCmd {
    Report(Report),
    /// Close the gadget fd and drop reports until `Resume`, then acknowledge.
    Suspend(mpsc::SyncSender<()>),
    Resume,
}

/// State shared by a [`ReportQueue`] and its writer thread.
struct HeldState {
    /// The report that puts the host into the state held right now (keys and
    /// buttons down, last absolute position) without any relative motion.
    report: Mutex<Report>,
    /// Set when a report was lost: the host may still see a key or button that
    /// was released since. The writer then sends `report` until it gets through.
    out_of_sync: AtomicBool,
    dropped: AtomicU64,
}

impl HeldState {
    fn report_lost(&self, count: u64) {
        self.dropped.fetch_add(count, Ordering::AcqRel);
        self.out_of_sync.store(true, Ordering::Release);
    }
}

/// Sending side of one /dev/hidgN. Every function has its own queue and writer
/// thread: hosts poll each interrupt endpoint independently, and one that ignores
/// the mice (BIOS, boot loader, text console) must not stall or drop keystrokes.
struct ReportQueue {
    path: String,
    /// The given held state with every key or button up.
    released: fn(Report) -> Report,
    held: Arc<HeldState>,
    tx: mpsc::SyncSender<HidWriteCmd>,
    last_full_warn: Mutex<Option<Instant>>,
}

impl ReportQueue {
    fn spawn(
        thread_name: &str,
        path: String,
        initial: Report,
        released: fn(Report) -> Report,
    ) -> anyhow::Result<Self> {
        let held = Arc::new(HeldState {
            report: Mutex::new(initial),
            out_of_sync: AtomicBool::new(false),
            dropped: AtomicU64::new(0),
        });
        let (tx, rx) = mpsc::sync_channel(HID_WRITE_QUEUE_DEPTH);
        let writer = HidWriter {
            path: path.clone(),
            file: None,
            suspended: false,
            held: Arc::clone(&held),
            last_warn: None,
            suppressed: 0,
        };
        std::thread::Builder::new()
            .name(thread_name.to_string())
            .spawn(move || writer.run(rx))
            .map_err(|e| anyhow::anyhow!("cannot start the {thread_name} thread: {e}"))?;
        Ok(Self { path, released, held, tx, last_full_warn: Mutex::new(None) })
    }

    /// Queues the report `change` returns after it updated the held state.
    fn send(&self, change: impl FnOnce(&mut Report) -> Report) -> anyhow::Result<()> {
        let mut held = self.held.report.lock();
        let report = change(&mut held);
        self.enqueue(&held, report)
    }

    /// Lets go of every held key or button; does nothing when none is held.
    fn release(&self) -> anyhow::Result<()> {
        let mut held = self.held.report.lock();
        let released = (self.released)(*held);
        if released == *held {
            return Ok(());
        }
        *held = released;
        self.enqueue(&held, released)
    }

    /// Takes the held-state guard so that the queue always ends in the held state.
    fn enqueue(&self, _held: &MutexGuard<'_, Report>, report: Report) -> anyhow::Result<()> {
        let cmd = match self.tx.try_send(HidWriteCmd::Report(report)) {
            Ok(()) => return Ok(()),
            Err(mpsc::TrySendError::Full(cmd)) => cmd,
            Err(mpsc::TrySendError::Disconnected(_)) => {
                anyhow::bail!("HID writer thread for {} terminated", self.path)
            }
        };
        // Tried again after setting the flag: if the queue is still full, the writer
        // has more to take from it and sees the flag before it next goes idle.
        self.held.out_of_sync.store(true, Ordering::Release);
        if self.tx.try_send(cmd).is_err() {
            self.held.report_lost(1);
            let mut last = self.last_full_warn.lock();
            if last.is_none_or(|t| t.elapsed() >= HID_WARN_INTERVAL) {
                *last = Some(Instant::now());
                warn!("HID write queue for {} full; dropping input (host stalled?)", self.path);
            }
        }
        Ok(())
    }

    fn suspend(&self) -> Option<mpsc::Receiver<()>> {
        // A new USB connection starts with nothing pressed.
        let mut held = self.held.report.lock();
        *held = (self.released)(*held);
        drop(held);
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        self.tx.send(HidWriteCmd::Suspend(ack_tx)).ok().map(|()| ack_rx)
    }

    fn resume(&self) -> anyhow::Result<()> {
        self.tx
            .send(HidWriteCmd::Resume)
            .map_err(|_| anyhow::anyhow!("HID writer thread for {} terminated", self.path))
    }
}

struct HidWriter {
    path: String,
    file: Option<std::fs::File>,
    suspended: bool,
    held: Arc<HeldState>,
    last_warn: Option<Instant>,
    suppressed: u64,
}

impl HidWriter {
    fn run(mut self, rx: mpsc::Receiver<HidWriteCmd>) {
        let mut next = None;
        loop {
            let cmd = match next.take() {
                Some(cmd) => cmd,
                None if !self.suspended && self.held.out_of_sync.load(Ordering::Acquire) => {
                    match rx.recv_timeout(HID_RESYNC_INTERVAL) {
                        Ok(cmd) => cmd,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            self.resync();
                            continue;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                None => match rx.recv() {
                    Ok(cmd) => cmd,
                    Err(mpsc::RecvError) => break,
                },
            };
            match cmd {
                HidWriteCmd::Report(_) if self.suspended => self.held.report_lost(1),
                HidWriteCmd::Report(report) => {
                    if let Err(e) = self.write_report(&report) {
                        next = self.drop_queued(&rx, &e);
                    }
                }
                HidWriteCmd::Suspend(ack) => {
                    self.suspended = true;
                    self.file = None;
                    self.held.out_of_sync.store(false, Ordering::Release);
                    // The requester may have timed out waiting; nothing to do then.
                    let _ = ack.send(());
                }
                HidWriteCmd::Resume => self.suspended = false,
            }
        }
        trace!("hid writer thread for {} exiting", self.path);
    }

    /// Drops the reports queued behind a failed one: replaying them once the host
    /// is back would type stale input. Returns a queued suspend or resume request,
    /// which must never be dropped.
    fn drop_queued(
        &mut self,
        rx: &mpsc::Receiver<HidWriteCmd>,
        err: &anyhow::Error,
    ) -> Option<HidWriteCmd> {
        self.file = None;
        let mut dropped = 1;
        let mut control = None;
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                HidWriteCmd::Report(_) => dropped += 1,
                cmd => {
                    control = Some(cmd);
                    break;
                }
            }
        }
        self.held.report_lost(dropped);
        self.warn_rate_limited(err, dropped);
        control
    }

    fn resync(&mut self) {
        // Cleared first: a report lost while this one is written sets it again.
        self.held.out_of_sync.store(false, Ordering::Release);
        let report = *self.held.report.lock();
        if let Err(e) = self.write_report(&report) {
            trace!("HID state of {} not delivered yet: {e}", self.path);
            self.file = None;
            self.held.out_of_sync.store(true, Ordering::Release);
        }
    }

    fn write_report(&mut self, report: &Report) -> anyhow::Result<()> {
        let file = match &mut self.file {
            Some(file) => file,
            None => {
                if !Path::new(&self.path).exists() {
                    anyhow::bail!("HID path not found: {}", self.path);
                }
                let file = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(&self.path)?;
                self.file.insert(file)
            }
        };

        let payload = report.payload();
        let deadline = Instant::now() + HID_WRITE_TIMEOUT;
        loop {
            match file.write(payload) {
                Ok(n) if n == payload.len() => return Ok(()),
                Ok(n) => anyhow::bail!("short HID write: {n}/{}", payload.len()),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    let remain = deadline.saturating_duration_since(Instant::now());
                    if remain.is_zero() || !poll_writable(file.as_raw_fd(), remain)? {
                        anyhow::bail!("HID write timed out (host not reading reports?)");
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn warn_rate_limited(&mut self, err: &anyhow::Error, dropped: u64) {
        self.suppressed += dropped;
        if self.last_warn.is_none_or(|t| t.elapsed() >= HID_WARN_INTERVAL) {
            warn!(
                "HID write to {} failed ({err}); {} report(s) dropped since last warning",
                self.path, self.suppressed
            );
            self.last_warn = Some(Instant::now());
            self.suppressed = 0;
        }
    }
}

fn poll_writable(fd: std::os::fd::RawFd, timeout: Duration) -> std::io::Result<bool> {
    poll_fd(fd, libc::POLLOUT, timeout)
}

fn poll_fd(
    fd: std::os::fd::RawFd,
    events: libc::c_short,
    timeout: Duration,
) -> std::io::Result<bool> {
    let mut pfd = libc::pollfd { fd, events, revents: 0 };
    let timeout_ms = timeout.as_millis().min(i32::MAX as u128) as libc::c_int;
    // SAFETY: `pfd` is a valid pollfd for the writer's open gadget fd and we
    // pass nfds=1 matching the single-element array.
    let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
    if rc < 0 {
        let e = std::io::Error::last_os_error();
        if e.kind() == std::io::ErrorKind::Interrupted {
            // Treat EINTR as "retry": the write loop re-checks the deadline.
            return Ok(true);
        }
        return Err(e);
    }
    Ok(rc > 0)
}

pub struct Hid {
    keyboard: ReportQueue,
    abs_mouse: ReportQueue,
    rel_mouse: ReportQueue,

    /// Stop flag and thread of the keyboard LED reader, while it runs.
    keyboard_reader: Mutex<Option<(Arc<AtomicBool>, JoinHandle<()>)>>,
    /// Set while the UDC is unbound or being rebound: no gadget fd may be open then.
    io_suspended: AtomicBool,
    /// Serialises `suspend_io`/`resume_io`: the USB state poller and the USB
    /// emulation toggle both drive them.
    io_transition: Mutex<()>,

    keyboard_state: Arc<RwLock<KeyboardState>>,
    on_keyboard_state_change: RwLock<Option<Arc<KeyboardStateCallback>>>,

    last_user_input: Mutex<Instant>,
}

impl Hid {
    pub fn new(
        keyboard_path: String,
        abs_mouse_path: String,
        rel_mouse_path: String,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            keyboard: ReportQueue::spawn(
                "hid-kbd-writer",
                keyboard_path,
                Report::keyboard(KeysDownState::default()),
                |_| Report::keyboard(KeysDownState::default()),
            )?,
            abs_mouse: ReportQueue::spawn(
                "hid-abs-writer",
                abs_mouse_path,
                Report::abs_pointer(ABS_POSITION_CENTER, ABS_POSITION_CENTER, 0),
                |mut held| {
                    held.bytes[1] = 0;
                    held
                },
            )?,
            rel_mouse: ReportQueue::spawn(
                "hid-rel-writer",
                rel_mouse_path,
                Report::rel_pointer(0, 0, 0),
                |_| Report::rel_pointer(0, 0, 0),
            )?,
            keyboard_reader: Mutex::new(None),
            io_suspended: AtomicBool::new(false),
            io_transition: Mutex::new(()),
            keyboard_state: Arc::new(RwLock::new(KeyboardState::default())),
            on_keyboard_state_change: RwLock::new(None),
            last_user_input: Mutex::new(Instant::now()),
        })
    }

    pub fn set_on_keyboard_state_change<F>(&self, f: F)
    where
        F: Fn(KeyboardState) + Send + Sync + 'static,
    {
        *self.on_keyboard_state_change.write() = Some(Arc::new(f));
    }

    pub fn open_keyboard_hid_file(&self) -> anyhow::Result<()> {
        let mut reader = self.keyboard_reader.lock();
        if reader.is_some() {
            return Ok(());
        }

        if !Path::new(&self.keyboard.path).exists() {
            anyhow::bail!("keyboard HID path not found: {}", self.keyboard.path);
        }

        // Non-blocking fd + poll with a timeout: the thread never sleeps inside
        // f_hidg_read, so it can be stopped before the UDC is rebound (see `suspend_io`).
        let mut file_for_read = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&self.keyboard.path)?;
        let on_change = self.on_keyboard_state_change.read().clone();
        let state_ref = Arc::clone(&self.keyboard_state);
        let stop = Arc::new(AtomicBool::new(false));
        let reader_stop = Arc::clone(&stop);
        // The state-change callback spawns tokio tasks, so the reader thread runs
        // inside the caller's runtime context.
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|e| anyhow::anyhow!("keyboard reader needs a tokio runtime: {e}"))?;

        let handle =
            std::thread::Builder::new().name("hid-kbd-reader".to_string()).spawn(move || {
                let _runtime = runtime.enter();
                let mut buf = [0u8; 8];
                while !reader_stop.load(Ordering::Acquire) {
                    let result =
                        poll_fd(file_for_read.as_raw_fd(), libc::POLLIN, READER_POLL_INTERVAL)
                            .and_then(
                                |ready| if ready { file_for_read.read(&mut buf) } else { Ok(0) },
                            );
                    match result {
                        Ok(1) => {
                            let b = buf[0];
                            if b & !KEYBOARD_LED_VALID_MASKS != 0 {
                                trace!("ignored invalid LED bits: {:02x}", b);
                                continue;
                            }
                            let new_state = parse_keyboard_state(b);
                            let mut changed = false;
                            {
                                let mut guard = state_ref.write();
                                if *guard != new_state {
                                    *guard = new_state;
                                    changed = true;
                                }
                            }
                            if changed && let Some(cb) = &on_change {
                                cb(new_state);
                            }
                        }
                        Ok(n) => trace!("read from keyboard hid: n={}", n),
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                            ) => {}
                        Err(e) => {
                            warn!("keyboard reader error: {}", e);
                            for _ in 0..10 {
                                if reader_stop.load(Ordering::Acquire) {
                                    break;
                                }
                                std::thread::sleep(READER_POLL_INTERVAL);
                            }
                        }
                    }
                }
                trace!("keyboard reader stopped");
            })?;

        *reader = Some((stop, handle));
        Ok(())
    }

    fn queues(&self) -> [&ReportQueue; 3] {
        [&self.keyboard, &self.abs_mouse, &self.rel_mouse]
    }

    /// Stops the LED reader and closes every gadget fd, and drops input reports until
    /// `resume_io`. Must run before the UDC is unbound or rebound: the 6.1 f_hid
    /// re-initialises its wait queues on bind, and a task still waiting on the old
    /// queue corrupts the list when it wakes (kernel BUG in `f_hidg_read`, or in
    /// `remove_wait_queue`/`cd_forget` once the fd is polled or closed). The kernel
    /// rebinds the gadget by itself when the Type-C port switches roles on a host
    /// detach, so the USB state poller calls this whenever the link goes down.
    /// Idempotent.
    pub fn suspend_io(&self) {
        let _transition = self.io_transition.lock();
        self.io_suspended.store(true, Ordering::Release);
        if let Some((stop, handle)) = self.keyboard_reader.lock().take() {
            stop.store(true, Ordering::Release);
            if handle.join().is_err() {
                warn!("keyboard reader thread panicked");
            }
        }
        // The writers own the fds and the suspended state: a report queued by another
        // thread right now can not reopen a file behind the close.
        for ack in self.queues().map(ReportQueue::suspend).into_iter().flatten() {
            if ack.recv_timeout(Duration::from_secs(10)).is_err() {
                warn!("HID writer did not close its file in time");
            }
        }
        info!("HID I/O suspended");
    }

    /// Reopens the LED reader and lets input reports through again after `suspend_io`.
    /// Idempotent.
    pub fn resume_io(&self) -> anyhow::Result<()> {
        let _transition = self.io_transition.lock();
        // After a UDC bind the /dev/hidgN nodes are recreated by mdev a moment later.
        let deadline = Instant::now() + HIDG_NODE_WAIT;
        while !Path::new(&self.keyboard.path).exists() && Instant::now() < deadline {
            std::thread::sleep(READER_POLL_INTERVAL);
        }
        for queue in self.queues() {
            queue.resume()?;
        }
        self.io_suspended.store(false, Ordering::Release);
        let was_running = self.keyboard_reader.lock().is_some();
        self.open_keyboard_hid_file()?;
        if !was_running {
            info!("HID I/O resumed");
        }
        Ok(())
    }

    /// Whether input can reach a host: false while the USB link is down.
    pub fn is_connected(&self) -> bool {
        !self.io_suspended.load(Ordering::Acquire)
    }

    /// Keyboard reports lost since startup because the host did not take them.
    pub fn dropped_keyboard_reports(&self) -> u64 {
        self.keyboard.held.dropped.load(Ordering::Acquire)
    }

    pub fn keyboard_report(&self, modifier: u8, keys: &[u8]) -> anyhow::Result<()> {
        let mut state = KeysDownState { modifier, ..Default::default() };
        for (slot, k) in state.keys.iter_mut().zip(keys) {
            *slot = *k;
        }
        self.reset_user_input_time();
        self.keyboard.send(|held| {
            *held = Report::keyboard(state);
            *held
        })
    }

    pub fn keypress_report(&self, key: u8, press: bool) -> anyhow::Result<()> {
        self.reset_user_input_time();
        self.keyboard.send(|held| {
            let mut state = held.keys_down();
            apply_keypress(&mut state, key, press);
            *held = Report::keyboard(state);
            *held
        })
    }

    pub fn get_keys_down_state(&self) -> KeysDownState {
        self.keyboard.held.report.lock().keys_down()
    }

    pub fn abs_mouse_report(&self, x: i32, y: i32, buttons: u8) -> anyhow::Result<()> {
        self.reset_user_input_time();
        self.abs_mouse.send(|held| {
            *held = Report::abs_pointer(x, y, buttons);
            *held
        })
    }

    pub fn abs_mouse_wheel_report(&self, wheel_y: i8) -> anyhow::Result<()> {
        if wheel_y == 0 {
            return Ok(());
        }
        self.reset_user_input_time();
        self.abs_mouse.send(|_| Report::new([REPORT_ID_ABS_WHEEL, wheel_y as u8]))
    }

    pub fn rel_mouse_report(&self, dx: i8, dy: i8, buttons: u8) -> anyhow::Result<()> {
        self.reset_user_input_time();
        self.rel_mouse.send(|held| {
            *held = Report::rel_pointer(0, 0, buttons);
            Report::rel_pointer(dx, dy, buttons)
        })
    }

    /// Moves the relative mouse without counting as user input and without
    /// touching its buttons.
    pub fn jiggle(&self, dx: i8, dy: i8) -> anyhow::Result<()> {
        self.rel_mouse.send(|held| Report::rel_pointer(dx, dy, held.bytes[0]))
    }

    pub fn release_keys(&self) -> anyhow::Result<()> {
        self.keyboard.release()
    }

    pub fn release_mouse_buttons(&self) -> anyhow::Result<()> {
        self.abs_mouse.release()?;
        self.rel_mouse.release()
    }

    pub fn get_last_user_input_time(&self) -> Instant {
        *self.last_user_input.lock()
    }

    fn reset_user_input_time(&self) {
        *self.last_user_input.lock() = Instant::now();
    }
}
