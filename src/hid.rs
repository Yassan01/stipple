//! Thin layer over hidapi: groups HID collections into physical devices and
//! gives each protocol driver a `Link` (one write handle, one blocking reader
//! thread per input collection, all feeding one queue).

use hidapi::{HidApi, HidDevice};
use std::ffi::CString;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct Iface {
    pub path: CString,
    pub usage_page: u16,
    pub usage: u16,
    pub interface: i32,
}

#[derive(Clone, Debug)]
pub struct PhysDev {
    pub vid: u16,
    pub pid: u16,
    pub serial: String,
    pub product: String,
    pub manufacturer: String,
    pub release: u16,
    pub ifaces: Vec<Iface>,
}

impl PhysDev {
    /// Stable key for config files: VID:PID plus serial when the device has one.
    pub fn key(&self) -> String {
        if self.serial.is_empty() {
            format!("{:04X}:{:04X}", self.vid, self.pid)
        } else {
            format!("{:04X}:{:04X}:{}", self.vid, self.pid, self.serial)
        }
    }
    pub fn find(&self, page: u16, usage: u16) -> Option<&Iface> {
        self.ifaces.iter().find(|i| i.usage_page == page && i.usage == usage)
    }
    pub fn has_page(&self, page: u16) -> bool {
        self.ifaces.iter().any(|i| i.usage_page == page)
    }
    pub fn has_usage(&self, page: u16, usage: u16) -> bool {
        self.find(page, usage).is_some()
    }
}

pub fn enumerate(api: &mut HidApi) -> Vec<PhysDev> {
    let _ = api.reset_devices();
    let _ = api.add_devices(0, 0);
    let mut out: Vec<PhysDev> = Vec::new();
    for d in api.device_list() {
        let serial = d.serial_number().unwrap_or("").trim().to_string();
        let iface = Iface {
            path: d.path().to_owned(),
            usage_page: d.usage_page(),
            usage: d.usage(),
            interface: d.interface_number(),
        };
        if let Some(p) = out
            .iter_mut()
            .find(|p| p.vid == d.vendor_id() && p.pid == d.product_id() && p.serial == serial)
        {
            if p.product.is_empty() {
                p.product = d.product_string().unwrap_or("").trim().to_string();
            }
            p.ifaces.push(iface);
        } else {
            out.push(PhysDev {
                vid: d.vendor_id(),
                pid: d.product_id(),
                serial,
                product: d.product_string().unwrap_or("").trim().to_string(),
                manufacturer: d.manufacturer_string().unwrap_or("").trim().to_string(),
                release: d.release_number(),
                ifaces: vec![iface],
            });
        }
    }
    out.sort_by_key(|p| (p.vid, p.pid));
    out
}

/// Wakes the device manager when any reader thread receives a report.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

pub struct Link {
    w: Writer,
    rx: Receiver<Vec<u8>>,
    stop: Arc<AtomicBool>,
    stash: std::cell::RefCell<Vec<Vec<u8>>>,
    pub dead: std::cell::Cell<bool>,
    rec: Option<crate::replay::Recorder>,
}

enum Writer {
    Hid(HidDevice),
    /// answers from a recording instead of a device (tests)
    Replay(std::cell::RefCell<crate::replay::Replay>, Sender<Vec<u8>>),
}

impl Link {
    /// `write_path` is the collection we send on; `read_paths` are all the
    /// collections whose input reports we want (they may include write_path).
    pub fn open(api: &HidApi, write_path: &CString, read_paths: &[CString], waker: Option<Waker>) -> Option<Link> {
        let w = api.open_path(write_path).ok()?;
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let mut any = false;
        for p in read_paths {
            if let Ok(r) = api.open_path(p) {
                spawn_reader(r, tx.clone(), stop.clone(), waker.clone());
                any = true;
            }
        }
        if !any {
            return None;
        }
        Some(Link { w: Writer::Hid(w), rx, stop, stash: Default::default(), dead: Default::default(), rec: None })
    }

    /// A link that answers from a recording (see `replay`).
    pub fn replay(r: crate::replay::Replay) -> Link {
        let (tx, rx) = mpsc::channel();
        Link { w: Writer::Replay(std::cell::RefCell::new(r), tx), rx, stop: Default::default(), stash: Default::default(), dead: Default::default(), rec: None }
    }

    /// With `--record`, save this link's traffic as `name` in the recording folder.
    pub fn recording(mut self, name: &str) -> Link {
        self.rec = crate::replay::Recorder::start(name);
        self
    }


    /// Blank bytes `range` of the last report received in the recording
    /// (identifiers that shouldn't end up in a shared file).
    pub fn redact_last(&self, range: std::ops::Range<usize>) {
        if let Some(r) = &self.rec {
            r.redact_last(range);
        }
    }

    pub fn write(&self, data: &[u8]) -> bool {
        if let Some(r) = &self.rec {
            r.sent(data);
        }
        let ok = match &self.w {
            Writer::Hid(w) => w.write(data).is_ok(),
            Writer::Replay(r, tx) => {
                for a in r.borrow_mut().answer(data) {
                    let _ = tx.send(a);
                }
                true
            }
        };
        if !ok {
            self.dead.set(true);
        }
        ok
    }

    fn replaying(&self) -> bool {
        matches!(self.w, Writer::Replay(..))
    }

    fn got(&self, r: &[u8]) {
        if let Some(rec) = &self.rec {
            rec.received(r);
        }
    }
    /// Waits for a report accepted by `want`. Reports it rejects are kept for
    /// `take_unsolicited`.
    pub fn wait<F: Fn(&[u8]) -> bool>(&self, timeout: Duration, want: F) -> Option<Vec<u8>> {
        let end = Instant::now() + timeout;
        loop {
            // a recording has answered everything it will at the write
            let left = if self.replaying() { Duration::ZERO } else { end.saturating_duration_since(Instant::now()) };
            match self.rx.recv_timeout(left) {
                Ok(r) => {
                    self.got(&r);
                    if want(&r) {
                        return Some(r);
                    }
                    let mut s = self.stash.borrow_mut();
                    if s.len() < 64 {
                        s.push(r);
                    }
                }
                Err(RecvTimeoutError::Timeout) => return None,
                Err(RecvTimeoutError::Disconnected) => {
                    self.dead.set(true);
                    return None;
                }
            }
        }
    }

    /// Everything that arrived without being asked for.
    pub fn take_unsolicited(&self) -> Vec<Vec<u8>> {
        let mut v = std::mem::take(&mut *self.stash.borrow_mut());
        loop {
            match self.rx.try_recv() {
                Ok(r) => {
                    self.got(&r);
                    v.push(r)
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.dead.set(true);
                    break;
                }
            }
        }
        v
    }

    pub fn flush(&self) {
        let _ = self.take_unsolicited();
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn spawn_reader(r: HidDevice, tx: Sender<Vec<u8>>, stop: Arc<AtomicBool>, waker: Option<Waker>) {
    let _ = std::thread::Builder::new()
        .name("hid-read".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            let mut buf = [0u8; 64];
            // A long timeout only so the thread notices `stop`; reads are
            // event driven, so an idle device costs nothing.
            while !stop.load(Ordering::Relaxed) {
                match r.read_timeout(&mut buf, 4000) {
                    Ok(0) => continue,
                    Ok(n) => {
                        if tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                        if let Some(w) = &waker {
                            w();
                        }
                    }
                    Err(_) => break,
                }
            }
        });
}
