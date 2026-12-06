//! Trainer stdout contract recovered from `ScreenService`.
//!
//! The QLI client scrapes five patterns from each trainer line:
//! `(\d+) it/s`, `Score: (\d+)`, `(\d+) solutions`, `(\d+\.\d+) is starting`
//! and `GPU #\d+: \d+`. It keeps the first `it/s` hit, a 100-sample ring
//! average (initially all zeros), the maximum of `Score:` and `solutions`, and
//! the last startup version. This module reproduces that behaviour without a
//! regex dependency.

use std::collections::VecDeque;

/// Samples kept for the rolling average (`new int[100]`).
pub const AVERAGE_WINDOW: usize = 100;

/// Everything one trainer line contributes to the client display.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedLine {
    /// First `N it/s` value on the line.
    pub its: Option<u32>,
    /// `Score: N` value.
    pub score: Option<u64>,
    /// `N solutions` value.
    pub solutions: Option<u64>,
    /// `X.Y is starting` version string.
    pub startup_version: Option<String>,
    /// Every `GPU #k: N` occurrence as `(k, N)`.
    pub gpus: Vec<(u32, u32)>,
}

impl ParsedLine {
    pub fn is_empty(&self) -> bool {
        self.its.is_none()
            && self.score.is_none()
            && self.solutions.is_none()
            && self.startup_version.is_none()
            && self.gpus.is_empty()
    }
}

/// Parse one stdout line.
pub fn parse_line(line: &str) -> ParsedLine {
    ParsedLine {
        its: number_before(line, " it/s").map(|value| value.min(u32::MAX as u64) as u32),
        score: number_after(line, "Score: "),
        solutions: number_before(line, " solutions"),
        startup_version: version_before(line, " is starting"),
        gpus: parse_gpus(line),
    }
}

/// Rolling state the client keeps per trainer type.
#[derive(Debug, Clone)]
pub struct StdoutParser {
    current_its: u32,
    samples: VecDeque<u32>,
    last_score: u64,
    startup_version: Option<String>,
    last_gpus: Vec<(u32, u32)>,
}

impl Default for StdoutParser {
    fn default() -> Self {
        Self::new()
    }
}

impl StdoutParser {
    pub fn new() -> Self {
        Self {
            current_its: 0,
            samples: VecDeque::with_capacity(AVERAGE_WINDOW),
            last_score: 0,
            startup_version: None,
            last_gpus: Vec::new(),
        }
    }

    /// Feed one line and return its parsed fields.
    ///
    /// Matches `ScreenService.ParseWorkerMessage`, including its quirk that a
    /// `solutions` count only raises the last recorded score.
    pub fn observe(&mut self, line: &str) -> ParsedLine {
        let parsed = parse_line(line);
        if let Some(its) = parsed.its {
            self.current_its = its;
            if self.samples.len() == AVERAGE_WINDOW {
                self.samples.pop_front();
            }
            self.samples.push_back(its);
        }
        if let Some(score) = parsed.score {
            self.last_score = self.last_score.max(score);
        }
        if let Some(solutions) = parsed.solutions {
            self.last_score = self.last_score.max(solutions);
        }
        if let Some(version) = parsed.startup_version.as_ref() {
            self.startup_version = Some(version.clone());
        }
        if !parsed.gpus.is_empty() {
            self.last_gpus.clone_from(&parsed.gpus);
        }
        parsed
    }

    pub fn current_its(&self) -> u32 {
        self.current_its
    }

    /// Ring average, matching the client's fixed 100-entry array average.
    pub fn average_its(&self) -> u32 {
        if self.samples.is_empty() {
            return 0;
        }
        let sum: u64 = self.samples.iter().map(|sample| u64::from(*sample)).sum();
        let average = sum as f64 / AVERAGE_WINDOW as f64;
        average.round_ties_even().min(u32::MAX as f64) as u32
    }

    pub fn last_score(&self) -> u64 {
        self.last_score
    }

    pub fn startup_version(&self) -> Option<&str> {
        self.startup_version.as_deref()
    }

    pub fn last_gpus(&self) -> &[(u32, u32)] {
        &self.last_gpus
    }
}

fn number_before(haystack: &str, marker: &str) -> Option<u64> {
    let marker_at = haystack.find(marker)?;
    let prefix = &haystack[..marker_at];
    let digits_start = prefix
        .char_indices()
        .rev()
        .take_while(|(_, character)| character.is_ascii_digit())
        .last()
        .map(|(index, _)| index)?;
    prefix[digits_start..].parse().ok()
}

fn number_after(haystack: &str, marker: &str) -> Option<u64> {
    let rest = haystack.split_once(marker)?.1;
    let digits_len = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits_len == 0 {
        return None;
    }
    rest[..digits_len].parse().ok()
}

fn version_before(haystack: &str, marker: &str) -> Option<String> {
    // The recovered pattern is `(\d+\.\d+) is starting`: the matching
    // `digit+ . digit+` must end immediately before the marker, so a
    // four-part version contributes its last two components.
    let prefix = &haystack[..haystack.find(marker)?];
    let minor_len = prefix.bytes().rev().take_while(u8::is_ascii_digit).count();
    if minor_len == 0 {
        return None;
    }
    let dot = prefix.len().checked_sub(minor_len)?;
    if prefix.as_bytes().get(dot.checked_sub(1)?) != Some(&b'.') {
        return None;
    }
    let major_start = prefix[..dot - 1]
        .bytes()
        .rev()
        .take_while(u8::is_ascii_digit)
        .count();
    if major_start == 0 {
        return None;
    }
    Some(prefix[dot - 1 - major_start..].to_string())
}

fn parse_gpus(line: &str) -> Vec<(u32, u32)> {
    let mut gpus = Vec::new();
    let mut rest = line;
    while let Some(index) = rest.find("GPU #") {
        rest = &rest[index + "GPU #".len()..];
        let card_len = rest.bytes().take_while(u8::is_ascii_digit).count();
        if card_len == 0 {
            continue;
        }
        let card: u32 = match rest[..card_len].parse() {
            Ok(card) => card,
            Err(_) => continue,
        };
        rest = &rest[card_len..];
        let Some(after_colon) = rest.strip_prefix(": ") else {
            continue;
        };
        let rate_len = after_colon.bytes().take_while(u8::is_ascii_digit).count();
        if rate_len == 0 {
            continue;
        }
        if let Ok(rate) = after_colon[..rate_len].parse() {
            gpus.push((card, rate));
        }
        rest = &after_colon[rate_len..];
    }
    gpus
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_each_recovered_pattern() {
        let parsed = parse_line("GPU #1: 42 it/s | Score: 12345 | 7 solutions");
        assert_eq!(parsed.its, Some(42));
        assert_eq!(parsed.score, Some(12_345));
        assert_eq!(parsed.solutions, Some(7));
        assert_eq!(parsed.gpus, vec![(1, 42)]);

        let startup = parse_line("qli-worker 1.4 is starting");
        assert_eq!(startup.startup_version.as_deref(), Some("1.4"));
    }

    #[test]
    fn first_its_wins_and_requires_the_marker() {
        let parsed = parse_line("100 it/s and 250 it/s");
        assert_eq!(parsed.its, Some(100));
        assert_eq!(parse_line("100 it/sx").its, Some(100));
        assert_eq!(parse_line("it/s 100").its, None);
        assert_eq!(parse_line("Score: abc").score, None);
        assert!(parse_line("noise").is_empty());
    }

    #[test]
    fn multiple_gpu_lines_are_all_collected() {
        let parsed = parse_line("GPU #0: 10 it/s | GPU #1: 20 it/s");
        assert_eq!(parsed.gpus, vec![(0, 10), (1, 20)]);
        assert_eq!(parsed.its, Some(10));
    }

    #[test]
    fn version_requires_a_decimal() {
        assert_eq!(parse_line("3 is starting").startup_version, None);
        assert_eq!(
            parse_line("v3.14.1.0 is starting")
                .startup_version
                .as_deref(),
            Some("1.0")
        );
    }

    #[test]
    fn parser_keeps_ring_average_and_max_score() {
        let mut parser = StdoutParser::new();
        parser.observe("100 it/s");
        parser.observe("200 it/s | Score: 50");
        parser.observe("7 solutions | Score: 10");
        assert_eq!(parser.current_its(), 200);
        // QLI averages the fixed 100-slot array, so 300/100 rounds to 3.
        assert_eq!(parser.average_its(), 3);
        assert_eq!(parser.last_score(), 50);
        assert_eq!(parser.startup_version(), None);

        parser.observe("qli-worker 2.0 is starting");
        assert_eq!(parser.startup_version(), Some("2.0"));
    }

    #[test]
    fn average_window_rolls_at_one_hundred_samples() {
        let mut parser = StdoutParser::new();
        for _ in 0..AVERAGE_WINDOW {
            parser.observe("10 it/s");
        }
        assert_eq!(parser.average_its(), 10);
        parser.observe("1110 it/s");
        // 99 * 10 + 1110 = 2100 -> average 21.
        assert_eq!(parser.average_its(), 21);
    }
}
