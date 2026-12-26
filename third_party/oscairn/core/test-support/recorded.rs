// SPDX-License-Identifier: AGPL-3.0-or-later
//! What the C++ answered before its deletion (RFC 0049 step 5), kept in a file beside the test (tests/recorded/): the
//! Rust is held to it. A test program includes this file as a module, one record for each program. A question the record
//! does not hold fails; the records are never written again, so a new case gets a test of its own.
//!
//! Every system replays what macOS and Linux recorded; a path in an answer goes through `slashes`.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

const HEADER: &str = "# What the C++ answered (core/test-support/recorded.rs): `> HASH LENGTH` of a question, then the answer's bytes.\n";

pub struct Recorded {
    file: &'static str,
    answers: Mutex<Option<BTreeMap<u64, Vec<u8>>>>,
}

/// A folder's path for one test, not made. It has no link in it and the same length in every process on every system (but
/// Windows, where it is in the user's temporary folder), and is recorded as FOLDER, also where it is written in hex.
pub fn folder(name: &str) -> PathBuf {
    format!("{}-{name}", start()).into()
}

/// A path's text as it is recorded: with the separators of macOS and Linux.
pub fn slashes(path: &str) -> String {
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.into()
    }
}

const FOLDER: &str = "/tmp/private-oscairn-recorded-0000000000";

fn start() -> String {
    if cfg!(windows) {
        let base = std::env::temp_dir().join("oscairn-recorded");
        return slashes(&format!("{}-{:010}", base.display(), std::process::id()));
    }
    let base = if cfg!(target_os = "macos") { "/private/tmp/oscairn-recorded" } else { "/tmp/private-oscairn-recorded" };
    format!("{base}-{:010}", std::process::id())
}

/// The folder a test runs in, its crate's, is recorded as CRATE. A length told beside it is not changed.
const CRATE: &str = "/tmp/private-oscairn-recorded-crate";

/// This run's folders and what they are recorded as.
fn folders() -> [(String, String); 2] {
    let here = slashes(std::env::current_dir().expect("the test's folder").to_str().expect("the test's folder in UTF-8"));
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

/// A recorded `answer` with each mark (the second of a pair) made what is this computer's own (the first).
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

    /// The C++'s answer to `question`, which is all the answer depends on.
    pub fn answer(&self, question: impl AsRef<[u8]>) -> Vec<u8> {
        let key = hash(&kept(question.as_ref()));
        let mut answers = self.answers.lock().unwrap_or_else(PoisonError::into_inner);
        let answer = answers.get_or_insert_with(|| self.read()).get(&key);
        given(answer.unwrap_or_else(|| panic!("{} holds no answer to this question (core/test-support/recorded.rs)", self.file)))
    }

    /// `answer`, for text.
    pub fn text(&self, question: impl AsRef<[u8]>) -> String {
        String::from_utf8(self.answer(question)).expect("a recorded answer in UTF-8")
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
