use std::path::PathBuf;

/// Writes the redacted log to the temp folder, where both the window and the CLI leave it.
pub fn save_log(lines: impl IntoIterator<Item = String>) -> std::io::Result<PathBuf> {
    let file = std::env::temp_dir().join("open-shen-installer.log");
    let redactor = Redactor::from_env();
    let text: String = lines
        .into_iter()
        .map(|line| redactor.line(&line) + "\n")
        .collect();
    std::fs::write(&file, text)?;
    Ok(file)
}

/// Strips what identifies the user before a log leaves the machine.
pub struct Redactor {
    /// (needle, replacement), longest first so a home path wins over the bare name.
    words: Vec<(String, &'static str)>,
}

impl Redactor {
    pub fn from_env() -> Self {
        let home = open_shen_install::paths::home();
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let user = var("USERNAME")
            .or_else(|| var("USER"))
            .or_else(|| home.file_name().map(|n| n.to_string_lossy().into_owned()));
        let host = var("COMPUTERNAME").or_else(|| var("HOSTNAME")).or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|h| h.trim().to_string())
                .filter(|h| !h.is_empty())
        });
        Self::new(Some(home), user, host)
    }

    fn new(home: Option<PathBuf>, user: Option<String>, host: Option<String>) -> Self {
        let mut words = Vec::new();
        if let Some(home) = home.filter(|h| h.components().count() > 1) {
            let home = home.to_string_lossy().into_owned();
            // Wine shows the Linux home as Z:\home\name.
            words.push((format!("Z:{}", home.replace('/', "\\")), "~"));
            words.push((home.replace('/', "\\"), "~"));
            words.push((home, "~"));
        }
        // A one or two letter name would eat ordinary words.
        if let Some(user) = user.filter(|u| u.chars().count() >= 3) {
            words.push((user, "<user>"));
        }
        if let Some(host) = host.filter(|h| h.chars().count() >= 3) {
            words.push((host, "<host>"));
        }
        words.sort_by_key(|(w, _)| std::cmp::Reverse(w.len()));
        words.dedup();
        Self { words }
    }

    pub fn line(&self, line: &str) -> String {
        let mut out = line.to_string();
        for (needle, with) in &self.words {
            out = replace_word(&out, needle, with);
        }
        out.split_inclusive(char::is_whitespace)
            .map(redact_token)
            .collect()
    }
}

/// Case-insensitive, and only where `needle` isn't part of a longer word.
fn replace_word(text: &str, needle: &str, with: &str) -> String {
    let lower = text.to_lowercase();
    let find = needle.to_lowercase();
    if find.is_empty() || lower.len() != text.len() {
        return text.replace(needle, with);
    }
    let mut out = String::new();
    let mut last = 0;
    let mut from = 0;
    while let Some(at) = lower[from..].find(&find).map(|i| i + from) {
        let end = at + find.len();
        let inner = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
        if !inner(text[..at].chars().next_back()) && !inner(text[end..].chars().next()) {
            out.push_str(&text[last..at]);
            out.push_str(with);
            last = end;
        }
        from = end;
    }
    out.push_str(&text[last..]);
    out
}

/// IPs, emails, URL credentials and query values inside one whitespace-split token.
fn redact_token(token: &str) -> String {
    let mut t = token.to_string();
    if let Some(scheme) = t.find("://") {
        let rest = scheme + 3;
        let host_end = t[rest..].find('/').map_or(t.len(), |i| i + rest);
        if let Some(at) = t[rest..host_end].rfind('@') {
            t.replace_range(rest..rest + at + 1, "<credentials>@");
        }
        if let Some(q) = t.find('?') {
            let tail_end = t[q..].find(char::is_whitespace).map_or(t.len(), |i| i + q);
            let query: Vec<String> = t[q + 1..tail_end]
                .split('&')
                .map(|kv| match kv.split_once('=') {
                    Some(("edition", _)) | None => kv.to_string(),
                    Some((k, _)) => format!("{k}=<redacted>"),
                })
                .collect();
            t.replace_range(q + 1..tail_end, &query.join("&"));
        }
    } else if t.contains('@') && t.contains('.') {
        let trail = t.len() - t.trim_end().len();
        return format!("<email>{}", &t[t.len() - trail..]);
    }
    redact_ips(&t)
}

fn redact_ips(text: &str) -> String {
    let mut out = String::new();
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        let body = run.trim_end_matches('.');
        if is_ip(body) {
            out.push_str("<ip>");
            out.push_str(&run[body.len()..]);
        } else {
            out.push_str(run);
        }
        run.clear();
    };
    for c in text.chars() {
        if c.is_ascii_hexdigit() || c == '.' || c == ':' {
            run.push(c);
        } else {
            flush(&mut run, &mut out);
            out.push(c);
        }
    }
    flush(&mut run, &mut out);
    out
}

fn is_ip(run: &str) -> bool {
    // A trailing ":port" stays out of the check.
    let v4 = run
        .rsplit_once(':')
        .filter(|(_, p)| p.chars().all(|c| c.is_ascii_digit()))
        .map_or(run, |(h, _)| h);
    let octets: Vec<&str> = v4.split('.').collect();
    if octets.len() == 4
        && octets
            .iter()
            .all(|o| !o.is_empty() && o.len() <= 3 && o.parse::<u8>().is_ok())
    {
        return true;
    }
    run.parse::<std::net::Ipv6Addr>().is_ok()
        && (run.contains("::") || run.matches(':').count() >= 7)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r() -> Redactor {
        Redactor::new(
            Some("/home/alice".into()),
            Some("alice".into()),
            Some("alice-pc".into()),
        )
    }

    #[test]
    fn paths_and_names() {
        assert_eq!(
            r().line("Install folder: /home/alice/.local/share/x"),
            "Install folder: ~/.local/share/x"
        );
        assert_eq!(
            r().line(r"Game folder: Z:\home\alice\Games\GI"),
            r"Game folder: ~\Games\GI"
        );
        assert_eq!(
            r().line(r"C:\Users\Alice\AppData"),
            r"C:\Users\<user>\AppData"
        );
        assert_eq!(
            r().line("aliceson stays, alice-pc goes"),
            "aliceson stays, <host> goes"
        );
    }

    #[test]
    fn network_details() {
        assert_eq!(
            r().line("GET http://127.0.0.1:18765/bin/linux-x86/0.1.0 failed"),
            "GET http://<ip>/bin/linux-x86/0.1.0 failed"
        );
        assert_eq!(
            r().line("from fe80::1 and 10.0.0.2."),
            "from <ip> and <ip>."
        );
        assert_eq!(
            r().line("GET https://bob:pw@cdn.example.com/r.zip?token=abc&edition=patch"),
            "GET https://<credentials>@cdn.example.com/r.zip?token=<redacted>&edition=patch"
        );
        assert_eq!(r().line("mail bob@example.com now"), "mail <email> now");
    }

    #[test]
    fn leaves_ordinary_lines_alone() {
        for line in [
            "[2/10] Downloading Open Shen server",
            "Saved resources.zip (sha256 deadbeef)",
            "version 0.4.0",
        ] {
            assert_eq!(r().line(line), line);
        }
    }
}
