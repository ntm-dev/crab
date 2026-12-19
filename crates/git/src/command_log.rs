//! In-memory history of the git commands that were run, shown in the Output panel.
//!
//! It is kept apart from the application log because background commands such as
//! `git status` would otherwise flood the log file.

use std::{
    collections::VecDeque,
    sync::{Mutex, MutexGuard},
    time::SystemTime,
};

const MAX_LINES: usize = 5000;

static LINES: Mutex<(u64, VecDeque<Line>)> = Mutex::new((0, VecDeque::new()));

#[derive(Clone)]
pub struct Line {
    pub sequence: u64,
    pub time: SystemTime,
    pub level: log::Level,
    pub text: String,
}

fn lock() -> MutexGuard<'static, (u64, VecDeque<Line>)> {
    LINES.lock().unwrap_or_else(|poisoned| {
        LINES.clear_poison();
        poisoned.into_inner()
    })
}

pub fn record(level: log::Level, text: impl Into<String>) {
    let mut lines = lock();
    let sequence = lines.0;
    lines.0 += 1;
    // Trimmed in batches so that viewers can usually append instead of redrawing.
    if lines.1.len() >= MAX_LINES + MAX_LINES / 5 {
        let excess = lines.1.len() - MAX_LINES;
        lines.1.drain(..excess);
    }
    lines.1.push_back(Line {
        sequence,
        time: SystemTime::now(),
        level,
        text: text.into(),
    });
}

pub fn lines_since(sequence: u64) -> Vec<Line> {
    lock()
        .1
        .iter()
        .filter(|line| line.sequence >= sequence)
        .cloned()
        .collect()
}

pub fn next_sequence() -> u64 {
    lock().0
}

/// Removes credentials embedded in a URL, such as `https://token@host/repository`.
pub(crate) fn redact(argument: &str) -> String {
    if let Some((scheme, rest)) = argument.split_once("://") {
        let authority_end = rest.find('/').unwrap_or(rest.len());
        if let Some(at) = rest.get(..authority_end).and_then(|host| host.rfind('@'))
            && let Some(host_and_path) = rest.get(at + 1..)
        {
            return format!("{scheme}://***@{host_and_path}");
        }
    }
    argument.to_string()
}
