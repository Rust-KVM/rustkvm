use std::ffi::CString;
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use rustkvm::hardware::usb::Hid;

const PIPE_BYTES: usize = 4096;
const NO_KEYS: [u8; 8] = [0; 8];

/// Stands in for one interrupt endpoint: a full pipe is a host that does not poll.
struct Endpoint(File);

impl Endpoint {
    fn create(path: &Path) -> Self {
        let c_path = CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: c_path is a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        let file = File::options()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
            .unwrap();
        // SAFETY: the fd is an open pipe owned by `file`.
        let size = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETPIPE_SZ, PIPE_BYTES) };
        assert_eq!(size, PIPE_BYTES as i32);
        Self(file)
    }

    fn stop_polling(&mut self) {
        self.0.write_all(&[0xFF; PIPE_BYTES]).unwrap();
    }

    fn resume_polling(&mut self) {
        self.0.read_exact(&mut [0u8; PIPE_BYTES]).unwrap();
    }

    fn next_report<const N: usize>(&mut self, within: Duration) -> Option<[u8; N]> {
        let deadline = Instant::now() + within;
        let mut report = [0u8; N];
        loop {
            match self.0.read(&mut report) {
                Ok(n) => {
                    assert_eq!(n, N);
                    return Some(report);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) => panic!("{e}"),
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

struct Host {
    dir: tempfile::TempDir,
    hid: Hid,
    keyboard: Endpoint,
    abs_mouse: Endpoint,
    rel_mouse: Endpoint,
}

impl Host {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        let keyboard = Endpoint::create(&path("hidg0"));
        let abs_mouse = Endpoint::create(&path("hidg1"));
        let rel_mouse = Endpoint::create(&path("hidg2"));
        let node = |name: &str| path(name).to_string_lossy().into_owned();
        let hid = Hid::new(node("hidg0"), node("hidg1"), node("hidg2")).unwrap();
        Self { hid, keyboard, abs_mouse, rel_mouse, dir }
    }

    fn open_files(&self) -> usize {
        std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(|fd| std::fs::read_link(fd.unwrap().path()).ok())
            .filter(|target| target.starts_with(self.dir.path()))
            .count()
    }
}

fn key(usage: u8) -> [u8; 8] {
    [0, 0, usage, 0, 0, 0, 0, 0]
}

const SOON: Duration = Duration::from_secs(2);

// A BIOS, boot loader or text console polls the keyboard and never the mice.
#[test]
fn a_host_that_ignores_the_mouse_still_gets_every_keystroke() {
    let mut host = Host::new();
    host.abs_mouse.stop_polling();
    for usage in 4..24 {
        for x in 0..20 {
            host.hid.abs_mouse_report(x, 0, 0).unwrap();
        }
        host.hid.keypress_report(usage, true).unwrap();
        host.hid.keypress_report(usage, false).unwrap();
        assert_eq!(host.keyboard.next_report(Duration::from_millis(90)), Some(key(usage)));
        assert_eq!(host.keyboard.next_report(Duration::from_millis(90)), Some(NO_KEYS));
    }
}

#[test]
fn a_release_the_host_missed_is_delivered_once_it_reads_again() {
    let mut host = Host::new();
    host.hid.keyboard_report(0, &[4]).unwrap();
    host.hid.abs_mouse_report(100, 200, 1).unwrap();
    assert_eq!(host.keyboard.next_report(SOON), Some(key(4)));
    assert_eq!(host.abs_mouse.next_report(SOON), Some([1, 1, 100, 0, 200, 0]));

    host.keyboard.stop_polling();
    host.abs_mouse.stop_polling();
    host.hid.keyboard_report(0, &[]).unwrap();
    host.hid.abs_mouse_report(101, 200, 0).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    assert!(host.hid.dropped_keyboard_reports() > 0);

    host.keyboard.resume_polling();
    host.abs_mouse.resume_polling();
    assert_eq!(host.keyboard.next_report(SOON), Some(NO_KEYS));
    assert_eq!(host.abs_mouse.next_report(SOON), Some([1, 0, 101, 0, 200, 0]));
    assert_eq!(host.keyboard.next_report::<8>(Duration::from_millis(500)), None);
}

#[test]
fn a_release_that_did_not_fit_the_queue_is_delivered() {
    let mut host = Host::new();
    host.keyboard.stop_polling();
    for _ in 0..200 {
        host.hid.keyboard_report(0, &[4]).unwrap();
    }
    host.hid.keyboard_report(0, &[]).unwrap();
    host.keyboard.resume_polling();

    let mut last = None;
    while let Some(report) = host.keyboard.next_report::<8>(Duration::from_millis(600)) {
        last = Some(report);
    }
    assert_eq!(last, Some(NO_KEYS));
}

// The kernel rebinds the gadget while the link is down, which must find no open file
// even when writes were failing at that moment.
#[tokio::test(flavor = "multi_thread")]
async fn suspending_a_stalled_host_closes_every_file_and_forgets_held_input() {
    let mut host = Host::new();
    let ours = host.open_files();
    host.hid.keyboard_report(2, &[4]).unwrap();
    host.hid.rel_mouse_report(1, 1, 1).unwrap();
    host.keyboard.next_report::<8>(SOON).unwrap();
    host.rel_mouse.next_report::<4>(SOON).unwrap();

    host.keyboard.stop_polling();
    host.rel_mouse.stop_polling();
    for _ in 0..30 {
        host.hid.keyboard_report(2, &[4]).unwrap();
        host.hid.rel_mouse_report(1, 1, 1).unwrap();
    }
    host.hid.suspend_io();
    assert!(!host.hid.is_connected());
    host.hid.rel_mouse_report(1, 1, 0).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(host.open_files(), ours);
    assert_eq!(host.hid.get_keys_down_state(), Default::default());

    host.keyboard.resume_polling();
    host.rel_mouse.resume_polling();
    host.hid.resume_io().unwrap();
    assert!(host.hid.is_connected());
    // The mouse, because the LED reader drains the keyboard pipe from here on.
    host.hid.rel_mouse_report(3, 4, 0).unwrap();
    assert_eq!(host.rel_mouse.next_report(SOON), Some([0, 3, 4, 0]));
    host.hid.suspend_io();
}

#[test]
fn releasing_held_input_sends_only_what_is_held() {
    let mut host = Host::new();
    host.hid.keyboard_report(1, &[4, 5]).unwrap();
    host.hid.abs_mouse_report(7, 9, 1).unwrap();
    host.keyboard.next_report::<8>(SOON).unwrap();
    host.abs_mouse.next_report::<6>(SOON).unwrap();

    for _ in 0..2 {
        host.hid.release_keys().unwrap();
        host.hid.release_mouse_buttons().unwrap();
    }
    assert_eq!(host.keyboard.next_report(SOON), Some(NO_KEYS));
    assert_eq!(host.abs_mouse.next_report(SOON), Some([1, 0, 7, 0, 9, 0]));
    let quiet = Duration::from_millis(100);
    assert_eq!(host.keyboard.next_report::<8>(quiet), None);
    assert_eq!(host.abs_mouse.next_report::<6>(quiet), None);
    assert_eq!(host.rel_mouse.next_report::<4>(quiet), None);
}

#[test]
fn a_seventh_key_does_not_lose_the_six_held_ones() {
    let host = Host::new();
    for usage in 4..11 {
        host.hid.keypress_report(usage, true).unwrap();
    }
    assert_eq!(host.hid.get_keys_down_state().keys, [4, 5, 6, 7, 8, 9]);
    for usage in 4..11 {
        host.hid.keypress_report(usage, false).unwrap();
    }
    assert_eq!(host.hid.get_keys_down_state(), Default::default());
}

#[test]
fn jiggling_keeps_buttons_and_is_not_user_input() {
    let mut host = Host::new();
    host.hid.rel_mouse_report(0, 0, 1).unwrap();
    let last_input = host.hid.get_last_user_input_time();
    host.hid.jiggle(2, -2).unwrap();
    assert_eq!(host.rel_mouse.next_report(SOON), Some([1, 0, 0, 0]));
    assert_eq!(host.rel_mouse.next_report(SOON), Some([1, 2, 0xFE, 0]));
    assert_eq!(host.hid.get_last_user_input_time(), last_input);
}
