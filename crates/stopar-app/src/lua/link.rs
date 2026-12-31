//! Web pages that scripts ask to open. Only the user opens them, so what they see has to be what they get.

use std::{
    io,
    path::Path,
    process::{Command, Stdio},
    thread,
};
use stopar_lua::protocol::MAX_LINK;

/// Refuses everything but a plain address of a web page that shows itself as it is.
pub(crate) fn check(address: &str) -> Result<(), String> {
    let refuse = |why: &str| Err(format!("shellExecute: {why}"));
    let Some((scheme, rest)) = address.split_once("://") else {
        return refuse("scripts cannot start programs or open files, only ask to open a web page");
    };
    if !["https", "http"].iter().any(|s| scheme.eq_ignore_ascii_case(s)) {
        return refuse("only addresses that start with https:// or http:// can be opened");
    }
    if address.len() > MAX_LINK {
        return refuse(&format!("the address is longer than {MAX_LINK} characters, nobody would read it"));
    }
    // Control characters, those that turn the direction of a text, and letters that only look like others.
    if !address.bytes().all(|b| b.is_ascii_graphic() && !b"\"<>\\^`{|}'".contains(&b)) {
        return refuse("the address contains characters that do not belong into one");
    }
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if host.contains('@') {
        return refuse("the address has a name before its server, which hides where it leads");
    }
    let (name, port) = host.split_once(':').unwrap_or((host, "80"));
    let part = |p: &str| {
        !p.is_empty()
            && !p.starts_with('-')
            && !p.ends_with('-')
            && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    if !name.contains('.') || !name.split('.').all(part) || port.parse::<u16>().is_err() {
        return refuse("the address has no server");
    }
    Ok(())
}

/// Passes the address to the program that opens pages, without any shell.
pub(crate) fn open(opener: &Path, address: &str) -> io::Result<()> {
    let mut command = Command::new(opener);
    command.arg(address).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = command.spawn()?;
    // It may last as long as the browser.
    thread::Builder::new().name("opener".into()).spawn(move || child.wait()).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_web_pages() {
        for good in [
            "https://github.com/a/b",
            "http://example.org:8080/x?y=z&a=%20#top",
            "HTTPS://www.youtube.com/@Someone",
            "https://drive.google.com/drive/folders/1psd?usp=drive_link",
            "https://xn--bcher-kva.example/",
        ] {
            assert_eq!(check(good), Ok(()), "{good}");
        }
        let long = format!("https://example.org/{}", "a".repeat(MAX_LINK));
        for bad in [
            "",
            "notepad.exe",
            "/etc/passwd",
            "C:\\Windows\\notepad.exe",
            "file:///etc/passwd",
            "steam://run/1",
            "javascript:alert(1)",
            "https://",
            "https:///path",
            "https://localhost/",
            "https://example.org@evil.example/",
            "https://user:pass@example.org/",
            "https://example.org\\@evil.example/",
            "https://example.org/ --new",
            "https://example.org/\u{202e}gro",
            "https://ex\u{430}mple.org/",
            "https://example.org/\nx",
            "https://example.org:99999/",
            "https://-example.org/",
            "-https://example.org/",
            " https://example.org/",
            &long,
        ] {
            assert!(check(bad).is_err(), "{bad:?}");
        }
    }
}
