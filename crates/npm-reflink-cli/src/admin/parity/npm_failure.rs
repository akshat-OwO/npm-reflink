const CODES: [&str; 17] = [
    "E429",
    "EAI_AGAIN",
    "ECONNABORTED",
    "ECONNECTIONTIMEOUT",
    "ECONNREFUSED",
    "ECONNRESET",
    "EHOSTUNREACH",
    "EIDLETIMEOUT",
    "ENETUNREACH",
    "ENOTFOUND",
    "EPIPE",
    "ERESPONSETIMEOUT",
    "ERR_SOCKET_TIMEOUT",
    "ERR_STREAM_PREMATURE_CLOSE",
    "ESOCKETTIMEDOUT",
    "ETIMEDOUT",
    "ETRANSFERTIMEOUT",
];

const MESSAGES: [&str; 10] = [
    "Could not resolve host",
    "The requested URL returned error: 429",
    "The requested URL returned error: 5",
    "RPC failed",
    "early EOF",
    "the remote end hung up unexpectedly",
    "Connection reset",
    "Connection refused",
    "Connection timed out",
    "Exit handler never called",
];

pub(super) fn without_verdict(stderr: &str) -> Option<&str> {
    let code = stderr
        .lines()
        .filter_map(|line| {
            line.strip_prefix("npm error code ")
                .or_else(|| line.strip_prefix("npm ERR! code "))
        })
        .map(str::trim)
        .find(|code| CODES.contains(code) || is_server_error(code));
    code.or_else(|| {
        MESSAGES
            .into_iter()
            .find(|message| stderr.contains(message))
    })
}

fn is_server_error(code: &str) -> bool {
    code.strip_prefix("E5")
        .is_some_and(|rest| rest.len() == 2 && rest.bytes().all(|b| b.is_ascii_digit()))
}
