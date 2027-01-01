//! Navigation bridge, preloaded into the stock CarPlay service (`jciCARPLAY`).
//!
//! The stock service never asks the iPhone for route guidance and leaves the two route guidance
//! slots of its device manager callback table empty. This library defines three device manager
//! client calls the service makes and passes each on to the real function:
//!
//! - `eDevMgrRegisterMirroringCallback`: fills the route guidance and maneuver slots of the table
//!   when they are empty.
//! - `eDevMgrOpenDevice`: remembers the opened device; a background thread then asks the phone
//!   for route guidance every 5 s until the first guidance update arrives.
//! - `eDevMgrCloseDevice`: forgets the device and tells the daemon to clear the HUD.
//!
//! The callbacks copy each update and send it as one datagram to the `carplay-hud` daemon,
//! without blocking. Nothing else in the process changes.
//!
//! Package `cmu-re-carplay-fix` preloads a library into the same service, and only one
//! `LD_PRELOAD` value takes effect: each of the two libraries loads the other one when it is
//! installed.
//!
//! The library runs inside a stock process whose failure resets the head unit, so it must never
//! panic, block the caller or allocate: every buffer is fixed, every pointer is checked, every
//! error is ignored. It links no Rust runtime and takes everything it calls from the process's
//! own C library.

#![no_std]

use core::ffi::{c_char, c_int, c_uint, c_void};
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};

/// Entries of the mirroring callback table, copied by the callee.
const SLOTS: usize = 13;
const GUIDANCE_SLOT: usize = 8;
const MANEUVER_SLOT: usize = 9;
/// Payload sizes of the route guidance (message 0x8058) and maneuver (0x8059) updates.
const GUIDANCE_LEN: usize = 0x640;
const MANEUVER_LEN: usize = 0x32c;
/// Datagram kinds; the update kinds are the device manager message ids.
const KIND_GUIDANCE: u32 = 0x8058;
const KIND_MANEUVER: u32 = 0x8059;
const KIND_CLOSED: u32 = 1;
/// Route guidance display component declared by the device manager (`NaviCompId`).
const COMPONENT: usize = 0x5555;
/// Seconds between requests for route guidance until the phone answers.
const RETRY_S: c_uint = 5;
/// Abstract unix socket of the daemon (leading NUL, no file).
const DAEMON: &[u8] = b"\0cmu-re-carplay-hud";

const AF_UNIX: u16 = 1;
const SOCK_DGRAM: c_int = 2;
const SOCK_NONBLOCK: c_int = 0o4000;
const SOCK_CLOEXEC: c_int = 0o2000000;
const MSG_DONTWAIT: c_int = 0x40;
const MSG_NOSIGNAL: c_int = 0x4000;
const RTLD_NOW: c_int = 2;
const RTLD_GLOBAL: c_int = 0x100;

#[link(name = "pthread")]
extern "C" {
    fn pthread_create(
        thread: *mut usize,
        attr: *const c_void,
        start: extern "C" fn(*mut c_void) -> *mut c_void,
        arg: *mut c_void,
    ) -> c_int;
}

extern "C" {
    fn dlopen(file: *const c_char, mode: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    fn dlerror() -> *mut c_char;
    fn sleep(seconds: c_uint) -> c_uint;
    fn socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int;
    fn sendto(
        fd: c_int,
        buf: *const u8,
        len: usize,
        flags: c_int,
        addr: *const u8,
        addrlen: u32,
    ) -> isize;
}

const FIX_LIB: &core::ffi::CStr =
    c"/data_persist/cmu-re/pkg/cmu-re-carplay-fix/lib/libcarplay-start-fix.so";

/// Runs when the library is loaded. Global: the calls of the CarPlay library, loaded later, are
/// looked up there first.
#[used]
#[link_section = ".init_array"]
static LOAD_FIX: extern "C" fn() = load_fix;

extern "C" fn load_fix() {
    unsafe {
        if dlopen(FIX_LIB.as_ptr(), RTLD_NOW | RTLD_GLOBAL).is_null() {
            dlerror(); // not installed: leave no error for the program
        }
    }
}

type DeviceCall = unsafe extern "C" fn(usize, usize) -> c_int;
type Register = unsafe extern "C" fn(usize, *const usize, usize) -> c_int;
type Start = unsafe extern "C" fn(usize, usize, usize) -> c_int;
type Callback = unsafe extern "C" fn(usize, usize, usize, *const u8);

/// Real functions, resolved once: open, close, register, start.
static REAL: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
const NAMES: [&core::ffi::CStr; 4] = [
    c"eDevMgrOpenDevice",
    c"eDevMgrCloseDevice",
    c"eDevMgrRegisterMirroringCallback",
    c"eDevMgriPodStartNaviRouteGuidenceUpdates",
];
/// The stock table with the route guidance slots filled; the callee copies it.
static TABLE: [AtomicUsize; SLOTS] = [const { AtomicUsize::new(0) }; SLOTS];
/// Stock callbacks of the two slots, called first when the stock service set them.
static STOCK_GUIDANCE: AtomicUsize = AtomicUsize::new(0);
static STOCK_MANEUVER: AtomicUsize = AtomicUsize::new(0);
/// The opened device and its application handle; 0 when none.
static APP: AtomicUsize = AtomicUsize::new(0);
static DEV: AtomicUsize = AtomicUsize::new(0);
/// A guidance update arrived for the current device: stop asking.
static ANSWERED: AtomicBool = AtomicBool::new(false);
static WORKER: AtomicBool = AtomicBool::new(false);
static FD: AtomicI32 = AtomicI32::new(-1);

/// The real function `i` of `NAMES`. Its library is a dependency of the stock service, so
/// opening it by name returns the copy already loaded.
unsafe fn real(i: usize) -> usize {
    let mut f = REAL[i].load(Ordering::Relaxed);
    if f == 0 {
        let lib = dlopen(c"libdevmgr_interface.so".as_ptr(), RTLD_NOW);
        if lib.is_null() {
            return 0;
        }
        f = dlsym(lib, NAMES[i].as_ptr()) as usize;
        let own = [
            eDevMgrOpenDevice as *const () as usize,
            eDevMgrCloseDevice as *const () as usize,
            eDevMgrRegisterMirroringCallback as *const () as usize,
        ];
        if own.contains(&f) {
            return 0;
        }
        REAL[i].store(f, Ordering::Relaxed);
    }
    f
}

/// Result when the real function is missing: the device manager's "wrong parameters".
const NO_REAL: c_int = 0x47;

/// # Safety
/// Called by the stock service with the arguments of the real function.
#[no_mangle]
pub unsafe extern "C" fn eDevMgrOpenDevice(app: usize, dev: usize) -> c_int {
    let f = real(0);
    if f == 0 {
        return NO_REAL;
    }
    let r = core::mem::transmute::<usize, DeviceCall>(f)(app, dev);
    if app != 0 && dev != 0 {
        ANSWERED.store(false, Ordering::Relaxed);
        APP.store(app, Ordering::Relaxed);
        DEV.store(dev, Ordering::Relaxed);
        if FD.load(Ordering::Relaxed) < 0 {
            let fd = socket(
                AF_UNIX as c_int,
                SOCK_DGRAM | SOCK_NONBLOCK | SOCK_CLOEXEC,
                0,
            );
            FD.store(fd, Ordering::Relaxed);
        }
        if !WORKER.swap(true, Ordering::Relaxed) {
            let mut t = 0usize;
            if pthread_create(&mut t, core::ptr::null(), ask, core::ptr::null_mut()) != 0 {
                WORKER.store(false, Ordering::Relaxed);
            }
        }
    }
    r
}

/// # Safety
/// Called by the stock service with the arguments of the real function.
#[no_mangle]
pub unsafe extern "C" fn eDevMgrCloseDevice(app: usize, dev: usize) -> c_int {
    if dev != 0
        && DEV
            .compare_exchange(dev, 0, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        send(KIND_CLOSED, core::ptr::null(), 0);
    }
    let f = real(1);
    if f == 0 {
        return NO_REAL;
    }
    core::mem::transmute::<usize, DeviceCall>(f)(app, dev)
}

/// # Safety
/// Called by the stock service with the arguments of the real function.
#[no_mangle]
pub unsafe extern "C" fn eDevMgrRegisterMirroringCallback(
    app: usize,
    table: *const usize,
    data: usize,
) -> c_int {
    let f = real(2);
    if f == 0 {
        return NO_REAL;
    }
    let register = core::mem::transmute::<usize, Register>(f);
    if table.is_null() {
        return register(app, table, data);
    }
    let mut copy = [0usize; SLOTS];
    core::ptr::copy_nonoverlapping(table, copy.as_mut_ptr(), SLOTS);
    STOCK_GUIDANCE.store(copy[GUIDANCE_SLOT], Ordering::Relaxed);
    STOCK_MANEUVER.store(copy[MANEUVER_SLOT], Ordering::Relaxed);
    copy[GUIDANCE_SLOT] = on_guidance as *const () as usize;
    copy[MANEUVER_SLOT] = on_maneuver as *const () as usize;
    for (slot, v) in TABLE.iter().zip(copy) {
        slot.store(v, Ordering::Relaxed);
    }
    register(app, TABLE.as_ptr() as *const usize, data)
}

/// Background thread: asks the phone for route guidance until it answers. The call takes the
/// device's lock in the device manager library, so it is safe beside the service's own calls;
/// a request for a device that was closed meanwhile is refused by the library.
extern "C" fn ask(_: *mut c_void) -> *mut c_void {
    loop {
        unsafe {
            sleep(RETRY_S);
            let (app, dev) = (APP.load(Ordering::Relaxed), DEV.load(Ordering::Relaxed));
            let f = real(3);
            if dev != 0 && f != 0 && !ANSWERED.load(Ordering::Relaxed) {
                core::mem::transmute::<usize, Start>(f)(app, dev, COMPONENT);
            }
        }
    }
}

unsafe extern "C" fn on_guidance(app: usize, dev: usize, data: usize, payload: *const u8) {
    chain(&STOCK_GUIDANCE, app, dev, data, payload);
    if dev == DEV.load(Ordering::Relaxed) {
        ANSWERED.store(true, Ordering::Relaxed);
    }
    send(KIND_GUIDANCE, payload, GUIDANCE_LEN);
}

unsafe extern "C" fn on_maneuver(app: usize, dev: usize, data: usize, payload: *const u8) {
    chain(&STOCK_MANEUVER, app, dev, data, payload);
    send(KIND_MANEUVER, payload, MANEUVER_LEN);
}

unsafe fn chain(stock: &AtomicUsize, app: usize, dev: usize, data: usize, payload: *const u8) {
    let f = stock.load(Ordering::Relaxed);
    if f != 0 {
        core::mem::transmute::<usize, Callback>(f)(app, dev, data, payload);
    }
}

/// One datagram: the kind as a little-endian word, then `len` bytes of `payload`. A full or
/// missing daemon socket drops it.
unsafe fn send(kind: u32, payload: *const u8, len: usize) {
    let fd = FD.load(Ordering::Relaxed);
    if fd < 0 || (payload.is_null() && len != 0) {
        return;
    }
    let mut buf = [0u8; 4 + GUIDANCE_LEN];
    let len = if len < GUIDANCE_LEN {
        len
    } else {
        GUIDANCE_LEN
    };
    buf[..4].copy_from_slice(&kind.to_le_bytes());
    if len != 0 {
        core::ptr::copy_nonoverlapping(payload, buf.as_mut_ptr().add(4), len);
    }
    let mut addr = [0u8; 2 + 20];
    addr[0..2].copy_from_slice(&AF_UNIX.to_ne_bytes());
    addr[2..2 + DAEMON.len()].copy_from_slice(DAEMON);
    sendto(
        fd,
        buf.as_ptr(),
        4 + len,
        MSG_DONTWAIT | MSG_NOSIGNAL,
        addr.as_ptr(),
        (2 + DAEMON.len()) as u32,
    );
}

// Unreachable: no code above can panic (fixed bounds only). Kept for the no_std build.
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
