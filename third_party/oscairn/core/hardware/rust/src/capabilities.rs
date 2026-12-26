// SPDX-License-Identifier: AGPL-3.0-or-later
//! A profile's hardware section (docs/profile.schema.json, RFC 0024), read into capability records:
//! the Rust port of `core/hardware/src/capabilities.cpp` (#23 stage 9), since deleted.
//!
//! The JSON is read by the small reader in `json` below, which accepts and refuses what the C++'s
//! sheredom/json.h does: the first of two equal keys is the one `member` returns, there is no depth
//! limit, a raw NUL or tab ends a string, other raw control characters do not, `\u` escapes are
//! read with their surrogate pairs, and a number is the JSON grammar's (so `0x10` is not one). The
//! C++ reader is not `core/control/src/JsonInput.h`'s `jsonPreflight`: `fromProfile` calls
//! `json_parse` directly, so the depth and UTF-8 checks there do not run.

/// Where a record's values come from: the maker's documentation, or a measurement on a unit. A value
/// a record leaves out is unknown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Evidence {
    /// The maker's documentation.
    #[default]
    Documented,
    /// A measurement on a unit.
    Measured,
}

/// One clock other than the audio clock: an accelerator's, or an I/O device's timer.
#[derive(Clone, Debug, Default)]
pub struct ClockDomain {
    /// Unique in the profile.
    pub id: String,
    /// Nominal ticks per second.
    pub rate: f64,
    /// The largest drift from nominal it is specified or measured to have.
    pub drift_ppm: Option<f64>,
    /// How far ahead of its deadline an event must reach it.
    pub lead_micros: Option<u32>,
    /// How many events it can hold queued.
    pub queue: Option<u32>,
    /// Queued events can be canceled.
    pub cancel: bool,
    /// Where the record's values come from.
    pub evidence: Evidence,
}

/// One accelerator, as the profile's hardware.accelerators lists it: what it actually offers, not a
/// chip label.
#[derive(Clone, Debug, Default)]
pub struct Accelerator {
    /// Unique in the profile ("dsp0").
    pub id: String,
    /// dsp, fpga, sound-chip, realtime-core or simulated.
    pub kind: String,
    /// The service ABI its backends are written for, "<family>/<version>".
    pub abi: String,
    /// The chip or board and its revision, as identified on the unit; informative.
    pub device: String,
    /// The installed firmware it needs; id empty: none.
    pub firmware: Firmware,
    /// "<family>.<name>/<version>", each offered by its service ABI.
    pub operations: Vec<String>,
    /// Resident banks (ROM waveforms, presets), by identity.
    pub banks: Vec<String>,
    /// Exclusive regions: an FPGA's partial regions, a chip's parts held whole.
    pub regions: Vec<String>,
    /// How many voices it has.
    pub voices: Option<u32>,
    /// How many parts it has.
    pub parts: Option<u32>,
    /// Bytes of its own memory.
    pub memory: Option<u64>,
    /// The clock domain its work is timed in (an id in clocks).
    pub clock: String,
    /// Results this many frames after their input; 0: the same block.
    pub pipeline_frames: u32,
    /// It can render faster than real time.
    pub offline: bool,
    /// Where the record's values come from.
    pub evidence: Evidence,
}

/// The installed firmware an accelerator needs.
#[derive(Clone, Debug, Default)]
pub struct Firmware {
    /// The firmware's identity.
    pub id: String,
    /// The firmware's version.
    pub version: String,
}

/// What a profile's hardware section declares.
#[derive(Clone, Debug, Default)]
pub struct Capabilities {
    /// The clocks other than the audio clock.
    pub clocks: Vec<ClockDomain>,
    /// The accelerators.
    pub accelerators: Vec<Accelerator>,
}

/// A profile's hardware section (cpu-only without one). `Err` holds the reason, as the C++ throws
/// `std::invalid_argument` with it.
pub fn from_profile(json: &str) -> Result<Capabilities, String> {
    from_profile_bytes(json.as_bytes())
}

/// Like [`from_profile`], reading raw bytes directly (as the C++ `std::string_view` entry point
/// does) without requiring the input to be valid UTF-8.
pub fn from_profile_bytes(json: &[u8]) -> Result<Capabilities, String> {
    let root = json::parse(json).ok_or_else(|| invalid("the profile is not valid JSON"))?;
    let mut c = Capabilities::default();
    let Some(h) = root.member("hardware") else { return Ok(c) };
    h.fields(&["accelerators", "clocks"], "hardware").map_err(invalid)?;
    if let Some(clocks) = h.member("clocks") {
        for v in array(Some(clocks), "hardware.clocks", 16)? {
            v.fields(&["id", "rate", "driftPpm", "leadMicros", "queue", "cancel", "evidence"], "a clock").map_err(invalid)?;
            let mut d = ClockDomain { id: text(v.member("id"), "a clock's id", 63)?, ..ClockDomain::default() };
            if !identifier(&d.id) || d.id == "audio" {
                return Err(invalid("a clock's id holds letters, digits, dots and hyphens, and is not audio (the audio clock's)"));
            }
            if c.clocks.iter().any(|other| other.id == d.id) {
                return Err(invalid(format!("two clocks are named {}", d.id)));
            }
            d.rate = number(v.member("rate"), &format!("clock {}'s rate", d.id))?;
            if d.rate <= 0.0 {
                return Err(invalid(format!("clock {}'s rate is above 0", d.id)));
            }
            if let Some(x) = v.member("driftPpm") {
                d.drift_ppm = Some(number(Some(x), &format!("clock {}'s driftPpm", d.id))?);
                if d.drift_ppm.unwrap() < 0.0 {
                    return Err(invalid(format!("clock {}'s driftPpm is 0 or more", d.id)));
                }
            }
            if let Some(x) = v.member("leadMicros") {
                d.lead_micros = Some(uint32_t(integer(Some(x), &format!("clock {}'s leadMicros", d.id), 10_000_000)?));
            }
            if let Some(x) = v.member("queue") {
                d.queue = Some(uint32_t(integer(Some(x), &format!("clock {}'s queue", d.id), 1 << 20)?));
            }
            if let Some(x) = v.member("cancel") {
                d.cancel = boolean(Some(x), &format!("clock {}'s cancel", d.id))?;
            }
            d.evidence = evidence(v.member("evidence"), &format!("clock {}'s evidence", d.id))?;
            c.clocks.push(d);
        }
    }
    if let Some(accelerators) = h.member("accelerators") {
        for v in array(Some(accelerators), "hardware.accelerators", 16)? {
            v.fields(
                &[
                    "id",
                    "kind",
                    "abi",
                    "device",
                    "firmware",
                    "operations",
                    "banks",
                    "regions",
                    "voices",
                    "parts",
                    "memory",
                    "clock",
                    "pipelineFrames",
                    "offline",
                    "evidence",
                ],
                "an accelerator",
            )
            .map_err(invalid)?;
            let mut a = Accelerator { id: text(v.member("id"), "an accelerator's id", 63)?, ..Accelerator::default() };
            if !identifier(&a.id) {
                return Err(invalid("an accelerator's id holds letters, digits, dots and hyphens"));
            }
            if c.accelerators.iter().any(|other| other.id == a.id) {
                return Err(invalid(format!("two accelerators are named {}", a.id)));
            }
            let what = format!("accelerator {}'s ", a.id);
            a.kind = text(v.member("kind"), &format!("{what}kind"), 31)?;
            if a.kind != "dsp" && a.kind != "fpga" && a.kind != "sound-chip" && a.kind != "realtime-core" && a.kind != "simulated" {
                return Err(invalid(format!("{what}kind is dsp, fpga, sound-chip, realtime-core or simulated")));
            }
            a.abi = text(v.member("abi"), &format!("{what}abi"), 63)?;
            if !versioned(&a.abi) {
                return Err(invalid(format!("{what}abi is <family>/<version>")));
            }
            if let Some(x) = v.member("device") {
                a.device = text(Some(x), &format!("{what}device"), 128)?;
            }
            if let Some(f) = v.member("firmware") {
                f.fields(&["id", "version"], &format!("{what}firmware")).map_err(invalid)?;
                a.firmware.id = text(f.member("id"), &format!("{what}firmware id"), 63)?;
                a.firmware.version = text(f.member("version"), &format!("{what}firmware version"), 31)?;
            }
            a.operations = names(v.member("operations"), &format!("{what}operations"))?;
            if a.operations.is_empty() {
                return Err(invalid(format!("{what}operations lists at least one")));
            }
            let family = &a.abi[..a.abi.rfind('/').unwrap()];
            for o in &a.operations {
                if !versioned(o) || !o.starts_with(&format!("{family}.")) {
                    return Err(invalid(format!("{what}operation {o} is {family}.<name>/<version>")));
                }
            }
            if let Some(x) = v.member("banks") {
                a.banks = names(Some(x), &format!("{what}banks"))?;
            }
            if let Some(x) = v.member("regions") {
                a.regions = names(Some(x), &format!("{what}regions"))?;
            }
            if let Some(x) = v.member("voices") {
                a.voices = Some(uint32_t(integer(Some(x), &format!("{what}voices"), 1_000_000)?));
            }
            if let Some(x) = v.member("parts") {
                a.parts = Some(uint32_t(integer(Some(x), &format!("{what}parts"), 1024)?));
            }
            if let Some(x) = v.member("memory") {
                a.memory = Some(integer(Some(x), &format!("{what}memory"), 1 << 50)?);
            }
            if let Some(x) = v.member("clock") {
                a.clock = text(Some(x), &format!("{what}clock"), 63)?;
                if !c.clocks.iter().any(|d| d.id == a.clock) {
                    return Err(invalid(format!("{what}clock {} is not in hardware.clocks", a.clock)));
                }
            }
            if let Some(x) = v.member("pipelineFrames") {
                // The C++ truncates: uint32_t(integer(...)) of a value above 2^32.
                a.pipeline_frames = uint32_t(integer(Some(x), &format!("{what}pipelineFrames"), 65536)?);
            }
            if let Some(x) = v.member("offline") {
                a.offline = boolean(Some(x), &format!("{what}offline"))?;
            }
            a.evidence = evidence(v.member("evidence"), &format!("{what}evidence"))?;
            c.accelerators.push(a);
        }
    }
    Ok(c)
}

fn invalid(why: impl Into<String>) -> String {
    format!("hardware: {}", why.into())
}

fn text(v: Option<&json::Value<'_>>, what: &str, most: usize) -> Result<String, String> {
    let Some(json::Value::String(s)) = v else { return Err(invalid(format!("{what} is a string"))) };
    if s.is_empty() || s.len() > most {
        return Err(invalid(format!("{what} holds 1 to {most} characters")));
    }
    Ok(String::from_utf8_lossy(s).into_owned())
}

fn number(v: Option<&json::Value<'_>>, what: &str) -> Result<f64, String> {
    let Some(json::Value::Number(n)) = v else { return Err(invalid(format!("{what} is a number"))) };
    let Ok(s) = std::str::from_utf8(n) else { return Err(invalid(format!("{what} is a number"))) };
    let Ok(d) = s.parse::<f64>() else { return Err(invalid(format!("{what} is a number"))) };
    if !d.is_finite() {
        return Err(invalid(format!("{what} is a number")));
    }
    Ok(d)
}

fn integer(v: Option<&json::Value<'_>>, what: &str, most: u64) -> Result<u64, String> {
    let d = number(v, what)?;
    if d < 0.0 || d > most as f64 || d.floor() != d {
        return Err(invalid(format!("{what} is a whole number from 0 to {most}")));
    }
    Ok(d as u64)
}

fn uint32_t(d: u64) -> u32 {
    d as u32
}

fn boolean(v: Option<&json::Value<'_>>, what: &str) -> Result<bool, String> {
    match v {
        Some(json::Value::True) => Ok(true),
        Some(json::Value::False) => Ok(false),
        _ => Err(invalid(format!("{what} is true or false"))),
    }
}

fn array<'a>(v: Option<&'a json::Value<'a>>, what: &str, most: usize) -> Result<Vec<&'a json::Value<'a>>, String> {
    let Some(json::Value::Array(items)) = v else { return Err(invalid(format!("{what} is an array"))) };
    if items.len() > most {
        return Err(invalid(format!("{what} holds at most {most}")));
    }
    Ok(items.iter().collect())
}

fn identifier(s: &str) -> bool {
    s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-')
}

/// "<family>/<version>": a family of lowercase letters, digits, dots and hyphens; a version number.
fn versioned(s: &str) -> bool {
    let Some(slash) = s.rfind('/') else { return false };
    if slash == 0 || slash + 1 == s.len() {
        return false;
    }
    s.bytes().take(slash).all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'.' || c == b'-')
        && s.bytes().skip(slash + 1).all(|c| c.is_ascii_digit())
}

fn names(v: Option<&json::Value<'_>>, what: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for item in array(v, what, 256)? {
        out.push(text(Some(item), &format!("{what}' items"), 63)?);
        if out.iter().filter(|name| *name == out.last().unwrap()).count() > 1 {
            return Err(invalid(format!("{what} lists {} twice", out.last().unwrap())));
        }
    }
    Ok(out)
}

fn evidence(v: Option<&json::Value<'_>>, what: &str) -> Result<Evidence, String> {
    let Some(v) = v else { return Ok(Evidence::Documented) };
    let e = text(Some(v), what, 16)?;
    if e == "documented" {
        return Ok(Evidence::Documented);
    }
    if e == "measured" {
        return Ok(Evidence::Measured);
    }
    Err(invalid(format!("{what} is documented or measured")))
}

/// The JSON reader: what sheredom/json.h accepts and refuses for `json_parse`'s default flags, as
/// `core/hardware/src/capabilities.cpp` uses it. It is private to this port; the C++ keeps its own.
mod json {
    /// A parsed value. Object entries keep their order and their duplicates, as the C++ DOM does:
    /// `member` returns the first of two equal keys, and `fields` sees every entry.
    pub enum Value<'a> {
        Null,
        True,
        False,
        Number(&'a [u8]),
        String(Vec<u8>),
        Array(Vec<Value<'a>>),
        Object(Vec<(Vec<u8>, Value<'a>)>),
    }

    impl<'a> Value<'a> {
        /// The value of the first member named `key`, or None when this is not an object or lacks it.
        pub fn member(&self, key: &str) -> Option<&Value<'a>> {
            let Value::Object(entries) = self else { return None };
            entries.iter().find(|(name, _)| name == key.as_bytes()).map(|(_, value)| value)
        }

        /// Every member's name must be in `allowed`.
        pub fn fields(&self, allowed: &[&str], what: &str) -> Result<(), String> {
            let Value::Object(entries) = self else { return Err(format!("{what} is an object")) };
            for (name, _) in entries {
                if !allowed.iter().any(|allowed| allowed.as_bytes() == &name[..]) {
                    return Err(format!("unknown field {} in {what}", String::from_utf8_lossy(name)));
                }
            }
            Ok(())
        }
    }

    /// Parse one value, with only whitespace after it. None is the C++'s null: the input is not JSON.
    pub fn parse(src: &[u8]) -> Option<Value<'_>> {
        let mut p = Parser { src, pos: 0 };
        p.skip_whitespace();
        let value = p.value()?;
        p.skip_whitespace();
        if p.pos != src.len() {
            return None;
        }
        Some(value)
    }

    struct Parser<'a> {
        src: &'a [u8],
        pos: usize,
    }

    impl<'a> Parser<'a> {
        fn skip_whitespace(&mut self) {
            while self.pos < self.src.len() && matches!(self.src[self.pos], b' ' | b'\r' | b'\t' | b'\n') {
                self.pos += 1;
            }
        }

        fn literal(&mut self, word: &[u8]) -> bool {
            if self.src[self.pos..].starts_with(word) {
                self.pos += word.len();
                true
            } else {
                false
            }
        }

        fn value(&mut self) -> Option<Value<'a>> {
            self.skip_whitespace();
            match *self.src.get(self.pos)? {
                b'"' => self.string().map(Value::String),
                b'{' => self.object(),
                b'[' => self.array(),
                b'-' | b'0'..=b'9' => self.number(),
                _ => {
                    if self.literal(b"true") {
                        Some(Value::True)
                    } else if self.literal(b"false") {
                        Some(Value::False)
                    } else if self.literal(b"null") {
                        Some(Value::Null)
                    } else {
                        None
                    }
                }
            }
        }

        /// A string literal. A raw NUL or tab ends it, as sheredom/json.h does; so do a raw CR or LF.
        /// `\u` escapes are read with their surrogate pairs, and a half pair on its own is refused.
        fn string(&mut self) -> Option<Vec<u8>> {
            self.pos += 1; // the opening quote
            let mut out = Vec::new();
            let mut high_surrogate = None;
            loop {
                let c = *self.src.get(self.pos)?;
                if c == b'"' {
                    self.pos += 1;
                    return high_surrogate.is_none().then_some(out);
                }
                if c == b'\\' {
                    self.pos += 1;
                    let escape = *self.src.get(self.pos)?;
                    self.pos += 1;
                    match escape {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'/' => out.push(b'/'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0c),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            // sheredom/json.h wants a byte after the four hex digits (offset + 5 < size,
                            // where offset is the 'u').
                            if self.pos - 1 + 5 >= self.src.len() {
                                return None;
                            }
                            let codepoint = hex4(self.src, self.pos)?;
                            self.pos += 4;
                            if (0xd800..=0xdbff).contains(&codepoint) {
                                // The low half must follow at once: \uHHHH\uLLLL.
                                if high_surrogate.is_some() || self.pos + 6 > self.src.len() || self.src[self.pos] != b'\\' || self.src[self.pos + 1] != b'u' {
                                    return None;
                                }
                                high_surrogate = Some(codepoint);
                            } else if (0xdc00..=0xdfff).contains(&codepoint) {
                                let high = high_surrogate.take()?;
                                let codepoint = 0x10000 + ((high - 0xd800) << 10) + (codepoint - 0xdc00);
                                push(&mut out, codepoint);
                            } else {
                                if high_surrogate.is_some() {
                                    return None;
                                }
                                push(&mut out, codepoint);
                            }
                        }
                        _ => return None,
                    }
                } else if c == 0 || c == b'\t' || c == b'\r' || c == b'\n' {
                    return None;
                } else {
                    out.push(c);
                    self.pos += 1;
                }
            }
        }

        /// A number: the JSON grammar, as sheredom/json.h reads it with its default flags.
        fn number(&mut self) -> Option<Value<'a>> {
            let start = self.pos;
            let mut p = self.pos;
            if p < self.src.len() && self.src[p] == b'-' {
                p += 1;
            }
            // A '-' must be followed by a digit; only at the very end of the input does
            // sheredom/json.h let it stand (its size pass reads the null terminator there).
            if p < self.src.len() && !self.src[p].is_ascii_digit() {
                return None;
            }
            if p < self.src.len() && self.src[p] == b'0' {
                p += 1;
                if p < self.src.len() && self.src[p].is_ascii_digit() {
                    return None; // a leading '0' must not be followed by a digit
                }
            }
            while p < self.src.len() && self.src[p].is_ascii_digit() {
                p += 1;
            }
            if p < self.src.len() && self.src[p] == b'.' {
                p += 1;
                if p >= self.src.len() || !self.src[p].is_ascii_digit() {
                    return None;
                }
                while p < self.src.len() && self.src[p].is_ascii_digit() {
                    p += 1;
                }
            }
            if p < self.src.len() && (self.src[p] == b'e' || self.src[p] == b'E') {
                p += 1;
                if p < self.src.len() && (self.src[p] == b'-' || self.src[p] == b'+') {
                    p += 1;
                }
                // sheredom/json.h's size pass reads one character past the end here, then its copy
                // pass stops at the end: "-" and "1e" are numbers to it, and strtod refuses them.
                if p >= self.src.len() {
                    self.pos = p;
                    return Some(Value::Number(&self.src[start..p]));
                }
                if !self.src[p].is_ascii_digit() {
                    return None;
                }
                while p < self.src.len() && self.src[p].is_ascii_digit() {
                    p += 1;
                }
            }
            if p < self.src.len() && !matches!(self.src[p], b' ' | b'\t' | b'\r' | b'\n' | b'}' | b',' | b']') {
                return None;
            }
            self.pos = p;
            Some(Value::Number(&self.src[start..p]))
        }

        fn object(&mut self) -> Option<Value<'a>> {
            self.pos += 1; // '{'
            let mut entries = Vec::new();
            if self.pos >= self.src.len() {
                return None;
            }
            loop {
                self.skip_whitespace();
                if self.pos >= self.src.len() {
                    return None;
                }
                if self.src[self.pos] == b'}' {
                    self.pos += 1;
                    return Some(Value::Object(entries));
                }
                if !entries.is_empty() {
                    if self.src[self.pos] != b',' {
                        return None;
                    }
                    self.pos += 1;
                    self.skip_whitespace();
                    if self.pos >= self.src.len() {
                        return None;
                    }
                }
                if self.src[self.pos] != b'"' {
                    return None;
                }
                let name = self.string()?;
                self.skip_whitespace();
                if self.pos >= self.src.len() || self.src[self.pos] != b':' {
                    return None;
                }
                self.pos += 1;
                let value = self.value()?;
                entries.push((name, value));
            }
        }

        fn array(&mut self) -> Option<Value<'a>> {
            self.pos += 1; // '['
            let mut items = Vec::new();
            while self.pos < self.src.len() {
                self.skip_whitespace();
                if self.pos >= self.src.len() {
                    return None;
                }
                if self.src[self.pos] == b']' {
                    self.pos += 1;
                    return Some(Value::Array(items));
                }
                if !items.is_empty() {
                    if self.src[self.pos] != b',' {
                        return None;
                    }
                    self.pos += 1;
                    self.skip_whitespace();
                    if self.pos >= self.src.len() {
                        return None;
                    }
                }
                items.push(self.value()?);
            }
            None
        }
    }

    fn hex4(src: &[u8], at: usize) -> Option<u32> {
        let mut codepoint = 0;
        for b in src.get(at..at + 4)? {
            codepoint = codepoint * 16
                + match b {
                    b'0'..=b'9' => (b - b'0') as u32,
                    b'a'..=b'f' => (b - b'a' + 10) as u32,
                    b'A'..=b'F' => (b - b'A' + 10) as u32,
                    _ => return None,
                };
        }
        Some(codepoint)
    }

    fn push(out: &mut Vec<u8>, codepoint: u32) {
        if codepoint <= 0x7f {
            out.push(codepoint as u8);
        } else if codepoint <= 0x7ff {
            out.push(0xc0 | (codepoint >> 6) as u8);
            out.push(0x80 | (codepoint & 0x3f) as u8);
        } else if codepoint <= 0xffff {
            out.push(0xe0 | (codepoint >> 12) as u8);
            out.push(0x80 | ((codepoint >> 6) & 0x3f) as u8);
            out.push(0x80 | (codepoint & 0x3f) as u8);
        } else {
            out.push(0xf0 | (codepoint >> 18) as u8);
            out.push(0x80 | ((codepoint >> 12) & 0x3f) as u8);
            out.push(0x80 | ((codepoint >> 6) & 0x3f) as u8);
            out.push(0x80 | (codepoint & 0x3f) as u8);
        }
    }
}
