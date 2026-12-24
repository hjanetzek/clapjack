// SPDX-License-Identifier: AGPL-3.0-or-later
//! What the C++ answered, kept in a file beside the test (tests/recorded/), so that a differential against the C++ needs
//! no C++ to run (RFC 0049 step 5). A test program includes this file as a module, one record for each program.
//!
//! OSCAIRN_ORACLE says where an answer comes from:
//! - unset: the record. A question it does not hold fails.
//! - `live`: the C++, built and asked; it must still answer what the record holds.
//! - `record`: the C++, and the record is written anew. Run the whole test program, not one test of it.
//! - `replay`: the record, also on Windows.
//!
//! Nothing is recorded on Windows yet: unset, the C++ is asked there and not held to the record.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

const HEADER: &str = "# What the C++ answered (core/test-support/recorded.rs): `> HASH LENGTH` of a question, then the answer's bytes.\n";

pub struct Recorded {
    file: &'static str,
    answers: Mutex<Option<BTreeMap<u64, Vec<u8>>>>,
}

/// Whether the C++ is built and asked in this run.
pub fn live() -> bool {
    !mode().is_empty()
}

fn mode() -> &'static str {
    match std::env::var("OSCAIRN_ORACLE").as_deref() {
        Err(_) | Ok("") if cfg!(windows) => "windows",
        Err(_) | Ok("" | "replay") => "",
        Ok("live") => "live",
        Ok("record") => "record",
        Ok(other) => panic!("OSCAIRN_ORACLE is live, record, replay or unset, not {other}"),
    }
}

/// A folder's path for one test, not made. It has no link in it and the same length in every process on every system, and
/// is recorded as FOLDER, also where it is written in hex.
pub fn folder(name: &str) -> PathBuf {
    if cfg!(windows) {
        return std::env::temp_dir().join(format!("oscairn-recorded-{}-{name}", std::process::id()));
    }
    format!("{}-{name}", start()).into()
}

const FOLDER: &str = "/tmp/private-oscairn-recorded-0000000000";

fn start() -> String {
    let base = if cfg!(target_os = "macos") { "/private/tmp/oscairn-recorded" } else { "/tmp/private-oscairn-recorded" };
    format!("{base}-{:010}", std::process::id())
}

/// The folder a test runs in, its crate's, is recorded as CRATE. A length told beside it is not changed.
const CRATE: &str = "/tmp/private-oscairn-recorded-crate";

/// This run's folders and what they are recorded as.
fn folders() -> [(String, String); 2] {
    let here = std::env::current_dir().expect("the test's folder").to_str().expect("the test's folder in UTF-8").to_string();
    [(start(), FOLDER.into()), (here, CRATE.into())]
}

fn kept(bytes: &[u8]) -> Vec<u8> {
    folders().iter().fold(bytes.to_vec(), |bytes, (here, recorded)| moved(&bytes, here, recorded))
}

fn given(bytes: &[u8]) -> Vec<u8> {
    folders().iter().fold(bytes.to_vec(), |bytes, (here, recorded)| moved(&bytes, recorded, here))
}

/// `bytes` with folders that start with `from` made ones that start with `to`.
fn moved(bytes: &[u8], from: &str, to: &str) -> Vec<u8> {
    let hex = |text: &str| text.bytes().map(|b| format!("{b:02x}")).collect::<String>();
    replaced(&replaced(bytes, from.as_bytes(), to.as_bytes()), hex(from).as_bytes(), hex(to).as_bytes())
}

/// `answer` with what is this computer's own (the first of each pair) as it is recorded (the second).
pub fn marked(answer: &str, marks: &[(String, &str)]) -> String {
    marks.iter().fold(answer.to_string(), |answer, (own, mark)| answer.replace(own.as_str(), mark))
}

/// `marked`, undone.
pub fn unmarked(answer: &str, marks: &[(String, &str)]) -> String {
    marks.iter().fold(answer.to_string(), |answer, (own, mark)| answer.replace(mark, own))
}

fn replaced(bytes: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at..].starts_with(from) {
            out.extend_from_slice(to);
            at += from.len();
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    out
}

/// FNV-1a.
pub fn hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, b| (hash ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3))
}

impl Recorded {
    pub const fn new(file: &'static str) -> Self {
        Recorded { file, answers: Mutex::new(None) }
    }

    /// The C++'s answer to `question`, which is all the answer depends on; `ask` gets it from the C++.
    pub fn answer(&self, question: impl AsRef<[u8]>, ask: impl FnOnce() -> Vec<u8>) -> Vec<u8> {
        let mode = mode();
        if mode == "windows" {
            return ask();
        }
        let key = hash(&kept(question.as_ref()));
        let asked = (!mode.is_empty()).then(|| kept(&ask()));
        let mut answers = self.answers.lock().unwrap_or_else(PoisonError::into_inner);
        let answers = answers.get_or_insert_with(|| if mode == "record" { BTreeMap::new() } else { self.read() });
        let answer = if mode == "record" {
            let asked = asked.expect("an answer");
            let before = answers.insert(key, asked.clone());
            assert!(before.as_ref().is_none_or(|before| *before == asked), "the C++ answered one question in two ways");
            if before.is_none() {
                self.write(answers);
            }
            asked
        } else {
            let recorded = answers
                .get(&key)
                .unwrap_or_else(|| panic!("{} holds no answer to this question: record it (core/test-support/recorded.rs)", self.file))
                .clone();
            if let Some(asked) = asked {
                assert!(
                    asked == recorded,
                    "the C++ no longer answers what {} holds:\n--- recorded\n{}\n--- now\n{}",
                    self.file,
                    String::from_utf8_lossy(&recorded),
                    String::from_utf8_lossy(&asked)
                );
            }
            recorded
        };
        given(&answer)
    }

    /// `text`, for a C++ that answers one question in more than one right way: `live` gives its answer of this run, for the
    /// Rust to match, and does not hold it to the record.
    pub fn changing(&self, question: impl AsRef<[u8]>, ask: impl FnOnce() -> String) -> String {
        if mode() == "live" {
            ask()
        } else {
            self.text(question, ask)
        }
    }

    /// `answer`, for text.
    pub fn text(&self, question: impl AsRef<[u8]>, ask: impl FnOnce() -> String) -> String {
        String::from_utf8(self.answer(question, || ask().into_bytes())).expect("a recorded answer in UTF-8")
    }

    fn write(&self, answers: &BTreeMap<u64, Vec<u8>>) {
        let mut out = HEADER.as_bytes().to_vec();
        for (key, answer) in answers {
            out.extend_from_slice(format!("> {key:016x} {}\n", answer.len()).as_bytes());
            out.extend_from_slice(answer);
            out.push(b'\n');
        }
        std::fs::create_dir_all(std::path::Path::new(self.file).parent().expect("the record's folder")).expect("the record's folder");
        std::fs::write(self.file, out).expect("writes the record");
    }

    fn read(&self) -> BTreeMap<u64, Vec<u8>> {
        let bytes = std::fs::read(self.file).unwrap_or_else(|e| panic!("{}: {e}", self.file));
        let mut rest = bytes.strip_prefix(HEADER.as_bytes()).expect("the record's header");
        let mut answers = BTreeMap::new();
        while !rest.is_empty() {
            let end = rest.iter().position(|b| *b == b'\n').expect("a record's line");
            let line = std::str::from_utf8(&rest[..end]).expect("a record's line");
            let (key, length) = line.strip_prefix("> ").and_then(|line| line.split_once(' ')).expect("a record's line");
            let (from, to) = (end + 1, end + 1 + length.parse::<usize>().expect("a length"));
            answers.insert(u64::from_str_radix(key, 16).expect("a hash"), rest[from..to].to_vec());
            assert_eq!(rest[to], b'\n', "a record's end");
            rest = &rest[to + 1..];
        }
        answers
    }
}
