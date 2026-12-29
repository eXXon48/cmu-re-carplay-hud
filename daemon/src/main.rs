//! carplay-hud: shows CarPlay turn-by-turn guidance on the head-up display.
//!
//! Receives the route guidance updates the bridge in the stock CarPlay service forwards, and
//! sends the maneuver, distance and street to the vehicle bus service as one-way D-Bus calls.
//! Follows the stock CarPlay service's turn-by-turn owner and session signals on the HMI bus.
//! Clears the HUD at start, when the route ends, when another source gives directions, when the
//! phone or the session goes away and when the car drives on without news from the phone.

use std::io::{ErrorKind, Read, Write};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{SocketAddr, UnixDatagram, UnixStream};
use std::time::{Duration, Instant};

use carplay_hud::{
    decode, display_msg, next_signal, street_msg, Guidance, Maneuver, Msg, Route, Signal, State,
    Update, CARPLAY_MATCH, SPEED_MATCH,
};

const BRIDGE: &[u8] = b"cmu-re-carplay-hud";
const SERVICE_BUS: &str = "/tmp/dbus_service_socket";
const HMI_BUS: &str = "/tmp/dbus_hmi_socket";
/// The shown maneuver and street are repeated this often while guidance is on.
const REPEAT: Duration = Duration::from_millis(500);
/// A missing bus is retried this often.
const RETRY: Duration = Duration::from_secs(10);

/// A bus connection, opened on demand and retried every `RETRY`.
#[derive(Default)]
struct Bus {
    path: &'static str,
    s: Option<UnixStream>,
    last_try: Option<Instant>,
    serial: u32,
}

impl Bus {
    fn new(path: &'static str) -> Bus {
        Bus {
            path,
            ..Bus::default()
        }
    }

    fn next(&mut self) -> u32 {
        self.serial = self.serial.wrapping_add(1).max(1);
        self.serial
    }

    /// Connected; `true` on the call that just connected.
    fn connect(&mut self) -> Option<bool> {
        if self.s.is_some() {
            return Some(false);
        }
        if self.last_try.is_some_and(|t| t.elapsed() < RETRY) {
            return None;
        }
        self.last_try = Some(Instant::now());
        match open_bus(self.path) {
            Ok(s) => {
                self.s = Some(s);
                self.serial = 0;
                let hello = self.call("org.freedesktop.DBus", "Hello", "", None);
                self.write(&hello).then_some(true)
            }
            Err(e) => {
                eprintln!("carplay-hud: bus {}: {e}", self.path);
                None
            }
        }
    }

    /// A call to the bus daemon itself, with an optional string argument.
    fn call(&mut self, dest: &str, member: &str, sig: &str, arg: Option<&str>) -> Vec<u8> {
        let mut m = Msg::call(
            self.next(),
            dest,
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            member,
            sig,
            0,
        );
        if let Some(a) = arg {
            m.str(a);
        }
        m.bytes()
    }

    /// Writes one message. A failed write drops the connection.
    fn write(&mut self, m: &[u8]) -> bool {
        let Some(s) = self.s.as_mut() else {
            return false;
        };
        if s.write_all(m).is_ok() {
            return true;
        }
        eprintln!("carplay-hud: bus {} write failed, reconnecting", self.path);
        self.s = None;
        false
    }

    /// Appends what has arrived to `buf`; a closed or failed connection is dropped.
    fn read(&mut self, buf: &mut Vec<u8>) {
        let Some(s) = self.s.as_mut() else {
            return;
        };
        let mut chunk = [0u8; 4096];
        loop {
            match s.read(&mut chunk) {
                Ok(0) => break self.s = None,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => break self.s = None,
            }
        }
    }
}

/// The service bus and what was last sent over it.
struct Link {
    bus: Bus,
    /// Bytes read from the bus and not parsed yet.
    inbox: Vec<u8>,
    sync: u8,
    sent: Option<Guidance>,
    sent_at: Option<Instant>,
}

impl Link {
    /// Sends `want` when it differs from what was sent last. The first send after connecting
    /// always goes out, so a frame left on the HUD by an earlier run is cleared.
    fn update(&mut self, want: &Guidance) {
        if self.bus.connect() == Some(true) {
            self.sent = None;
            self.inbox.clear();
            let add = self
                .bus
                .call("org.freedesktop.DBus", "AddMatch", "s", Some(SPEED_MATCH));
            self.bus.write(&add);
        }
        if self.bus.s.is_none() || self.sent.as_ref() == Some(want) {
            return;
        }
        let old = self.sent.clone().unwrap_or_default();
        if want.icon != old.icon || want.street != old.street {
            self.sync ^= 1;
        }
        self.send(want, self.sent.is_none() || want.street != old.street);
    }

    /// Repeats a shown maneuver and its street every `REPEAT`.
    fn refresh(&mut self) {
        if let (Some(g), Some(at)) = (&self.sent, self.sent_at) {
            if g.icon != 0 && at.elapsed() >= REPEAT {
                let g = g.clone();
                self.send(&g, true);
            }
        }
    }

    /// The newest vehicle speed that came in since the last call.
    fn speed(&mut self) -> Option<u32> {
        self.bus.read(&mut self.inbox);
        let mut speed = None;
        while let Some((n, sig)) = next_signal(&self.inbox) {
            if let Some(Signal::Speed(v)) = sig {
                speed = Some(v);
            }
            self.inbox.drain(..n);
        }
        speed
    }

    fn send(&mut self, g: &Guidance, street: bool) {
        let m = display_msg(self.bus.next(), g, self.sync);
        let mut ok = self.bus.write(&m);
        if ok && g.icon != 0 && street {
            let m = street_msg(self.bus.next(), &g.street, self.sync);
            ok = self.bus.write(&m);
        }
        if ok {
            self.sent = Some(g.clone());
            self.sent_at = Some(Instant::now());
        } else {
            self.sent = None;
        }
    }
}

/// Connects and authenticates (EXTERNAL, own uid) to a bus; non-blocking afterwards.
fn open_bus(path: &str) -> std::io::Result<UnixStream> {
    let mut s = UnixStream::connect(path)?;
    s.set_read_timeout(Some(Duration::from_secs(1)))?;
    s.set_write_timeout(Some(Duration::from_secs(1)))?;
    let uid = std::fs::metadata("/proc/self")?.uid().to_string();
    let hex: String = uid.bytes().map(|b| format!("{b:02x}")).collect();
    s.write_all(b"\0")?;
    s.write_all(format!("AUTH EXTERNAL {hex}\r\n").as_bytes())?;
    let mut line = [0u8; 128];
    let n = s.read(&mut line)?;
    if !line[..n].starts_with(b"OK") {
        return Err(std::io::Error::other("authentication refused"));
    }
    s.write_all(b"BEGIN\r\n")?;
    s.set_nonblocking(true)?;
    Ok(s)
}

/// `--demo`: plays a short canned route through the same state and sender, then clears the
/// HUD. Needs no phone and no bridge; checks the bus path on a bench unit or in a HUD car.
fn demo(link: &mut Link) {
    let mut state = State::default();
    let route = [
        (2, "Main St", 0),
        (1, "Oak Ave", 0),
        (28, "Ring Rd", 90),
        (9, "A1", 0),
        (12, "", 0),
    ];
    for (i, &(kind, road, angle)) in route.iter().enumerate() {
        let index = i as u16;
        state.apply(Update::Maneuver(Maneuver {
            index,
            kind,
            road: road.into(),
            angle,
            ..Maneuver::default()
        }));
        for metres in (0..=300).rev().step_by(100) {
            let shown = metres.to_string();
            state.apply(Update::Route(Route {
                state: 1,
                metres,
                shown,
                unit: 2,
                upcoming: vec![index],
            }));
            for _ in 0..10 {
                link.update(&state.want());
                link.refresh();
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    state.apply(Update::Closed);
    link.update(&state.want());
}

fn main() -> std::io::Result<()> {
    let mut link = Link {
        bus: Bus::new(SERVICE_BUS),
        inbox: Vec::new(),
        sync: 0,
        sent: None,
        sent_at: None,
    };
    if std::env::args().nth(1).as_deref() == Some("--demo") {
        demo(&mut link);
        return Ok(());
    }
    let sock = UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(BRIDGE)?)?;
    sock.set_read_timeout(Some(Duration::from_millis(100)))?;
    let mut state = State::default();
    let (mut hmi, mut stream) = (Bus::new(HMI_BUS), Vec::new());
    let mut buf = [0u8; 2048];
    let mut last = Instant::now();
    loop {
        let got = sock.recv(&mut buf);
        let now = Instant::now();
        if let Some(v) = link.speed() {
            state.age.speed(v);
        }
        state.age.tick(now - last);
        last = now;
        if let Some(u) = got.ok().and_then(|n| decode(&buf[..n])) {
            state.apply(u);
        }
        if hmi.connect() == Some(true) {
            stream.clear();
            let add = hmi.call("org.freedesktop.DBus", "AddMatch", "s", Some(CARPLAY_MATCH));
            hmi.write(&add);
        }
        hmi.read(&mut stream);
        while let Some((n, sig)) = next_signal(&stream) {
            match sig {
                Some(Signal::Owner(o)) => state.owner(o),
                Some(Signal::SessionEnd) => state.apply(Update::Closed),
                Some(Signal::Speed(_)) | None => {}
            }
            stream.drain(..n);
        }
        link.update(&state.want());
        link.refresh();
    }
}
