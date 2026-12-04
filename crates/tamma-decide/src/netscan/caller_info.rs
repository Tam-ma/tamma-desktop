//! Whether a response asked for caller info, read from what `curl -i`/`-v`/`-I`/`-D -` or
//! `wget -S`/`-d` printed.
//!
//! Best effort until the OS sandbox (#316) can watch the connection itself: a command that
//! prints no headers shows nothing here.
//!
//! - **Low** (the site is put on the warn list; later requests to it ask): it set a cookie,
//!   or redirected.
//! - **High** (the block list; later requests are refused): an auth challenge (401, 407,
//!   `WWW-Authenticate`, `Proxy-Authenticate`). A later attempt to send flagged data to a warned
//!   site is also high; the scan decides that one ([`super::decide`]).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallerAskLevel {
    Low,
    High,
}

/// Why a site counts as asking. The code is what events and the store record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallerAskReason {
    SetCookie,
    Redirect,
    AuthChallenge,
    FlaggedSend,
}

impl CallerAskReason {
    pub fn code(self) -> &'static str {
        match self {
            Self::SetCookie => "set_cookie",
            Self::Redirect => "redirect",
            Self::AuthChallenge => "auth_challenge",
            Self::FlaggedSend => "flagged_send",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        Some(match code {
            "set_cookie" => Self::SetCookie,
            "redirect" => Self::Redirect,
            "auth_challenge" => Self::AuthChallenge,
            "flagged_send" => Self::FlaggedSend,
            _ => return None,
        })
    }

    pub fn level(self) -> CallerAskLevel {
        match self {
            Self::SetCookie | Self::Redirect => CallerAskLevel::Low,
            Self::AuthChallenge | Self::FlaggedSend => CallerAskLevel::High,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallerAsk {
    pub level: CallerAskLevel,
    pub reason: CallerAskReason,
}

impl CallerAsk {
    pub fn new(reason: CallerAskReason) -> Self {
        Self {
            level: reason.level(),
            reason,
        }
    }
}

/// Largest output read.
const MAX_OUTPUT: usize = 256 * 1024;

/// The strongest caller-info ask in printed response headers, if any.
pub fn caller_info_ask(output: &str) -> Option<CallerAsk> {
    let text = match output.char_indices().nth(MAX_OUTPUT) {
        Some((i, _)) => &output[..i],
        None => output,
    };
    let mut best: Option<CallerAskReason> = None;
    let mut note = |r: CallerAskReason| {
        if best.is_none_or(|b| r.level() > b.level()) {
            best = Some(r);
        }
    };
    for raw in text.lines() {
        // curl -v prints `< Header: v`; wget -S indents with two spaces.
        let line = raw
            .trim_start()
            .strip_prefix("< ")
            .unwrap_or(raw.trim_start())
            .trim_end();
        let lower = line.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("http/") {
            // `HTTP/1.1 302 Found`, `HTTP/2 401`
            let code = rest.split_whitespace().nth(1).unwrap_or("");
            match code {
                "401" | "407" => note(CallerAskReason::AuthChallenge),
                c if c.len() == 3 && c.starts_with('3') && c != "304" => {
                    note(CallerAskReason::Redirect)
                }
                _ => {}
            }
            continue;
        }
        let Some((name, _)) = lower.split_once(':') else {
            continue;
        };
        match name.trim() {
            "www-authenticate" | "proxy-authenticate" => note(CallerAskReason::AuthChallenge),
            "set-cookie" | "set-cookie2" => note(CallerAskReason::SetCookie),
            "location" | "refresh" => note(CallerAskReason::Redirect),
            _ => {}
        }
    }
    best.map(CallerAsk::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_cookie_and_redirects_are_low() {
        let out = "HTTP/2 200\r\ncontent-type: text/html\r\nset-cookie: a=b; Path=/\r\n\r\n<html>";
        assert_eq!(
            caller_info_ask(out).unwrap(),
            CallerAsk::new(CallerAskReason::SetCookie)
        );
        let v =
            "* Connected\n> GET / HTTP/1.1\n< HTTP/1.1 302 Found\n< Location: https://x.test/\n";
        assert_eq!(caller_info_ask(v).unwrap().level, CallerAskLevel::Low);
        let wget = "  HTTP/1.1 301 Moved Permanently\n  Location: https://x.test/ [following]\n";
        assert_eq!(
            caller_info_ask(wget).unwrap().reason,
            CallerAskReason::Redirect
        );
    }

    #[test]
    fn auth_challenges_are_high_and_win() {
        let out = "HTTP/1.1 200 OK\nSet-Cookie: a=b\n\nHTTP/1.1 401 Unauthorized\nWWW-Authenticate: Basic realm=x\n";
        let ask = caller_info_ask(out).unwrap();
        assert_eq!(ask.level, CallerAskLevel::High);
        assert_eq!(ask.reason, CallerAskReason::AuthChallenge);
        assert_eq!(
            caller_info_ask("< HTTP/1.1 407 Proxy Authentication Required")
                .unwrap()
                .reason,
            CallerAskReason::AuthChallenge
        );
    }

    #[test]
    fn plain_responses_ask_nothing() {
        assert!(caller_info_ask("HTTP/2 200\ncontent-type: application/json\n\n{}").is_none());
        assert!(caller_info_ask("HTTP/1.1 304 Not Modified\n").is_none());
        assert!(caller_info_ask("{\"location\": \"x\"}").is_none());
    }
}
