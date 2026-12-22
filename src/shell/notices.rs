use std::io::{self, IsTerminal};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

const MAX_NOTICES: usize = 256;
const MAX_SOURCE_LEN: usize = 128;
const MAX_TITLE_LEN: usize = 256;
const MAX_BODY_LEN: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum NoticeLevel {
    Info,
    Warn,
    Critical,
}

#[derive(Clone, Debug, Serialize)]
pub struct ShellNotice {
    pub source: String,
    pub level: NoticeLevel,
    pub title: String,
    pub message: String,
    pub recommendation: String,
    pub timestamp_unix: u64,
}

/// Universal runtime diagnostic / stress-signal board owned by the shell.
/// Zero coupling to specific modules—any module or helper can report a notice.
#[derive(Clone, Default)]
pub struct NoticeBoard {
    items: Arc<RwLock<Vec<ShellNotice>>>,
}

impl NoticeBoard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn emit(
        &self,
        source: impl Into<String>,
        level: NoticeLevel,
        title: impl Into<String>,
        message: impl Into<String>,
        recommendation: impl Into<String>,
    ) {
        let notice = ShellNotice {
            source: truncate_chars(&source.into(), MAX_SOURCE_LEN),
            level,
            title: truncate_chars(&title.into(), MAX_TITLE_LEN),
            message: truncate_chars(&message.into(), MAX_BODY_LEN),
            recommendation: truncate_chars(&recommendation.into(), MAX_BODY_LEN),
            timestamp_unix: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
        };

        print_banner(&notice);

        let mut guard = self.items.write().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = guard
            .iter()
            .position(|n| n.source == notice.source && n.title == notice.title)
        {
            guard.remove(pos);
            guard.push(notice);
            return;
        }

        if guard.len() >= MAX_NOTICES {
            // Prefer evicting lowest severity oldest notices so Critical alerts survive bursts.
            let evict_idx = guard
                .iter()
                .position(|n| n.level == NoticeLevel::Info)
                .or_else(|| guard.iter().position(|n| n.level == NoticeLevel::Warn))
                .unwrap_or(0);
            guard.remove(evict_idx);
        }
        guard.push(notice);
    }

    pub fn list(&self) -> Vec<ShellNotice> {
        let guard = self.items.read().unwrap_or_else(|e| e.into_inner());
        guard.clone()
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    if max_chars == 0 {
        return String::new();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

fn sanitize_terminal_text(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_control() || is_bidi_control(c) || matches!(c, '\n' | '\r' | '\t') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

fn stderr_supports_color() -> bool {
    let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
    !no_color && io::stderr().is_terminal()
}

fn print_banner(n: &ShellNotice) {
    let src = sanitize_terminal_text(&n.source);
    let title = sanitize_terminal_text(&n.title);
    let msg = sanitize_terminal_text(&n.message);
    let rec = sanitize_terminal_text(&n.recommendation);
    let use_color = stderr_supports_color();

    match n.level {
        NoticeLevel::Critical => {
            tracing::error!(
                source = %src,
                title = %title,
                message = %msg,
                recommendation = %rec,
                "CRITICAL STRESS SIGNAL"
            );
            let (open, close) = if use_color {
                ("\x1b[38;5;208m", "\x1b[0m")
            } else {
                ("", "")
            };
            eprintln!(
                "{open}================================================================\n\
                 [CRITICAL STRESS] source={src} | {title}\n\
                 Details        : {msg}\n\
                 Recommendation : {rec}\n\
                 ================================================================{close}"
            );
        }
        NoticeLevel::Warn => {
            tracing::warn!(
                source = %src,
                title = %title,
                message = %msg,
                recommendation = %rec,
                "WARNING STRESS SIGNAL"
            );
            let (open, close) = if use_color {
                ("\x1b[33m", "\x1b[0m")
            } else {
                ("", "")
            };
            eprintln!(
                "{open}----------------------------------------------------------------\n\
                 [WARNING STRESS] source={src} | {title}\n\
                 Details        : {msg}\n\
                 Recommendation : {rec}\n\
                 ----------------------------------------------------------------{close}"
            );
        }
        NoticeLevel::Info => {
            tracing::info!(
                source = %src,
                title = %title,
                message = %msg,
                "Module notice"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_control_and_ansi_characters() {
        let dirty = "ok\x1b[31mRED\n[CRITICAL STRESS] forged\r\t";
        let clean = sanitize_terminal_text(dirty);
        assert!(!clean.contains('\x1b'));
        assert!(!clean.contains('\n'));
        assert!(!clean.contains('\r'));
        assert!(!clean.contains('\t'));
        assert!(clean.contains("[CRITICAL STRESS] forged"));
    }

    #[test]
    fn eviction_preserves_critical_over_info_and_warn() {
        let board = NoticeBoard::new();
        board.emit("src", NoticeLevel::Critical, "crit-1", "msg", "rec");

        for i in 0..(MAX_NOTICES + 20) {
            board.emit("src", NoticeLevel::Info, format!("info-{i}"), "msg", "rec");
        }

        let items = board.list();
        assert_eq!(items.len(), MAX_NOTICES);
        assert!(
            items
                .iter()
                .any(|n| n.title == "crit-1" && n.level == NoticeLevel::Critical),
            "Critical notice was evicted by Info notices"
        );
    }

    #[test]
    fn sanitizes_bidi_and_truncates_oversized_fields() {
        let bidi = "safe\u{202E}spoof\u{2066}end";
        let clean = sanitize_terminal_text(bidi);
        assert!(!clean.contains('\u{202E}'));
        assert!(!clean.contains('\u{2066}'));

        let board = NoticeBoard::new();
        let huge = "x".repeat(MAX_BODY_LEN + 500);
        board.emit("src", NoticeLevel::Info, "big", huge, "rec");
        let items = board.list();
        assert_eq!(items[0].message.chars().count(), MAX_BODY_LEN);
    }
}
