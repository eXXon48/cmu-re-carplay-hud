//! CarPlay turn-by-turn guidance for the Mazda head-up display.
//!
//! The navigation bridge in the stock CarPlay service forwards the iPhone's route guidance and
//! maneuver updates as datagrams (see `decode`). This crate turns them into what the HUD shows: a
//! maneuver code, a distance and a street name, sent to the vehicle bus service
//! `com.jci.vbs.navi` as one-way D-Bus calls. Message layouts: research-vault
//! `6-vehicle/CarPlay Route Guidance`; HUD codes: `6-vehicle/Head-Up Display (HUD)`.

use std::collections::BTreeMap;
use std::time::Duration;

/// Speed limit value for "no limit shown". CarPlay sends none.
pub const NO_LIMIT: u16 = 0xFFFF;
/// The HUD shows at most this many characters of the street name.
pub const STREET_MAX: usize = 40;

/// A datagram from the bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    /// Route guidance update (message 0x8058).
    Route(Route),
    /// One maneuver of the route (message 0x8059).
    Maneuver(Maneuver),
    /// The stock service closed the phone.
    Closed,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Route {
    /// 0 no route, 1 route set, 2 arrived, 3 loading, 4 locating, 5 rerouting, 6 proceeding.
    pub state: u32,
    pub metres: u32,
    /// Distance to the next maneuver as the phone shows it, and its unit:
    /// 0 km, 1 mi, 2 m, 3 yd, 4 ft.
    pub shown: String,
    pub unit: u32,
    /// Indexes of the upcoming maneuvers, the next one first.
    pub upcoming: Vec<u16>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Maneuver {
    pub index: u16,
    /// iAP2 maneuver type.
    pub kind: u32,
    pub road: String,
    pub left_hand: bool,
    pub roundabout: bool,
    /// Exit angle in degrees: 0 straight, negative left, positive right.
    pub angle: i16,
}

/// A datagram: the kind as a little-endian word, then the update's payload (message offset
/// 0x1c onwards). Short or unknown datagrams decode to `None`.
pub fn decode(b: &[u8]) -> Option<Update> {
    let u16_at = |o: usize| {
        b.get(o + 4..o + 6)
            .map(|s| u16::from_le_bytes([s[0], s[1]]))
    };
    let u32_at = |o: usize| {
        b.get(o + 4..o + 8)
            .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    };
    // a string of at most 256 bytes at `o`, its length at `len`, cut at the first NUL
    let text = |o: usize, len: usize| -> Option<String> {
        let n = (u16_at(len)? as usize).min(256);
        let s = b.get(o + 4..o + 4 + n)?;
        let s = s.split(|&c| c == 0).next().unwrap_or_default();
        Some(String::from_utf8_lossy(s).into_owned())
    };
    let kind = b
        .get(..4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))?;
    match kind {
        0x8058 if b.len() >= 4 + 0x640 => {
            let count = u16_at(0x63a)?.min(255) as usize;
            Some(Update::Route(Route {
                state: u32_at(0x08)?,
                metres: u32_at(0x330)?,
                shown: text(0x334, 0x434)?,
                unit: u32_at(0x438)?,
                upcoming: (0..count).filter_map(|i| u16_at(0x43c + 2 * i)).collect(),
            }))
        }
        0x8059 if b.len() >= 4 + 0x32c => Some(Update::Maneuver(Maneuver {
            index: u16_at(0x06)?,
            kind: u32_at(0x10c)?,
            road: text(0x110, 0x210)?,
            left_hand: u32_at(0x320)? == 1,
            roundabout: u32_at(0x324)? == 1,
            angle: u16_at(0x32a)? as i16,
        })),
        1 => Some(Update::Closed),
        _ => None,
    }
}

/// Maneuver types with nothing to show (no turn, follow road, start route, start route with
/// U-turn): the display moves on to the next maneuver.
pub fn silent(kind: u32) -> bool {
    matches!(kind, 0 | 5 | 11 | 18)
}

/// HUD maneuver code of a maneuver.
pub fn icon(m: &Maneuver) -> u32 {
    let side = |rht, lht| if m.left_hand { lht } else { rht };
    match m.kind {
        _ if m.roundabout => roundabout(m.left_hand, m.angle),
        6 | 7 | 19 | 28..=46 => roundabout(m.left_hand, m.angle),
        1 | 20 => 2,            // left
        2 | 21 => 3,            // right
        47 => 11,               // sharp left
        48 => 9,                // sharp right
        49 => 4,                // slight left
        50 => 5,                // slight right
        13 | 52 => 15,          // keep left, change highway left: fork keep left
        14 | 53 => 14,          // keep right, change highway right: fork keep right
        4 | 26 => side(13, 10), // U-turn, on the side opposite the traffic
        8 => side(7, 30),       // off ramp: leave motorway on the traffic side
        22 => 30,               // highway off ramp left
        23 => 7,                // highway off ramp right
        9 => 6,                 // on ramp: enter motorway
        15..=17 => 18,          // ferry
        10 | 12 | 27 => 8,      // destination
        24 => 33,               // destination on the left
        25 => 34,               // destination on the right
        _ => 1,                 // straight on, change highway, anything else
    }
}

/// Roundabout exit: one of 12 sections of 30 degrees counted in the driving direction from the
/// entry, 6 = straight on, 0 = back where the car came from. Right-hand traffic codes 37..48,
/// left-hand traffic 49, 60..50.
// ponytail: the exit angle is taken as seen from the entry (0 straight, positive right); the
// first exit of a right-hand traffic roundabout is a right turn. Unverified against a phone;
// swap the sign here if a HUD car shows mirrored arrows.
pub fn roundabout(left_hand: bool, angle: i16) -> u32 {
    let a = angle as i32;
    let travelled = if left_hand { 180 + a } else { 180 - a }.rem_euclid(360);
    let s = ((travelled + 15) / 30 % 12) as u32;
    match (left_hand, s) {
        (false, s) => 37 + s,
        (true, 0) => 49,
        (true, s) => 61 - s,
    }
}

/// Distance as the HUD takes it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Dist {
    /// Tenths of the unit.
    pub value: u16,
    /// 1 m, 2 mi, 3 km, 5 ft.
    pub unit: u8,
}

/// Tenths of a number as the phone writes it ("300", "1.2", "0,4").
fn tenths(s: &str) -> Option<u64> {
    let s = s.trim();
    let (int, frac) = s.split_once(['.', ',']).unwrap_or((s, ""));
    let digit = |c: Option<char>| c.map_or(Some(0), |c| c.to_digit(10).map(u64::from));
    if int.is_empty() || !int.bytes().all(|c| c.is_ascii_digit()) || int.len() > 9 {
        return None;
    }
    Some(int.parse::<u64>().ok()? * 10 + digit(frac.chars().next())?)
}

/// HUD distance from the phone's shown distance and unit (already rounded the way the phone
/// shows it), and whether the unit is imperial. Unreadable: metres from the raw distance.
pub fn dist(metres: u32, shown: &str, unit: u32) -> (Dist, bool) {
    let d = |value: u64, unit| Dist {
        value: value.min(u16::MAX as u64) as u16,
        unit,
    };
    match (tenths(shown), unit) {
        (Some(t), 0) => (d(t, 3), false),
        (Some(t), 1) => (d(t, 2), true),
        (Some(t), 2) => (d(t, 1), false),
        (Some(t), 3) => (d(t * 3, 5), true), // yards as feet
        (Some(t), 4) => (d(t, 5), true),
        _ if metres < 1000 => (d((metres as u64 + 5) / 10 * 100, 1), false),
        _ => (d((metres as u64 + 50) / 100, 3), false),
    }
}

/// The first `n` characters of `s`.
pub fn clip(s: &str, n: usize) -> &str {
    s.char_indices().nth(n).map_or(s, |(i, _)| &s[..i])
}

/// What the HUD shows. The default value is an empty HUD.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Guidance {
    pub icon: u32,
    pub dist: Dist,
    pub imperial: bool,
    pub street: String,
}

/// A speed older than this no longer counts.
const SPEED_VALID: Duration = Duration::from_secs(2);
/// Longest silence of the phone while the speed is known. Covers a phone that left without
/// saying so while the car stands.
const QUIET_STANDING: Duration = Duration::from_secs(300);
/// Longest silence of the phone while the speed is not known.
const QUIET_NO_SPEED: Duration = Duration::from_secs(60);

/// How old the phone's last guidance is. A phone is rightly silent while the car stands still, so
/// the distance driven since its last message counts first, and time only as a backstop.
#[derive(Debug, Clone, Copy, Default)]
pub struct Age {
    /// Metres driven since the phone's last guidance.
    driven: f64,
    quiet: Duration,
    /// Metres per second.
    speed: Option<f64>,
    speed_age: Duration,
}

impl Age {
    /// The phone sent guidance.
    pub fn reset(&mut self) {
        self.driven = 0.0;
        self.quiet = Duration::ZERO;
    }

    /// Vehicle speed as `CarSpeedResp` carries it: 10000 + km/h * 100. An implausible value
    /// (over 400 km/h) counts as unknown.
    pub fn speed(&mut self, raw: u32) {
        self.speed = (raw <= 50_000).then(|| raw.saturating_sub(10_000) as f64 / 360.0);
        self.speed_age = Duration::ZERO;
    }

    /// `dt` has passed.
    pub fn tick(&mut self, dt: Duration) {
        self.quiet += dt;
        self.speed_age += dt;
        if self.speed_age > SPEED_VALID {
            self.speed = None;
        }
        self.driven += self.speed.unwrap_or(0.0) * dt.as_secs_f64();
    }

    /// Whether guidance to a maneuver `metres` away is too old to show. The phone sends far
    /// distances in coarse steps (up to a mile), so the allowance grows with the distance.
    // ponytail: 100 m + half the distance, at most 2 km, is chosen from the display steps, not
    // measured. If the HUD blinks during a normal drive, log the gaps between the phone's messages.
    pub fn stale(&self, metres: u32) -> bool {
        let limit = match self.speed {
            Some(_) => QUIET_STANDING,
            None => QUIET_NO_SPEED,
        };
        self.quiet >= limit || self.driven > (100.0 + metres as f64 / 2.0).min(2000.0)
    }
}

/// Turn-by-turn owner values of the stock CarPlay service.
pub const OWNER_CARPLAY: u32 = 1;

/// Guidance state built from the phone's updates and the turn-by-turn owner.
#[derive(Debug, Default)]
pub struct State {
    route: Route,
    maneuvers: BTreeMap<u16, Maneuver>,
    /// The maneuver shown, kept until the next one is known.
    current: Option<Maneuver>,
    /// Last turn-by-turn owner seen; `None` until the first signal.
    owner: Option<u32>,
    /// Age of the last route guidance update.
    pub age: Age,
}

impl State {
    pub fn apply(&mut self, u: Update) {
        match u {
            Update::Route(r) => {
                self.route = r;
                self.age.reset();
                self.pick();
            }
            Update::Maneuver(m) => {
                // every recalculation sends the whole route again from index 0
                if m.index == 0 {
                    self.maneuvers.clear();
                }
                self.maneuvers.insert(m.index, m);
                self.pick();
            }
            Update::Closed => {
                *self = State {
                    owner: self.owner,
                    age: self.age,
                    ..State::default()
                }
            }
        }
    }

    /// The turn-by-turn owner changed (0 nobody, 1 CarPlay, 2 built-in navigation).
    pub fn owner(&mut self, owner: u32) {
        self.owner = Some(owner);
    }

    /// The first upcoming maneuver with something to show. A maneuver not received yet keeps
    /// the current one.
    fn pick(&mut self) {
        for i in &self.route.upcoming {
            match self.maneuvers.get(i) {
                None => return,
                Some(m) if silent(m.kind) => continue,
                Some(m) => {
                    self.current = Some(m.clone());
                    return;
                }
            }
        }
    }

    /// What to send: the guidance while CarPlay has a route and it is not too old, else an empty
    /// HUD.
    pub fn want(&self) -> Guidance {
        let routing = matches!(self.route.state, 1 | 5 | 6);
        let ours = self.owner.is_none_or(|o| o == OWNER_CARPLAY);
        match &self.current {
            Some(m) if routing && ours && !self.age.stale(self.route.metres) => {
                let (dist, imperial) = dist(self.route.metres, &self.route.shown, self.route.unit);
                Guidance {
                    icon: icon(m),
                    dist,
                    imperial,
                    street: clip(m.road.trim(), STREET_MAX).to_string(),
                }
            }
            _ => Guidance::default(),
        }
    }
}

/// D-Bus message in the wire format (little endian), just what these calls need.
pub struct Msg {
    b: Vec<u8>,
    body: usize,
}

impl Msg {
    /// A method call; flags 1 = no reply expected.
    pub fn call(
        serial: u32,
        dest: &str,
        path: &str,
        iface: &str,
        member: &str,
        sig: &str,
        flags: u8,
    ) -> Msg {
        let mut m = Msg {
            b: vec![b'l', 1, flags, 1, 0, 0, 0, 0],
            body: 0,
        };
        m.b.extend_from_slice(&serial.to_le_bytes());
        m.b.extend_from_slice(&[0; 4]);
        let start = m.b.len();
        m.field(1, b'o', path)
            .field(2, b's', iface)
            .field(3, b's', member)
            .field(6, b's', dest);
        if !sig.is_empty() {
            m.field(8, b'g', sig);
        }
        let n = (m.b.len() - start) as u32;
        m.b[12..16].copy_from_slice(&n.to_le_bytes());
        m.pad(8);
        m.body = m.b.len();
        m
    }

    fn pad(&mut self, a: usize) -> &mut Self {
        while !self.b.len().is_multiple_of(a) {
            self.b.push(0);
        }
        self
    }

    fn sig(&mut self, s: &str) {
        self.b.push(s.len() as u8);
        self.b.extend_from_slice(s.as_bytes());
        self.b.push(0);
    }

    fn field(&mut self, code: u8, ty: u8, v: &str) -> &mut Self {
        self.pad(8).b.push(code);
        self.sig(std::str::from_utf8(&[ty]).unwrap_or("s"));
        if ty == b'g' {
            self.sig(v);
        } else {
            self.str(v);
        }
        self
    }

    pub fn structure(&mut self) -> &mut Self {
        self.pad(8)
    }

    pub fn u8(&mut self, v: u8) -> &mut Self {
        self.b.push(v);
        self
    }

    pub fn u16(&mut self, v: u16) -> &mut Self {
        self.pad(2).b.extend_from_slice(&v.to_le_bytes());
        self
    }

    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.pad(4).b.extend_from_slice(&v.to_le_bytes());
        self
    }

    pub fn str(&mut self, s: &str) -> &mut Self {
        self.u32(s.len() as u32).b.extend_from_slice(s.as_bytes());
        self.b.push(0);
        self
    }

    /// The finished message, body length filled in.
    pub fn bytes(&mut self) -> Vec<u8> {
        let n = (self.b.len() - self.body) as u32;
        self.b[4..8].copy_from_slice(&n.to_le_bytes());
        self.b.clone()
    }
}

const NAVI: &str = "com.jci.vbs.navi";
const NAVI_PATH: &str = "/com/jci/vbs/navi";

/// Maneuver, distance and speed limit; `sync` flips when the maneuver or the street changes.
pub fn display_msg(serial: u32, g: &Guidance, sync: u8) -> Vec<u8> {
    Msg::call(
        serial,
        NAVI,
        NAVI_PATH,
        NAVI,
        "SetHUDDisplayMsgReq",
        "(uqyqyy)",
        1,
    )
    .structure()
    .u32(g.icon)
    .u16(g.dist.value)
    .u8(g.dist.unit)
    .u16(NO_LIMIT)
    .u8(if g.imperial { 1 } else { 2 })
    .u8(sync)
    .bytes()
}

/// Street name of the maneuver.
pub fn street_msg(serial: u32, street: &str, sync: u8) -> Vec<u8> {
    Msg::call(
        serial,
        NAVI,
        NAVI_PATH,
        "com.jci.vbs.navi.tmc",
        "SetHUD_Display_Msg2",
        "(sy)",
        1,
    )
    .structure()
    .str(street)
    .u8(sync)
    .bytes()
}

/// Match rule for the stock CarPlay service's signals on the HMI bus.
pub const CARPLAY_MATCH: &str = "type='signal',interface='com.jci.carplay'";

/// Match rule for the vehicle speed signal on the service bus, about ten a second.
pub const SPEED_MATCH: &str = "type='signal',interface='com.jci.vbs.bcm',member='CarSpeedResp'";

/// A signal of interest from the HMI bus or the service bus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Signal {
    /// `TurnByTurnEntitySignal`: who gives directions.
    Owner(u32),
    /// `SessionDeactiveSignal`: the CarPlay session ended.
    SessionEnd,
    /// `CarSpeedResp`: the vehicle speed, see `Age::speed`.
    Speed(u32),
}

/// One message from the front of a D-Bus byte stream: its length, and the signal it carries
/// when it is one of interest. `None` until the whole message is in `b`.
pub fn next_signal(b: &[u8]) -> Option<(usize, Option<Signal>)> {
    let le = match b.first()? {
        b'l' => true,
        b'B' => false,
        _ => return Some((b.len(), None)), // not a message start: drop what was read
    };
    let u32_at = |o: usize| {
        b.get(o..o + 4).map(|s| {
            let a = [s[0], s[1], s[2], s[3]];
            if le {
                u32::from_le_bytes(a)
            } else {
                u32::from_be_bytes(a)
            }
        })
    };
    let align = |o: usize, a: usize| o.div_ceil(a) * a;
    let fields = u32_at(12)? as usize;
    let body = align(16 + fields, 8);
    let total = body.checked_add(u32_at(4)? as usize)?;
    if total > 1 << 20 {
        return Some((b.len(), None)); // implausible length: drop what was read
    }
    if b.len() < total {
        return None;
    }
    // header fields: (code, signature, value), each 8-aligned
    let (mut o, end) = (16, 16 + fields);
    let (mut member, mut signal) = (String::new(), b[1] == 4);
    while o < end {
        o = align(o, 8);
        let code = *b.get(o)?;
        let sl = *b.get(o + 1)? as usize;
        let ty = *b.get(o + 2)?;
        o += 2 + sl + 1;
        match ty {
            b's' | b'o' => {
                o = align(o, 4);
                let n = u32_at(o)? as usize;
                if code == 3 {
                    member = String::from_utf8_lossy(b.get(o + 4..o + 4 + n)?).into_owned();
                }
                o += 4 + n + 1;
            }
            b'g' => o += 1 + *b.get(o)? as usize + 1,
            b'u' => o = align(o, 4) + 4,
            _ => {
                signal = false; // unknown field type: cannot walk further
                break;
            }
        }
    }
    let sig = match member.as_str() {
        _ if !signal => None,
        "TurnByTurnEntitySignal" => u32_at(body).map(Signal::Owner),
        "SessionDeactiveSignal" => Some(Signal::SessionEnd),
        "CarSpeedResp" => u32_at(body).map(Signal::Speed),
        _ => None,
    };
    Some((total, sig))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(kind: u32) -> Maneuver {
        Maneuver {
            kind,
            ..Maneuver::default()
        }
    }

    #[test]
    fn maneuvers_map_to_hud_codes() {
        let codes = |kinds: &[u32]| kinds.iter().map(|&k| icon(&m(k))).collect::<Vec<_>>();
        assert_eq!(codes(&[1, 20, 2, 21]), [2, 2, 3, 3]);
        assert_eq!(codes(&[47, 48, 49, 50]), [11, 9, 4, 5]);
        assert_eq!(codes(&[13, 52, 14, 53, 51]), [15, 15, 14, 14, 1]);
        assert_eq!(codes(&[8, 22, 23, 9]), [7, 30, 7, 6]);
        assert_eq!(codes(&[15, 16, 17]), [18, 18, 18]);
        assert_eq!(codes(&[10, 12, 27, 24, 25]), [8, 8, 8, 33, 34]);
        assert_eq!(codes(&[3, 54, 1000]), [1, 1, 1]);
        assert_eq!(codes(&[4, 26]), [13, 13]);
        let lht = |kind| {
            icon(&Maneuver {
                kind,
                left_hand: true,
                ..Maneuver::default()
            })
        };
        assert_eq!((lht(4), lht(26), lht(8)), (10, 10, 30));
        assert!(silent(0) && silent(5) && silent(11) && silent(18) && !silent(3));
    }

    #[test]
    fn roundabouts_use_the_exit_angle() {
        let r = |kind, left_hand, angle, roundabout| {
            icon(&Maneuver {
                kind,
                left_hand,
                angle,
                roundabout,
                ..Maneuver::default()
            })
        };
        assert_eq!(r(28, false, 90, false), 40); // first exit, to the right: section 3
        assert_eq!(r(29, false, 0, false), 43); // straight on: section 6
        assert_eq!(r(30, false, -90, false), 46); // to the left: section 9
        assert_eq!(r(19, false, 180, false), 37); // back: section 0
        assert_eq!(r(6, false, -180, false), 37);
        assert_eq!(r(2, false, 100, true), 40); // junction type wins over a plain turn
        assert_eq!(r(28, true, -90, false), 58); // left-hand traffic, first exit left: 61 - 3
        assert_eq!(r(28, true, 0, false), 55);
        assert_eq!(r(28, true, 180, false), 49);
        assert_eq!(r(28, false, 14, false), 43);
        assert_eq!(r(28, false, 16, false), 42);
    }

    #[test]
    fn distances_follow_the_phone_unit() {
        let d = |value, unit| Dist { value, unit };
        assert_eq!(dist(304, "300", 2), (d(3000, 1), false));
        assert_eq!(dist(1449, "1.4", 0), (d(14, 3), false));
        assert_eq!(dist(1449, "1,4", 0), (d(14, 3), false));
        assert_eq!(dist(3219, "2", 1), (d(20, 2), true));
        assert_eq!(dist(3219, "0.2", 1), (d(2, 2), true));
        assert_eq!(dist(100, "330", 4), (d(3300, 5), true));
        assert_eq!(dist(91, "100", 3), (d(3000, 5), true));
        assert_eq!(dist(304, "", 2), (d(3000, 1), false));
        assert_eq!(dist(1449, "abc", 0), (d(14, 3), false));
        assert_eq!(dist(304, "300", 9), (d(3000, 1), false));
        assert_eq!(dist(0, "999999", 2).0.value, u16::MAX);
    }

    #[test]
    fn street_is_clipped_by_characters() {
        assert_eq!((clip("Straße", 4), clip("ab", 40)), ("Stra", "ab"));
    }

    fn route(state: u32, metres: u32, shown: &str, unit: u32, upcoming: &[u16]) -> Vec<u8> {
        let mut b = vec![0u8; 4 + 0x640];
        let mut put = |o: usize, v: &[u8]| b[4 + o..4 + o + v.len()].copy_from_slice(v);
        put(0x08, &state.to_le_bytes());
        put(0x330, &metres.to_le_bytes());
        put(0x334, shown.as_bytes());
        put(0x434, &(shown.len() as u16).to_le_bytes());
        put(0x438, &unit.to_le_bytes());
        for (i, x) in upcoming.iter().enumerate() {
            put(0x43c + 2 * i, &x.to_le_bytes());
        }
        put(0x63a, &(upcoming.len() as u16).to_le_bytes());
        b[..4].copy_from_slice(&0x8058u32.to_le_bytes());
        b
    }

    fn maneuver(index: u16, kind: u32, road: &str, lht: u32, junction: u32, angle: i16) -> Vec<u8> {
        let mut b = vec![0u8; 4 + 0x32c];
        let mut put = |o: usize, v: &[u8]| b[4 + o..4 + o + v.len()].copy_from_slice(v);
        put(0x06, &index.to_le_bytes());
        put(0x10c, &kind.to_le_bytes());
        put(0x110, road.as_bytes());
        put(0x210, &(road.len() as u16 + 1).to_le_bytes()); // length counts the NUL
        put(0x320, &lht.to_le_bytes());
        put(0x324, &junction.to_le_bytes());
        put(0x32a, &angle.to_le_bytes());
        b[..4].copy_from_slice(&0x8059u32.to_le_bytes());
        b
    }

    #[test]
    fn datagrams_decode() {
        assert_eq!(
            decode(&route(1, 304, "300", 2, &[3, 4])),
            Some(Update::Route(Route {
                state: 1,
                metres: 304,
                shown: "300".into(),
                unit: 2,
                upcoming: vec![3, 4]
            }))
        );
        assert_eq!(
            decode(&maneuver(3, 2, "Main St", 1, 1, -45)),
            Some(Update::Maneuver(Maneuver {
                index: 3,
                kind: 2,
                road: "Main St".into(),
                left_hand: true,
                roundabout: true,
                angle: -45
            }))
        );
        assert_eq!(decode(&1u32.to_le_bytes()), Some(Update::Closed));
        assert_eq!(decode(&route(1, 0, "", 0, &[])[..0x600]), None);
        assert_eq!(decode(&maneuver(0, 0, "", 0, 0, 0)[..0x300]), None);
        assert_eq!(decode(&7u32.to_le_bytes()), None);
        assert_eq!(decode(&[1, 0]), None);
        let mut long = maneuver(0, 1, "x", 0, 0, 0);
        long[4 + 0x210..4 + 0x212].copy_from_slice(&999u16.to_le_bytes()); // length past the field
        assert!(matches!(decode(&long), Some(Update::Maneuver(_))));
    }

    #[test]
    fn state_follows_the_route() {
        let mut s = State::default();
        let apply = |s: &mut State, b: Vec<u8>| s.apply(decode(&b).unwrap());
        assert_eq!(s.want(), Guidance::default());
        apply(&mut s, maneuver(0, 11, "", 0, 0, 0)); // start route: nothing to show
        apply(&mut s, maneuver(1, 2, " Main St ", 0, 0, 0));
        apply(&mut s, route(1, 304, "300", 2, &[0, 1]));
        let g = s.want();
        assert_eq!(
            (g.icon, g.dist.value, g.dist.unit, g.street.as_str()),
            (3, 3000, 1, "Main St")
        );
        apply(&mut s, route(1, 80, "80", 2, &[2])); // next maneuver not received: keep the shown one
        assert_eq!((s.want().icon, s.want().dist.value), (3, 800));
        apply(&mut s, maneuver(2, 1, "Oak Ave", 0, 0, 0));
        apply(&mut s, route(1, 500, "500", 2, &[2]));
        assert_eq!((s.want().icon, s.want().street.as_str()), (2, "Oak Ave"));
        s.owner(2); // built-in navigation took over
        assert_eq!(s.want(), Guidance::default());
        s.owner(1);
        assert_eq!(s.want().icon, 2);
        apply(&mut s, route(2, 0, "", 2, &[])); // arrived
        assert_eq!(s.want(), Guidance::default());
        apply(&mut s, route(1, 500, "500", 2, &[2]));
        assert_eq!(s.want().icon, 2);
        apply(&mut s, 1u32.to_le_bytes().to_vec()); // device closed
        assert_eq!(s.want(), Guidance::default());
        apply(&mut s, route(1, 500, "500", 2, &[2]));
        assert_eq!(s.want(), Guidance::default()); // maneuvers were dropped with the device
        apply(&mut s, maneuver(0, 3, "", 0, 0, 0)); // a new route replaces the old maneuvers
        apply(&mut s, route(1, 500, "500", 2, &[2, 0]));
        assert_eq!(s.want(), Guidance::default());
    }

    fn distance(metres: u32) -> Update {
        Update::Route(Route {
            state: 1,
            metres,
            shown: metres.to_string(),
            unit: 2,
            upcoming: vec![0],
        })
    }

    fn guided(metres: u32) -> State {
        let mut s = State::default();
        s.apply(Update::Maneuver(m(2)));
        s.apply(distance(metres));
        s
    }

    /// Lets `secs` pass in steps of 0.1 s, with a speed in km/h ten times a second, or none.
    fn drive(s: &mut State, secs: f64, kmh: Option<u32>) {
        for _ in 0..(secs * 10.0).round() as u32 {
            if let Some(v) = kmh {
                s.age.speed(10_000 + v * 100);
            }
            s.age.tick(Duration::from_millis(100));
        }
    }

    #[test]
    fn guidance_is_cleared_after_driving_on_without_news() {
        let mut s = guided(300);
        drive(&mut s, 17.5, Some(50)); // 243 m of the allowed 250
        assert_eq!(s.want().icon, 3);
        drive(&mut s, 1.0, Some(50));
        assert_eq!(s.want(), Guidance::default());
        s.apply(distance(40)); // the phone is back: the same maneuver again
        assert_eq!((s.want().icon, s.want().dist.value), (3, 400));
    }

    #[test]
    fn the_allowance_grows_with_the_distance_up_to_a_limit() {
        for (metres, allowed) in [(0, 100), (200, 200), (1600, 900), (45_000, 2000)] {
            let mut s = guided(metres);
            drive(&mut s, (allowed - 5) as f64 / 10.0, Some(36)); // 10 m/s
            assert_eq!(s.want().icon, 3, "{metres} m away, {allowed} m allowed");
            drive(&mut s, 1.0, Some(36));
            assert_eq!(s.want().icon, 0, "{metres} m away, {allowed} m allowed");
        }
    }

    #[test]
    fn guidance_stays_while_the_car_stands() {
        let mut s = guided(300);
        drive(&mut s, 290.0, Some(0)); // a long red light
        assert_eq!(s.want().icon, 3);
        drive(&mut s, 11.0, Some(0)); // a phone that left without saying so
        assert_eq!(s.want(), Guidance::default());
    }

    #[test]
    fn without_a_speed_time_decides() {
        let mut s = guided(300);
        drive(&mut s, 59.0, None);
        assert_eq!(s.want().icon, 3);
        drive(&mut s, 1.1, None);
        assert_eq!(s.want(), Guidance::default());

        let mut s = guided(300);
        drive(&mut s, 1.0, Some(130));
        drive(&mut s, 30.0, None); // the last speed counts for 2 s, not for 30
        assert_eq!(s.want().icon, 3);
        s.age.speed(65_535); // implausible: not a speed
        drive(&mut s, 5.0, None);
        assert_eq!(s.want().icon, 3);
    }

    #[test]
    fn messages_match_the_bus_format() {
        let g = Guidance {
            icon: 3,
            dist: Dist {
                value: 3000,
                unit: 1,
            },
            imperial: false,
            street: String::new(),
        };
        let m = display_msg(2, &g, 0);
        assert_eq!(&m[..4], b"l\x01\x01\x01");
        assert_eq!(u32::from_le_bytes(m[4..8].try_into().unwrap()), 12);
        assert_eq!(
            &m[m.len() - 12..],
            b"\x03\0\0\0\xb8\x0b\x01\0\xff\xff\x02\0"
        );
        let s = street_msg(3, "Main St", 1);
        assert_eq!(&s[s.len() - 13..], b"\x07\0\0\0Main St\0\x01");
    }

    /// A signal as the bus sends it: our call builder with message type 4 and a u32 body.
    fn signal(member: &str, body: Option<u32>) -> Vec<u8> {
        let mut m = Msg::call(
            5,
            ":1.9",
            "/com/jci/carplay",
            "com.jci.carplay",
            member,
            "u",
            1,
        );
        if let Some(v) = body {
            m.u32(v);
        }
        let mut b = m.bytes();
        b[1] = 4;
        b
    }

    #[test]
    fn signals_are_read_from_the_stream() {
        let owner = signal("TurnByTurnEntitySignal", Some(2));
        assert_eq!(
            next_signal(&owner),
            Some((owner.len(), Some(Signal::Owner(2))))
        );
        let end = signal("SessionDeactiveSignal", None);
        assert_eq!(
            next_signal(&end),
            Some((end.len(), Some(Signal::SessionEnd)))
        );
        let other = signal("SessionActiveSignal", Some(1));
        assert_eq!(next_signal(&other), Some((other.len(), None)));
        let speed = signal("CarSpeedResp", Some(15_000));
        assert_eq!(
            next_signal(&speed),
            Some((speed.len(), Some(Signal::Speed(15_000))))
        );
        let mut call = signal("TurnByTurnEntitySignal", Some(1));
        call[1] = 1; // a method call with the same member is not the signal
        assert_eq!(next_signal(&call).unwrap().1, None);
        let mut two = owner.clone();
        two.extend_from_slice(&end);
        assert_eq!(
            next_signal(&two),
            Some((owner.len(), Some(Signal::Owner(2))))
        );
        assert_eq!(next_signal(&owner[..owner.len() - 1]), None);
        assert_eq!(next_signal(&owner[..10]), None);
        assert_eq!(next_signal(b"xyz"), Some((3, None)));
        assert_eq!(next_signal(&[]), None);
    }
}
