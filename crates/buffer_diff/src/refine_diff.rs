use std::cell::Cell;
use std::collections::HashMap;
use std::ops::Range;
use std::time::{Duration, Instant};

const MAX_COMPUTATION_TIME: Duration = Duration::from_millis(5000);

struct Timeout {
    start: Instant,
    limit: Option<Duration>,
    valid: Cell<bool>,
}

impl Timeout {
    fn new(limit: Option<Duration>) -> Self {
        Self {
            start: Instant::now(),
            limit,
            valid: Cell::new(true),
        }
    }

    fn is_valid(&self) -> bool {
        if let Some(limit) = self.limit
            && self.valid.get()
            && self.start.elapsed() >= limit
        {
            self.valid.set(false);
        }
        self.valid.get()
    }
}

struct DiffResult {
    diffs: Vec<SequenceDiff>,
}

trait DiffSequence {
    type Element: PartialEq + Copy;

    fn elements(&self) -> &[Self::Element];

    fn is_strongly_equal(&self, offset1: usize, offset2: usize) -> bool;

    fn boundary_score(&self, offset: usize) -> i32;

    fn len(&self) -> usize {
        self.elements().len()
    }

    fn element(&self, offset: usize) -> Option<Self::Element> {
        self.elements().get(offset).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OffsetRange {
    start: usize,
    end: usize,
}

impl OffsetRange {
    fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    fn len(&self) -> usize {
        self.end - self.start
    }

    fn is_empty(&self) -> bool {
        self.start == self.end
    }

    fn join(&self, other: &Self) -> Self {
        Self::new(self.start.min(other.start), self.end.max(other.end))
    }

    fn intersect(&self, other: &Self) -> Option<Self> {
        let start = self.start.max(other.start);
        let end = self.end.min(other.end);
        (start <= end).then(|| Self::new(start, end))
    }

    fn intersects(&self, other: &Self) -> bool {
        self.start.max(other.start) < self.end.min(other.end)
    }

    fn delta(&self, delta: isize) -> Self {
        Self::new(
            self.start.wrapping_add_signed(delta),
            self.end.wrapping_add_signed(delta),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SequenceDiff {
    seq1: OffsetRange,
    seq2: OffsetRange,
}

impl SequenceDiff {
    fn new(seq1: OffsetRange, seq2: OffsetRange) -> Self {
        Self { seq1, seq2 }
    }

    fn from_offset_pairs(start: (usize, usize), end: (usize, usize)) -> Self {
        Self::new(
            OffsetRange::new(start.0, end.0),
            OffsetRange::new(start.1, end.1),
        )
    }

    fn starts(&self) -> (usize, usize) {
        (self.seq1.start, self.seq2.start)
    }

    fn ends(&self) -> (usize, usize) {
        (self.seq1.end, self.seq2.end)
    }

    fn join(&self, other: &Self) -> Self {
        Self::new(self.seq1.join(&other.seq1), self.seq2.join(&other.seq2))
    }

    fn intersect(&self, other: &Self) -> Option<Self> {
        Some(Self::new(
            self.seq1.intersect(&other.seq1)?,
            self.seq2.intersect(&other.seq2)?,
        ))
    }

    fn delta(&self, delta: isize) -> Self {
        Self::new(self.seq1.delta(delta), self.seq2.delta(delta))
    }

    fn swap(&self) -> Self {
        Self::new(self.seq2, self.seq1)
    }
}

struct LinesSliceCharSequence<'a> {
    text: &'a str,
    elements: Vec<char>,
    element_bytes: Vec<usize>,
    first_element_offset_by_line: Vec<usize>,
    line_content_end_bytes: Vec<usize>,
    line_start_bytes: Vec<usize>,
}

impl<'a> LinesSliceCharSequence<'a> {
    fn new(text: &'a str) -> Self {
        let mut sequence = Self {
            text,
            elements: Vec::new(),
            element_bytes: Vec::new(),
            first_element_offset_by_line: vec![0],
            line_content_end_bytes: Vec::new(),
            line_start_bytes: Vec::new(),
        };
        let mut line_start = 0;
        let mut lines = text.split('\n').peekable();
        while let Some(line) = lines.next() {
            sequence.line_start_bytes.push(line_start);
            sequence.line_content_end_bytes.push(line_start + line.len());
            for (ix, c) in line.char_indices() {
                sequence.elements.push(c);
                sequence.element_bytes.push(line_start + ix);
            }
            let newline_byte = line_start + line.len();
            if lines.peek().is_some() {
                sequence.elements.push('\n');
                sequence.element_bytes.push(newline_byte);
                sequence
                    .first_element_offset_by_line
                    .push(sequence.elements.len());
            }
            line_start = newline_byte + 1;
        }
        sequence
    }

    fn line_of_offset(&self, offset: usize) -> usize {
        self.first_element_offset_by_line
            .partition_point(|&start| start <= offset)
            .saturating_sub(1)
    }

    fn count_lines_in(&self, range: OffsetRange) -> usize {
        self.line_of_offset(range.end) - self.line_of_offset(range.start)
    }

    fn text(&self, range: OffsetRange) -> String {
        self.elements[range.start..range.end].iter().collect()
    }

    fn extend_to_full_lines(&self, range: OffsetRange) -> OffsetRange {
        let start = self
            .first_element_offset_by_line
            .iter()
            .rev()
            .find(|&&offset| offset <= range.start)
            .copied()
            .unwrap_or(0);
        let end = self
            .first_element_offset_by_line
            .iter()
            .find(|&&offset| range.end <= offset)
            .copied()
            .unwrap_or(self.elements.len());
        OffsetRange::new(start, end)
    }

    fn find_word_containing(&self, offset: usize) -> Option<OffsetRange> {
        if !is_word_char(self.element(offset)?) {
            return None;
        }
        let mut start = offset;
        while start > 0 && is_word_char(self.elements[start - 1]) {
            start -= 1;
        }
        let mut end = offset;
        while end < self.elements.len() && is_word_char(self.elements[end]) {
            end += 1;
        }
        Some(OffsetRange::new(start, end))
    }

    fn translate_offset(&self, offset: usize, prefer_left: bool) -> usize {
        let line = self.line_of_offset(offset);
        let line_offset = offset - self.first_element_offset_by_line[line];
        if line_offset == 0 && prefer_left {
            return self.line_start_bytes[line];
        }
        let element_ix = self.first_element_offset_by_line[line] + line_offset;
        let line_end = self
            .first_element_offset_by_line
            .get(line + 1)
            .map(|next| next - 1)
            .unwrap_or(self.elements.len());
        if element_ix < line_end {
            self.element_bytes[element_ix]
        } else {
            self.line_content_end_bytes[line]
        }
    }

    fn translate_range(&self, range: OffsetRange) -> Range<usize> {
        let start = self.translate_offset(range.start, false);
        let end = self.translate_offset(range.end, true);
        if end < start { end..end } else { start..end }
    }
}

impl DiffSequence for LinesSliceCharSequence<'_> {
    type Element = char;

    fn elements(&self) -> &[char] {
        &self.elements
    }

    fn is_strongly_equal(&self, offset1: usize, offset2: usize) -> bool {
        self.element(offset1) == self.element(offset2)
    }

    fn boundary_score(&self, offset: usize) -> i32 {
        let previous = char_category(if offset > 0 {
            self.element(offset - 1)
        } else {
            None
        });
        let next = char_category(self.element(offset));
        if previous == CharCategory::CarriageReturn && next == CharCategory::LineBreak {
            return 0;
        }
        if previous == CharCategory::LineBreak {
            return 150;
        }
        let mut score = 0;
        if previous != next {
            score += 10;
            if previous == CharCategory::WordLower && next == CharCategory::WordUpper {
                score += 1;
            }
        }
        score + previous.score() + next.score()
    }
}

struct LineSequence<'a> {
    trimmed_hashes: Vec<u32>,
    lines: &'a [&'a str],
}

impl LineSequence<'_> {
    fn text(&self, range: OffsetRange) -> String {
        self.lines[range.start..range.end].join("\n")
    }
}

impl DiffSequence for LineSequence<'_> {
    type Element = u32;

    fn elements(&self) -> &[u32] {
        &self.trimmed_hashes
    }

    fn is_strongly_equal(&self, offset1: usize, offset2: usize) -> bool {
        self.lines.get(offset1) == self.lines.get(offset2)
    }

    fn boundary_score(&self, offset: usize) -> i32 {
        let before = if offset == 0 {
            0
        } else {
            indentation(self.lines[offset - 1])
        };
        let after = if offset == self.lines.len() {
            0
        } else {
            indentation(self.lines[offset])
        };
        1000 - (before + after) as i32
    }
}

fn indentation(line: &str) -> usize {
    line.bytes().take_while(|&b| b == b' ' || b == b'\t').count()
}

fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharCategory {
    WordLower,
    WordUpper,
    WordNumber,
    End,
    Other,
    Separator,
    Space,
    CarriageReturn,
    LineBreak,
}

impl CharCategory {
    fn score(self) -> i32 {
        match self {
            Self::WordLower | Self::WordUpper | Self::WordNumber => 0,
            Self::End => 10,
            Self::Other => 2,
            Self::Separator => 30,
            Self::Space => 3,
            Self::CarriageReturn | Self::LineBreak => 10,
        }
    }
}

fn char_category(c: Option<char>) -> CharCategory {
    match c {
        None => CharCategory::End,
        Some('\n') => CharCategory::LineBreak,
        Some('\r') => CharCategory::CarriageReturn,
        Some(' ') | Some('\t') => CharCategory::Space,
        Some(c) if c.is_ascii_lowercase() => CharCategory::WordLower,
        Some(c) if c.is_ascii_uppercase() => CharCategory::WordUpper,
        Some(c) if c.is_ascii_digit() => CharCategory::WordNumber,
        Some(',') | Some(';') => CharCategory::Separator,
        Some(_) => CharCategory::Other,
    }
}

fn trivial_diff<T>(seq1: &[T], seq2: &[T]) -> DiffResult {
    DiffResult {
        diffs: vec![SequenceDiff::new(
            OffsetRange::new(0, seq1.len()),
            OffsetRange::new(0, seq2.len()),
        )],
    }
}

fn dynamic_programming_diff<T: PartialEq>(
    seq1: &[T],
    seq2: &[T],
    timeout: &Timeout,
    equality_score: Option<&dyn Fn(usize, usize) -> f64>,
) -> DiffResult {
    if seq1.is_empty() || seq2.is_empty() {
        return trivial_diff(seq1, seq2);
    }
    let width = seq1.len();
    let index = |i: usize, j: usize| i + j * width;
    let mut lcs_lengths = vec![0f64; seq1.len() * seq2.len()];
    let mut directions = vec![0u8; seq1.len() * seq2.len()];
    let mut diagonal_lengths = vec![0f64; seq1.len() * seq2.len()];

    for i in 0..seq1.len() {
        for j in 0..seq2.len() {
            if !timeout.is_valid() {
                return trivial_diff(seq1, seq2);
            }
            let horizontal = if i == 0 {
                0.0
            } else {
                lcs_lengths[index(i - 1, j)]
            };
            let vertical = if j == 0 {
                0.0
            } else {
                lcs_lengths[index(i, j - 1)]
            };
            let extended = if seq1[i] == seq2[j] {
                let mut value = if i == 0 || j == 0 {
                    0.0
                } else {
                    lcs_lengths[index(i - 1, j - 1)]
                };
                if i > 0 && j > 0 && directions[index(i - 1, j - 1)] == 3 {
                    value += diagonal_lengths[index(i - 1, j - 1)];
                }
                value + equality_score.map(|score| score(i, j)).unwrap_or(1.0)
            } else {
                -1.0
            };
            let best = horizontal.max(vertical).max(extended);
            if best == extended {
                let previous = if i > 0 && j > 0 {
                    diagonal_lengths[index(i - 1, j - 1)]
                } else {
                    0.0
                };
                diagonal_lengths[index(i, j)] = previous + 1.0;
                directions[index(i, j)] = 3;
            } else if best == horizontal {
                diagonal_lengths[index(i, j)] = 0.0;
                directions[index(i, j)] = 1;
            } else {
                diagonal_lengths[index(i, j)] = 0.0;
                directions[index(i, j)] = 2;
            }
            lcs_lengths[index(i, j)] = best;
        }
    }

    let mut result = Vec::new();
    let mut last_aligning1 = seq1.len() as isize;
    let mut last_aligning2 = seq2.len() as isize;
    let mut report = |i: isize, j: isize, result: &mut Vec<SequenceDiff>| {
        if i + 1 != last_aligning1 || j + 1 != last_aligning2 {
            result.push(SequenceDiff::new(
                OffsetRange::new((i + 1) as usize, last_aligning1 as usize),
                OffsetRange::new((j + 1) as usize, last_aligning2 as usize),
            ));
        }
        last_aligning1 = i;
        last_aligning2 = j;
    };
    let mut i = seq1.len() as isize - 1;
    let mut j = seq2.len() as isize - 1;
    while i >= 0 && j >= 0 {
        match directions[index(i as usize, j as usize)] {
            3 => {
                report(i, j, &mut result);
                i -= 1;
                j -= 1;
            }
            1 => i -= 1,
            _ => j -= 1,
        }
    }
    report(-1, -1, &mut result);
    result.reverse();
    DiffResult { diffs: result }
}

struct SnakePath {
    previous: Option<usize>,
    x: usize,
    y: usize,
    length: usize,
}

fn myers_diff<T: PartialEq>(seq1: &[T], seq2: &[T], timeout: &Timeout) -> DiffResult {
    if seq1.is_empty() || seq2.is_empty() {
        return trivial_diff(seq1, seq2);
    }
    let len1 = seq1.len() as isize;
    let len2 = seq2.len() as isize;
    let follow_snake = |mut x: isize, mut y: isize| {
        while x < len1 && y < len2 && y >= 0 && seq1[x as usize] == seq2[y as usize] {
            x += 1;
            y += 1;
        }
        x
    };
    let diagonal_offset = (len1 + len2 + 2) as usize;
    let diagonal_index = |k: isize| (k + diagonal_offset as isize) as usize;
    let mut furthest_x = vec![0isize; diagonal_offset * 2 + 1];
    let mut paths_by_diagonal: Vec<Option<usize>> = vec![None; diagonal_offset * 2 + 1];
    let mut paths: Vec<SnakePath> = Vec::new();

    let initial = follow_snake(0, 0);
    furthest_x[diagonal_index(0)] = initial;
    if initial != 0 {
        paths.push(SnakePath {
            previous: None,
            x: 0,
            y: 0,
            length: initial as usize,
        });
        paths_by_diagonal[diagonal_index(0)] = Some(0);
    }

    let mut d = 0isize;
    let mut k;
    'outer: loop {
        d += 1;
        if !timeout.is_valid() {
            return trivial_diff(seq1, seq2);
        }
        let lower = -d.min(len2 + d % 2);
        let upper = d.min(len1 + d % 2);
        k = lower;
        while k <= upper {
            let max_x_top = if k == upper {
                -1
            } else {
                furthest_x[diagonal_index(k + 1)]
            };
            let max_x_left = if k == lower {
                -1
            } else {
                furthest_x[diagonal_index(k - 1)] + 1
            };
            let x = max_x_top.max(max_x_left).min(len1);
            let y = x - k;
            if x > len1 || y > len2 {
                k += 2;
                continue;
            }
            let new_max_x = follow_snake(x, y);
            furthest_x[diagonal_index(k)] = new_max_x;
            let last_path = if x == max_x_top {
                paths_by_diagonal[diagonal_index(k + 1)]
            } else {
                paths_by_diagonal[diagonal_index(k - 1)]
            };
            paths_by_diagonal[diagonal_index(k)] = if new_max_x != x {
                paths.push(SnakePath {
                    previous: last_path,
                    x: x as usize,
                    y: y as usize,
                    length: (new_max_x - x) as usize,
                });
                Some(paths.len() - 1)
            } else {
                last_path
            };
            if furthest_x[diagonal_index(k)] == len1 && furthest_x[diagonal_index(k)] - k == len2 {
                break 'outer;
            }
            k += 2;
        }
    }

    let mut path = paths_by_diagonal[diagonal_index(k)];
    let mut result = Vec::new();
    let mut last_aligning1 = seq1.len();
    let mut last_aligning2 = seq2.len();
    loop {
        let (end1, end2) = path
            .map(|ix| (paths[ix].x + paths[ix].length, paths[ix].y + paths[ix].length))
            .unwrap_or((0, 0));
        if end1 != last_aligning1 || end2 != last_aligning2 {
            result.push(SequenceDiff::new(
                OffsetRange::new(end1, last_aligning1),
                OffsetRange::new(end2, last_aligning2),
            ));
        }
        let Some(ix) = path else {
            break;
        };
        last_aligning1 = paths[ix].x;
        last_aligning2 = paths[ix].y;
        path = paths[ix].previous;
    }
    result.reverse();
    DiffResult { diffs: result }
}

fn join_sequence_diffs_by_shifting<S: DiffSequence>(
    seq1: &S,
    seq2: &S,
    diffs: Vec<SequenceDiff>,
) -> Vec<SequenceDiff> {
    if diffs.is_empty() {
        return diffs;
    }
    let mut shifted_left: Vec<SequenceDiff> = vec![diffs[0]];
    for &diff in &diffs[1..] {
        let previous = *shifted_left.last().unwrap();
        let mut current = diff;
        if current.seq1.is_empty() || current.seq2.is_empty() {
            let length = current.seq1.start - previous.seq1.end;
            let mut d = 1;
            while d <= length {
                if seq1.element(current.seq1.start - d) != seq1.element(current.seq1.end - d)
                    || seq2.element(current.seq2.start - d) != seq2.element(current.seq2.end - d)
                {
                    break;
                }
                d += 1;
            }
            d -= 1;
            if d == length {
                *shifted_left.last_mut().unwrap() = SequenceDiff::new(
                    OffsetRange::new(previous.seq1.start, current.seq1.end - length),
                    OffsetRange::new(previous.seq2.start, current.seq2.end - length),
                );
                continue;
            }
            current = current.delta(-(d as isize));
        }
        shifted_left.push(current);
    }

    let mut result = Vec::new();
    for i in 0..shifted_left.len().saturating_sub(1) {
        let next = shifted_left[i + 1];
        let mut current = shifted_left[i];
        if current.seq1.is_empty() || current.seq2.is_empty() {
            let length = next.seq1.start - current.seq1.end;
            let mut d = 0;
            while d < length {
                if !seq1.is_strongly_equal(current.seq1.start + d, current.seq1.end + d)
                    || !seq2.is_strongly_equal(current.seq2.start + d, current.seq2.end + d)
                {
                    break;
                }
                d += 1;
            }
            if d == length {
                shifted_left[i + 1] = SequenceDiff::new(
                    OffsetRange::new(current.seq1.start + length, next.seq1.end),
                    OffsetRange::new(current.seq2.start + length, next.seq2.end),
                );
                continue;
            }
            if d > 0 {
                current = current.delta(d as isize);
            }
        }
        result.push(current);
    }
    if let Some(last) = shifted_left.last() {
        result.push(*last);
    }
    result
}

fn shift_sequence_diffs<S: DiffSequence>(
    seq1: &S,
    seq2: &S,
    mut diffs: Vec<SequenceDiff>,
) -> Vec<SequenceDiff> {
    for i in 0..diffs.len() {
        let previous = i.checked_sub(1).map(|ix| diffs[ix]);
        let current = diffs[i];
        let next = diffs.get(i + 1).copied();
        let seq1_valid_range = OffsetRange::new(
            previous.map(|p| p.seq1.end + 1).unwrap_or(0),
            next.map(|n| n.seq1.start - 1).unwrap_or(seq1.len()),
        );
        let seq2_valid_range = OffsetRange::new(
            previous.map(|p| p.seq2.end + 1).unwrap_or(0),
            next.map(|n| n.seq2.start - 1).unwrap_or(seq2.len()),
        );
        if current.seq1.is_empty() {
            diffs[i] = shift_diff_to_better_position(
                current,
                seq1,
                seq2,
                seq1_valid_range,
                seq2_valid_range,
            );
        } else if current.seq2.is_empty() {
            diffs[i] = shift_diff_to_better_position(
                current.swap(),
                seq2,
                seq1,
                seq2_valid_range,
                seq1_valid_range,
            )
            .swap();
        }
    }
    diffs
}

fn shift_diff_to_better_position<S: DiffSequence>(
    diff: SequenceDiff,
    seq1: &S,
    seq2: &S,
    seq1_valid_range: OffsetRange,
    seq2_valid_range: OffsetRange,
) -> SequenceDiff {
    const MAX_SHIFT_LIMIT: usize = 100;
    let mut delta_before = 1;
    while diff.seq1.start >= seq1_valid_range.start + delta_before
        && diff.seq2.start >= seq2_valid_range.start + delta_before
        && seq2.is_strongly_equal(diff.seq2.start - delta_before, diff.seq2.end - delta_before)
        && delta_before < MAX_SHIFT_LIMIT
    {
        delta_before += 1;
    }
    delta_before -= 1;

    let mut delta_after = 0;
    while diff.seq1.start + delta_after < seq1_valid_range.end
        && diff.seq2.end + delta_after < seq2_valid_range.end
        && seq2.is_strongly_equal(diff.seq2.start + delta_after, diff.seq2.end + delta_after)
        && delta_after < MAX_SHIFT_LIMIT
    {
        delta_after += 1;
    }

    if delta_before == 0 && delta_after == 0 {
        return diff;
    }

    let mut best_delta = 0isize;
    let mut best_score = -1;
    for delta in -(delta_before as isize)..=delta_after as isize {
        let seq2_offset_start = diff.seq2.start.wrapping_add_signed(delta);
        let seq2_offset_end = diff.seq2.end.wrapping_add_signed(delta);
        let seq1_offset = diff.seq1.start.wrapping_add_signed(delta);
        let score = seq1.boundary_score(seq1_offset)
            + seq2.boundary_score(seq2_offset_start)
            + seq2.boundary_score(seq2_offset_end);
        if score > best_score {
            best_score = score;
            best_delta = delta;
        }
    }
    diff.delta(best_delta)
}

fn optimize_sequence_diffs<S: DiffSequence>(
    seq1: &S,
    seq2: &S,
    diffs: Vec<SequenceDiff>,
) -> Vec<SequenceDiff> {
    let diffs = join_sequence_diffs_by_shifting(seq1, seq2, diffs);
    let diffs = join_sequence_diffs_by_shifting(seq1, seq2, diffs);
    shift_sequence_diffs(seq1, seq2, diffs)
}

fn invert_diffs(diffs: &[SequenceDiff], seq1_len: usize) -> Vec<SequenceDiff> {
    let mut result = Vec::with_capacity(diffs.len() + 1);
    for i in 0..=diffs.len() {
        let previous = i.checked_sub(1).map(|ix| diffs[ix]);
        let next = diffs.get(i);
        let start = previous.map(|p| p.ends()).unwrap_or((0, 0));
        let end = next.map(|n| n.starts()).unwrap_or_else(|| {
            let offset = previous
                .map(|p| p.seq2.end as isize - p.seq1.end as isize)
                .unwrap_or(0);
            (seq1_len, (offset + seq1_len as isize) as usize)
        });
        result.push(SequenceDiff::from_offset_pairs(start, end));
    }
    result
}

fn extend_diffs_to_entire_word_if_appropriate(
    seq1: &LinesSliceCharSequence,
    seq2: &LinesSliceCharSequence,
    diffs: Vec<SequenceDiff>,
) -> Vec<SequenceDiff> {
    let mut equal_mappings: std::collections::VecDeque<SequenceDiff> =
        invert_diffs(&diffs, seq1.len()).into();
    let mut additional = Vec::new();
    let mut last_point = (0, 0);

    let mut scan_word = |pair: (usize, usize),
                         equal_mapping: SequenceDiff,
                         equal_mappings: &mut std::collections::VecDeque<SequenceDiff>,
                         additional: &mut Vec<SequenceDiff>| {
        if pair.0 < last_point.0 || pair.1 < last_point.1 {
            return;
        }
        let (Some(word1), Some(word2)) = (
            seq1.find_word_containing(pair.0),
            seq2.find_word_containing(pair.1),
        ) else {
            return;
        };
        let mut word = SequenceDiff::new(word1, word2);
        let equal_part = word.intersect(&equal_mapping);
        let mut equal_chars1 = equal_part.map(|p| p.seq1.len()).unwrap_or(0);
        let mut equal_chars2 = equal_part.map(|p| p.seq2.len()).unwrap_or(0);

        while let Some(&next) = equal_mappings.front() {
            if !(next.seq1.intersects(&word.seq1) || next.seq2.intersects(&word.seq2)) {
                break;
            }
            let (Some(v1), Some(v2)) = (
                seq1.find_word_containing(next.seq1.start),
                seq2.find_word_containing(next.seq2.start),
            ) else {
                break;
            };
            let v = SequenceDiff::new(v1, v2);
            if let Some(equal_part) = v.intersect(&next) {
                equal_chars1 += equal_part.seq1.len();
                equal_chars2 += equal_part.seq2.len();
            }
            word = word.join(&v);
            if word.seq1.end >= next.seq1.end {
                equal_mappings.pop_front();
            } else {
                break;
            }
        }

        if ((equal_chars1 + equal_chars2) as f64)
            < ((word.seq1.len() + word.seq2.len()) as f64) * 2.0 / 3.0
        {
            additional.push(word);
        }
        last_point = word.ends();
    };

    while let Some(next) = equal_mappings.pop_front() {
        if next.seq1.is_empty() {
            continue;
        }
        scan_word(next.starts(), next, &mut equal_mappings, &mut additional);
        let end = next.ends();
        scan_word(
            (end.0.wrapping_sub(1), end.1.wrapping_sub(1)),
            next,
            &mut equal_mappings,
            &mut additional,
        );
    }

    merge_sequence_diffs(diffs, additional)
}

fn merge_sequence_diffs(
    sequence_diffs1: Vec<SequenceDiff>,
    sequence_diffs2: Vec<SequenceDiff>,
) -> Vec<SequenceDiff> {
    let mut first = sequence_diffs1.into_iter().peekable();
    let mut second = sequence_diffs2.into_iter().peekable();
    let mut result: Vec<SequenceDiff> = Vec::new();
    loop {
        let next = match (first.peek(), second.peek()) {
            (None, None) => break,
            (Some(a), Some(b)) if a.seq1.start < b.seq1.start => first.next(),
            (Some(_), None) => first.next(),
            _ => second.next(),
        };
        let Some(next) = next else {
            break;
        };
        match result.last_mut() {
            Some(last) if last.seq1.end >= next.seq1.start => *last = last.join(&next),
            _ => result.push(next),
        }
    }
    result
}

fn remove_short_matches(diffs: Vec<SequenceDiff>) -> Vec<SequenceDiff> {
    let mut result: Vec<SequenceDiff> = Vec::new();
    for diff in diffs {
        match result.last_mut() {
            Some(last)
                if diff.seq1.start - last.seq1.end <= 2 || diff.seq2.start - last.seq2.end <= 2 =>
            {
                *last = last.join(&diff);
            }
            _ => result.push(diff),
        }
    }
    result
}

fn remove_very_short_matching_text_between_long_diffs(
    seq1: &LinesSliceCharSequence,
    seq2: &LinesSliceCharSequence,
    mut diffs: Vec<SequenceDiff>,
) -> Vec<SequenceDiff> {
    if diffs.is_empty() {
        return diffs;
    }

    let should_join = |before: &SequenceDiff, after: &SequenceDiff| {
        let unchanged = OffsetRange::new(before.seq1.end, after.seq1.start);
        if seq1.count_lines_in(unchanged) > 5 || unchanged.len() > 500 {
            return false;
        }
        let unchanged_text = seq1.text(unchanged);
        let unchanged_text = unchanged_text.trim();
        if unchanged_text.chars().count() > 20 || unchanged_text.contains(['\n', '\r']) {
            return false;
        }
        const MAX: f64 = 130.0;
        let cap = |value: usize| (value as f64).min(MAX);
        let weight = |diff: &SequenceDiff| {
            let length1 = cap(seq1.count_lines_in(diff.seq1) * 40 + diff.seq1.len());
            let length2 = cap(seq2.count_lines_in(diff.seq2) * 40 + diff.seq2.len());
            (length1.powf(1.5) + length2.powf(1.5)).powf(1.5)
        };
        weight(before) + weight(after) > MAX.powf(1.5).powf(1.5) * 1.3
    };

    let mut counter = 0;
    loop {
        let mut should_repeat = false;
        let mut result = vec![diffs[0]];
        for &current in &diffs[1..] {
            let last = *result.last().unwrap();
            if should_join(&last, &current) {
                should_repeat = true;
                *result.last_mut().unwrap() = last.join(&current);
            } else {
                result.push(current);
            }
        }
        diffs = result;
        counter += 1;
        if counter > 10 || !should_repeat {
            break;
        }
    }

    let mut new_diffs: Vec<SequenceDiff> = Vec::new();
    for i in 0..diffs.len() {
        let previous = i.checked_sub(1).map(|ix| diffs[ix]);
        let current = diffs[i];
        let next = diffs.get(i + 1);
        let mut new_diff = current;
        let should_mark_as_changed = |text: &str| {
            !text.is_empty()
                && text.trim().chars().count() <= 3
                && current.seq1.len() + current.seq2.len() > 100
        };
        let full_range1 = seq1.extend_to_full_lines(current.seq1);
        let prefix = seq1.text(OffsetRange::new(full_range1.start, current.seq1.start));
        if should_mark_as_changed(&prefix) {
            let length = prefix.chars().count();
            new_diff = SequenceDiff::new(
                OffsetRange::new(new_diff.seq1.start - length, new_diff.seq1.end),
                OffsetRange::new(
                    new_diff.seq2.start.saturating_sub(length),
                    new_diff.seq2.end,
                ),
            );
        }
        let suffix = seq1.text(OffsetRange::new(current.seq1.end, full_range1.end));
        if should_mark_as_changed(&suffix) {
            let length = suffix.chars().count();
            new_diff = SequenceDiff::new(
                OffsetRange::new(new_diff.seq1.start, new_diff.seq1.end + length),
                OffsetRange::new(new_diff.seq2.start, new_diff.seq2.end + length),
            );
        }
        let available_space = SequenceDiff::from_offset_pairs(
            previous.map(|p| p.ends()).unwrap_or((0, 0)),
            next.map(|n| n.starts()).unwrap_or((usize::MAX, usize::MAX)),
        );
        let Some(new_diff) = new_diff.intersect(&available_space) else {
            continue;
        };
        match new_diffs.last_mut() {
            Some(last) if new_diff.starts() == last.ends() => *last = last.join(&new_diff),
            _ => new_diffs.push(new_diff),
        }
    }
    new_diffs
}

fn remove_very_short_matching_lines_between_diffs(
    seq1: &LineSequence,
    mut diffs: Vec<SequenceDiff>,
) -> Vec<SequenceDiff> {
    if diffs.is_empty() {
        return diffs;
    }
    let should_join = |before: &SequenceDiff, after: &SequenceDiff| {
        let unchanged = OffsetRange::new(before.seq1.end, after.seq1.start);
        let non_whitespace_len: usize = seq1
            .text(unchanged)
            .chars()
            .filter(|c| !c.is_whitespace())
            .map(char::len_utf16)
            .sum();
        non_whitespace_len <= 4
            && (before.seq1.len() + before.seq2.len() > 5
                || after.seq1.len() + after.seq2.len() > 5)
    };
    let mut counter = 0;
    loop {
        let mut should_repeat = false;
        let mut result = vec![diffs[0]];
        for &current in &diffs[1..] {
            let last = *result.last().unwrap();
            if should_join(&last, &current) {
                should_repeat = true;
                *result.last_mut().unwrap() = last.join(&current);
            } else {
                result.push(current);
            }
        }
        diffs = result;
        counter += 1;
        if counter > 10 || !should_repeat {
            break;
        }
    }
    diffs
}

struct TextLines<'a> {
    text: &'a str,
    lines: Vec<&'a str>,
    starts: Vec<usize>,
}

impl<'a> TextLines<'a> {
    fn new(text: &'a str) -> Self {
        let mut lines = Vec::new();
        let mut starts = Vec::new();
        let mut start = 0;
        for line in text.split('\n') {
            starts.push(start);
            lines.push(line);
            start += line.len() + 1;
        }
        Self {
            text,
            lines,
            starts,
        }
    }

    fn line_end(&self, row: usize) -> usize {
        self.starts[row] + self.lines[row].len()
    }

    fn position(&self, offset: usize) -> (usize, usize) {
        let row = self
            .starts
            .partition_point(|&start| start <= offset)
            .saturating_sub(1);
        (row, offset - self.starts[row])
    }
}

pub struct LineDiff {
    pub base_rows: Range<usize>,
    pub buffer_rows: Range<usize>,
    pub inner_changes: Vec<(Range<usize>, Range<usize>)>,
}

pub fn line_start_offsets(text: &str) -> Vec<usize> {
    TextLines::new(text).starts
}

pub fn compute_line_diff(base_text: &str, buffer_text: &str) -> Vec<LineDiff> {
    let base = TextLines::new(base_text);
    let buffer = TextLines::new(buffer_text);
    if base.lines.len() <= 1 && base.lines == buffer.lines {
        return Vec::new();
    }
    if (base.lines.len() == 1 && base.lines[0].is_empty())
        || (buffer.lines.len() == 1 && buffer.lines[0].is_empty())
    {
        return vec![LineDiff {
            base_rows: 0..base.lines.len(),
            buffer_rows: 0..buffer.lines.len(),
            inner_changes: vec![(0..base_text.len(), 0..buffer_text.len())],
        }];
    }

    let timeout = Timeout::new(Some(MAX_COMPUTATION_TIME));
    let mut perfect_hashes = HashMap::new();
    let base_hashes = trimmed_hashes(&base.lines, &mut perfect_hashes);
    let buffer_hashes = trimmed_hashes(&buffer.lines, &mut perfect_hashes);
    let seq1 = LineSequence {
        trimmed_hashes: base_hashes,
        lines: &base.lines,
    };
    let seq2 = LineSequence {
        trimmed_hashes: buffer_hashes,
        lines: &buffer.lines,
    };

    let line_alignment = if seq1.len() + seq2.len() < 1700 {
        let equality_score = |offset1: usize, offset2: usize| {
            if base.lines[offset1] == buffer.lines[offset2] {
                if buffer.lines[offset2].is_empty() {
                    0.1
                } else {
                    1.0 + (1.0 + utf16_len(buffer.lines[offset2]) as f64).ln()
                }
            } else {
                0.99
            }
        };
        dynamic_programming_diff(
            &seq1.trimmed_hashes,
            &seq2.trimmed_hashes,
            &timeout,
            Some(&equality_score),
        )
    } else {
        myers_diff(&seq1.trimmed_hashes, &seq2.trimmed_hashes, &timeout)
    };
    let line_alignments = optimize_sequence_diffs(&seq1, &seq2, line_alignment.diffs);
    let line_alignments = remove_very_short_matching_lines_between_diffs(&seq1, line_alignments);

    let mut alignments = Vec::new();
    let scan_for_whitespace_changes =
        |equal_lines_count: usize, seq1_last_start: usize, seq2_last_start: usize,
         alignments: &mut Vec<(Range<usize>, Range<usize>)>| {
            for i in 0..equal_lines_count {
                let seq1_offset = seq1_last_start + i;
                let seq2_offset = seq2_last_start + i;
                if base.lines[seq1_offset] != buffer.lines[seq2_offset] {
                    alignments.extend(refine_line_diff(
                        &base,
                        &buffer,
                        SequenceDiff::new(
                            OffsetRange::new(seq1_offset, seq1_offset + 1),
                            OffsetRange::new(seq2_offset, seq2_offset + 1),
                        ),
                        &timeout,
                    ));
                }
            }
        };
    let mut seq1_last_start = 0;
    let mut seq2_last_start = 0;
    for diff in line_alignments {
        scan_for_whitespace_changes(
            diff.seq1.start - seq1_last_start,
            seq1_last_start,
            seq2_last_start,
            &mut alignments,
        );
        seq1_last_start = diff.seq1.end;
        seq2_last_start = diff.seq2.end;
        alignments.extend(refine_line_diff(&base, &buffer, diff, &timeout));
    }
    scan_for_whitespace_changes(
        base.lines.len() - seq1_last_start,
        seq1_last_start,
        seq2_last_start,
        &mut alignments,
    );

    line_diffs_from_range_mappings(&base, &buffer, alignments)
}

fn trimmed_hashes<'a>(lines: &[&'a str], perfect_hashes: &mut HashMap<&'a str, u32>) -> Vec<u32> {
    lines
        .iter()
        .map(|line| {
            let next = perfect_hashes.len() as u32;
            *perfect_hashes.entry(line.trim()).or_insert(next)
        })
        .collect()
}

fn refine_line_diff(
    base: &TextLines,
    buffer: &TextLines,
    diff: SequenceDiff,
    timeout: &Timeout,
) -> Vec<(Range<usize>, Range<usize>)> {
    let (base_range, buffer_range) = if diff.seq1.end < base.lines.len()
        && diff.seq2.end < buffer.lines.len()
    {
        (
            base.starts[diff.seq1.start]..base.starts[diff.seq1.end],
            buffer.starts[diff.seq2.start]..buffer.starts[diff.seq2.end],
        )
    } else if !diff.seq1.is_empty() && !diff.seq2.is_empty() {
        (
            base.starts[diff.seq1.start]..base.line_end(diff.seq1.end - 1),
            buffer.starts[diff.seq2.start]..buffer.line_end(diff.seq2.end - 1),
        )
    } else if diff.seq1.start > 0 && diff.seq2.start > 0 {
        (
            base.line_end(diff.seq1.start - 1)..base.line_end(diff.seq1.end - 1),
            buffer.line_end(diff.seq2.start - 1)..buffer.line_end(diff.seq2.end - 1),
        )
    } else {
        (0..base.text.len(), 0..buffer.text.len())
    };
    refine_slices(
        &base.text[base_range.clone()],
        &buffer.text[buffer_range.clone()],
        timeout,
    )
    .into_iter()
    .map(|(base_change, buffer_change)| {
        (
            base_range.start + base_change.start..base_range.start + base_change.end,
            buffer_range.start + buffer_change.start..buffer_range.start + buffer_change.end,
        )
    })
    .collect()
}

fn line_diffs_from_range_mappings(
    base: &TextLines,
    buffer: &TextLines,
    alignments: Vec<(Range<usize>, Range<usize>)>,
) -> Vec<LineDiff> {
    let intersects_or_touches =
        |a: &Range<usize>, b: &Range<usize>| a.start.max(b.start) <= a.end.min(b.end);
    let join = |a: &Range<usize>, b: &Range<usize>| a.start.min(b.start)..a.end.max(b.end);

    let mut result: Vec<LineDiff> = Vec::new();
    let mut group: Vec<(Range<usize>, Range<usize>, (Range<usize>, Range<usize>))> = Vec::new();
    let mut flush = |group: &mut Vec<(Range<usize>, Range<usize>, (Range<usize>, Range<usize>))>| {
        if let (Some(first), Some(last)) = (group.first(), group.last()) {
            result.push(LineDiff {
                base_rows: join(&first.0, &last.0),
                buffer_rows: join(&first.1, &last.1),
                inner_changes: group.drain(..).map(|(_, _, change)| change).collect(),
            });
        }
    };
    for change in alignments {
        let (base_rows, buffer_rows) = line_range_mapping(base, buffer, &change);
        if let Some(previous) = group.last()
            && !(intersects_or_touches(&previous.0, &base_rows)
                || intersects_or_touches(&previous.1, &buffer_rows))
        {
            flush(&mut group);
        }
        group.push((base_rows, buffer_rows, change));
    }
    flush(&mut group);
    result
}

fn line_range_mapping(
    base: &TextLines,
    buffer: &TextLines,
    (base_range, buffer_range): &(Range<usize>, Range<usize>),
) -> (Range<usize>, Range<usize>) {
    let (base_start_row, base_start_column) = base.position(base_range.start);
    let (base_end_row, base_end_column) = base.position(base_range.end);
    let (buffer_start_row, buffer_start_column) = buffer.position(buffer_range.start);
    let (buffer_end_row, buffer_end_column) = buffer.position(buffer_range.end);

    let mut line_end_delta = 0isize;
    if buffer_end_column == 0 && base_end_column == 0 {
        line_end_delta = -1;
    }
    let mut line_start_delta = 0;
    if buffer_start_column >= buffer.lines[buffer_start_row].len()
        && base_start_column >= base.lines[base_start_row].len()
        && base_start_row as isize <= base_end_row as isize + line_end_delta
        && buffer_start_row as isize <= buffer_end_row as isize + line_end_delta
    {
        line_start_delta = 1;
    }
    let rows = |start_row: usize, end_row: usize| {
        let start = start_row + line_start_delta;
        let end = (end_row as isize + 1 + line_end_delta) as usize;
        debug_assert!(start <= end);
        start..end.max(start)
    };
    (
        rows(base_start_row, base_end_row),
        rows(buffer_start_row, buffer_end_row),
    )
}

fn refine_slices(
    base_text: &str,
    buffer_text: &str,
    timeout: &Timeout,
) -> Vec<(Range<usize>, Range<usize>)> {
    let seq1 = LinesSliceCharSequence::new(base_text);
    let seq2 = LinesSliceCharSequence::new(buffer_text);
    let diffs = if seq1.len() + seq2.len() < 500 {
        dynamic_programming_diff(&seq1.elements, &seq2.elements, timeout, None).diffs
    } else {
        myers_diff(&seq1.elements, &seq2.elements, timeout).diffs
    };
    let diffs = optimize_sequence_diffs(&seq1, &seq2, diffs);
    let diffs = extend_diffs_to_entire_word_if_appropriate(&seq1, &seq2, diffs);
    let diffs = remove_short_matches(diffs);
    let diffs = remove_very_short_matching_text_between_long_diffs(&seq1, &seq2, diffs);
    diffs
        .into_iter()
        .map(|diff| {
            let seq2_range = seq2.translate_range(OffsetRange::new(
                diff.seq2.start.min(seq2.len()),
                diff.seq2.end.min(seq2.len()),
            ));
            let seq1_range = seq1.translate_range(OffsetRange::new(
                diff.seq1.start.min(seq1.len()),
                diff.seq1.end.min(seq1.len()),
            ));
            debug_assert!(seq1_range.end <= seq1.text.len());
            (seq1_range, seq2_range)
        })
        .collect()
}
