//! GPP/1 close-code semantics, mirrored from the TypeScript reference table.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CloseDescription {
    pub name: &'static str,
    pub retryable: bool,
    pub terminal_for_token: bool,
    pub fresh_hello: bool,
}

const fn description(
    name: &'static str,
    retryable: bool,
    terminal_for_token: bool,
    fresh_hello: bool,
) -> CloseDescription {
    CloseDescription {
        name,
        retryable,
        terminal_for_token,
        fresh_hello,
    }
}

pub(crate) fn describe(code: u16) -> Option<CloseDescription> {
    let described = match code {
        1000 => description("NORMAL", false, false, false),
        1001 => description("GOING_AWAY", true, false, false),
        1003 => description("UNSUPPORTED_DATA", false, false, false),
        1009 => description("FRAME_TOO_LARGE", false, false, false),
        1013 => description("TRY_AGAIN_LATER", true, false, false),
        4000 => description("AUTH_REQUIRED", false, true, false),
        4001 => description("AUTH_INVALID", false, true, false),
        4002 => description("AUTH_EXPIRED", false, true, false),
        4003 => description("VERSION_UNSUPPORTED", false, true, false),
        4004 => description("PROTOCOL_VIOLATION", false, true, false),
        4005 => description("RATE_LIMITED", true, false, false),
        4006 => description("HEARTBEAT_TIMEOUT", true, false, false),
        4007 => description("SESSION_REPLACED", false, true, false),
        4008 => description("RESUME_UNKNOWN", true, false, true),
        4009 => description("SERVER_DRAINING", true, false, false),
        4010 => description("PROVIDER_UNAVAILABLE", true, false, false),
        4011 => description("SERVER_OVERLOADED", true, false, false),
        4012 => description("SESSION_EXPIRED", true, false, true),
        _ => return None,
    };
    Some(described)
}

/// A code ends the session (no reconnect) when it is terminal for the rig token
/// or explicitly non-retryable. Unknown codes are treated as retryable.
pub(crate) fn is_terminal(code: u16) -> bool {
    describe(code)
        .map(|described| described.terminal_for_token || !described.retryable)
        .unwrap_or(false)
}

pub(crate) fn fresh_hello(code: u16) -> bool {
    describe(code)
        .map(|described| described.fresh_hello)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_codes_match_the_reference_table() {
        assert!(is_terminal(4000));
        assert!(is_terminal(4004));
        assert!(is_terminal(4007));
        assert!(is_terminal(1000));
        assert!(is_terminal(1009));
        assert!(!is_terminal(4006));
        assert!(!is_terminal(4008));
        assert!(!is_terminal(4012));
        assert!(!is_terminal(1006));
        assert!(!is_terminal(9999));
    }

    #[test]
    fn resume_failures_request_a_fresh_hello() {
        assert!(fresh_hello(4008));
        assert!(fresh_hello(4012));
        assert!(!fresh_hello(4006));
        assert!(!fresh_hello(4004));
    }
}
